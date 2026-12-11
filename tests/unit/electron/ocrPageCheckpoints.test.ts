import {createHash} from 'node:crypto';
import {mkdir, mkdtemp, readFile, rm, stat, utimes, writeFile} from 'node:fs/promises';
import {existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import type {IDocumentRevisionInfo} from '@contracts/documentRevision';
import type {TOcrDiagnosticCode} from '@contracts/electronApiOcr';
import {OCR_LANGUAGE_MODEL_SHA256} from '@contracts/ocrLanguages';
import {requirePageNumber} from '@contracts/pageNumbers';
import {
    claimOcrCheckpointDir,
    createOcrCheckpointFingerprint,
    describeOcrRecipePlan,
    iterateOcrPageCheckpoints,
    persistOcrPageCheckpoint,
    restoreOcrPageCheckpoint,
} from '@electron/features/ocr/pipeline/ocrPageCheckpoints';
import {
    clearScanCleanupEngineIdentityCacheForTests,
    setScanCleanupEngineThreadsWasmPathOverrideForTests,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {getScanCleanupEngineIdentity} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import type {IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
import {afterEach, describe, expect, it} from 'vitest';

const tempDirs: string[] = [];

async function makeCheckpointDir() {
    const dir = await mkdtemp(join(tmpdir(), 'evb-ocr-page-checkpoints-'));
    tempDirs.push(dir);
    return dir;
}

function makeRecognizedPage(overrides: Partial<IOcrRecognizedPage> = {}, word = 'Hello'): IOcrRecognizedPage {
    return {
        pageNumber: 1,
        layer: {
            rasterWidthPx: 100,
            rasterHeightPx: 200,
            preprocessInverse: [1, 0, 0, 1, -2, 3],
            blocks: [
                {
                    lines: [
                        {
                            bbox: [10, 20, 50, 40],
                            direction: 'ltr',
                            baseline: {slope: 0.01, intercept: -3},
                            words: [{text: word, bbox: [10, 20, 50, 40], direction: 'ltr', spaceAfter: false}],
                        },
                    ],
                },
            ],
        },
        diagnostics: [
            {
                code: 'OCR_SOURCE_DPI_LIMITED',
                severity: 'warning',
                message: 'Source DPI capped',
                pageNumber: requirePageNumber(1),
            },
        ],
        ...overrides,
    };
}

async function collect<T>(items: AsyncIterable<T>) {
    const collected: T[] = [];
    for await (const item of items) {
        collected.push(item);
    }
    return collected;
}

afterEach(async () => {
    await Promise.all(
        tempDirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

describe('ocrPageCheckpoints', () => {
    it('round-trips a persisted checkpoint with valid OCR diagnostics', async () => {
        const dir = await makeCheckpointDir();
        const page = makeRecognizedPage();

        await persistOcrPageCheckpoint(dir, page);
        const restored = await restoreOcrPageCheckpoint(dir, 1);

        expect(restored).toEqual(page);
    });

    it.each([
        ['unknown diagnostic code', [{code: 'OCR_NOT_A_REAL_CODE', severity: 'warning', message: 'bad'}]],
        ['invalid severity', [{code: 'OCR_SOURCE_DPI_LIMITED', severity: 'error', message: 'bad'}]],
        ['missing message', [{code: 'OCR_SOURCE_DPI_LIMITED', severity: 'info'}]],
        ['invalid pageNumber', [{code: 'OCR_SOURCE_DPI_LIMITED', severity: 'info', message: 'ok', pageNumber: 0}]],
        ['non-object entry', ['raw-string-entry']],
        ['null entry', [null]],
    ] as const)('rejects persisted checkpoints containing malformed diagnostics (%s)', async (_label, badDiagnostics) => {
        const dir = await makeCheckpointDir();
        const page = makeRecognizedPage();

        await persistOcrPageCheckpoint(dir, page);
        const jsonPath = join(dir, 'page-1.json');
        const layerPath = join(dir, 'page-1.layer.json');
        const stored = JSON.parse(await readFile(jsonPath, 'utf8')) as {
            version: number;
            layerSha256: string;
            page: Record<string, unknown>;
        };
        stored.page.diagnostics = badDiagnostics;
        await writeFile(jsonPath, JSON.stringify(stored), 'utf8');

        // A page this run accepted is never written from a malformed record.
        await expect(collect(iterateOcrPageCheckpoints(new Set([1]), dir, new AbortController().signal))).rejects.toThrow('page 1');

        // Restore rejects and cleans up the corrupt checkpoint pair.
        expect(await restoreOcrPageCheckpoint(dir, 1)).toBeNull();
        expect(existsSync(jsonPath)).toBe(false);
        expect(existsSync(layerPath)).toBe(false);
    });

    it('writes only the pages this run accepted and refuses an accepted page whose layer changed', async () => {
        const dir = await makeCheckpointDir();
        await persistOcrPageCheckpoint(dir, makeRecognizedPage());
        await persistOcrPageCheckpoint(dir, makeRecognizedPage({pageNumber: 2}, 'World'));
        const signal = new AbortController().signal;

        // Page 1's checkpoint is an earlier run's; this run accepted page 2 only.
        const written = await collect(iterateOcrPageCheckpoints(new Set([2]), dir, signal));
        expect(written).toEqual([{pageNumber: 2, layerPath: join(dir, 'page-2.layer.json')}]);

        // A layer edited to another word no longer has the digest its record names.
        const layerPath = join(dir, 'page-2.layer.json');
        const tampered = (await readFile(layerPath, 'utf8')).replace('World', 'Wored');
        await writeFile(layerPath, tampered);
        await expect(collect(iterateOcrPageCheckpoints(new Set([1, 2]), dir, signal))).rejects.toThrow('page 2');
        expect(await restoreOcrPageCheckpoint(dir, 2)).toBeNull();
        expect(existsSync(layerPath)).toBe(false);
    });

    it('refuses a layer the writer would refuse, even with a matching digest', async () => {
        const dir = await makeCheckpointDir();
        await persistOcrPageCheckpoint(dir, makeRecognizedPage());
        const layerPath = join(dir, 'page-1.layer.json');
        const jsonPath = join(dir, 'page-1.json');
        const outside = Buffer.from(
            (await readFile(layerPath, 'utf8')).replace(
                '[10,20,50,40],"direction":"ltr","spaceAfter"',
                '[10,20,500,40],"direction":"ltr","spaceAfter"',
            ),
        );
        await writeFile(layerPath, outside);
        const record = JSON.parse(await readFile(jsonPath, 'utf8')) as Record<string, unknown>;
        await writeFile(jsonPath, JSON.stringify({...record, layerSha256: createHash('sha256').update(outside).digest('hex')}));
        expect(await restoreOcrPageCheckpoint(dir, 1)).toBeNull();
    });

    it.each([
        'OCR_PREPROCESSING_UNAVAILABLE',
        'OCR_PREPROCESSING_FAILED',
        'OCR_PREPROCESSING_GEOMETRY_CHANGED',
        'OCR_EARLY_PRINT_UNAVAILABLE',
    ] satisfies TOcrDiagnosticCode[])('reads a page read from a fallback (%s) again on the next run', async (code) => {
        const dir = await makeCheckpointDir();
        const page = makeRecognizedPage({
            diagnostics: [{code, severity: 'warning', message: 'fallback', pageNumber: requirePageNumber(1)}],
        });
        await persistOcrPageCheckpoint(dir, page);

        expect(await restoreOcrPageCheckpoint(dir, 1)).toBeNull();
        // The run that wrote it still writes it.
        const written = await collect(iterateOcrPageCheckpoints(new Set([1]), dir, new AbortController().signal));
        expect(written.map((item) => item.pageNumber)).toEqual([1]);
    });
});

describe('createOcrCheckpointFingerprint', () => {
    const job = {
        sourcePdfPath: '/documents/scan.pdf',
        documentRevision: {token: 'revision-1'} as IDocumentRevisionInfo,
        pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
        options: {},
    };

    it.each([
        ['the recognizing model', 'eng', true],
        ['an early-print reread model', 'ita_old', true],
        ['a model no page uses', 'heb', false],
    ] as const)('starts over when %s changes its pinned digest: %s', (_label, model, changes) => {
        const before = createOcrCheckpointFingerprint(job);
        const original = OCR_LANGUAGE_MODEL_SHA256[model];
        try {
            Object.assign(OCR_LANGUAGE_MODEL_SHA256, {[model]: 'f'.repeat(64)});
            expect(createOcrCheckpointFingerprint(job) !== before).toBe(changes);
        } finally {
            Object.assign(OCR_LANGUAGE_MODEL_SHA256, {[model]: original});
        }
        expect(createOcrCheckpointFingerprint(job)).toBe(before);
    });

    it('gates early-print recipe metadata strictly to all-Latin selections', () => {
        const [allLatin] = describeOcrRecipePlan([{pageNumber: requirePageNumber(1), languages: ['lat', 'fra']}], job.options);
        const [mixedLatinGreek] = describeOcrRecipePlan([{pageNumber: requirePageNumber(1), languages: ['lat', 'grc']}], job.options);
        expect(allLatin).toHaveProperty('earlyPrint');
        expect(allLatin).not.toHaveProperty('multilingualFusion');
        expect(mixedLatinGreek).not.toHaveProperty('earlyPrint');
        expect(mixedLatinGreek).toHaveProperty('multilingualFusion');
        expect(mixedLatinGreek!.passes.map((pass) => pass.languages)).toEqual([['lat'], ['grc']]);
    });

    it('matches the synchronous scan-cleanup probe when given the async engine identity', async () => {
        clearScanCleanupEngineIdentityCacheForTests();
        const withAsync = createOcrCheckpointFingerprint({
            ...job,
            scanCleanup: await getScanCleanupEngineIdentity(),
        });
        const withSync = createOcrCheckpointFingerprint(job);

        clearScanCleanupEngineIdentityCacheForTests();
        const withUncachedSync = createOcrCheckpointFingerprint(job);

        clearScanCleanupEngineIdentityCacheForTests();
        const withUncachedAsync = createOcrCheckpointFingerprint({
            ...job,
            scanCleanup: await getScanCleanupEngineIdentity(),
        });

        expect(withAsync).toBe(withSync);
        expect(withAsync).toBe(withUncachedSync);
        expect(withUncachedAsync).toBe(withUncachedSync);
    });

    it('matches the synchronous scan-cleanup probe when modules are missing or unreadable', async () => {
        const dir = await makeCheckpointDir();
        const missingPath = join(dir, 'missing-scan-cleanup.wasm');
        const singleFixturePath = join(dir, 'single-fixture.wasm');
        await writeFile(singleFixturePath, new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]));

        try {
            // Missing single and threads modules yield null on both async and sync paths.
            setScanCleanupEngineWasmPathOverrideForTests(null);
            setScanCleanupEngineThreadsWasmPathOverrideForTests(null);
            const missingAsyncIdentity = await getScanCleanupEngineIdentity();
            expect(missingAsyncIdentity).toBeNull();
            const missingAsync = createOcrCheckpointFingerprint({...job, scanCleanup: missingAsyncIdentity});
            clearScanCleanupEngineIdentityCacheForTests();
            expect(missingAsync).toBe(createOcrCheckpointFingerprint(job));
            expect(missingAsync).toBe(createOcrCheckpointFingerprint({...job, scanCleanup: null}));

            // Nonexistent file path (ENOENT) yields null on both paths.
            setScanCleanupEngineWasmPathOverrideForTests(missingPath);
            setScanCleanupEngineThreadsWasmPathOverrideForTests(missingPath);
            const enoentAsyncIdentity = await getScanCleanupEngineIdentity();
            expect(enoentAsyncIdentity).toBeNull();
            const enoentAsync = createOcrCheckpointFingerprint({...job, scanCleanup: enoentAsyncIdentity});
            clearScanCleanupEngineIdentityCacheForTests();
            expect(enoentAsync).toBe(createOcrCheckpointFingerprint(job));
            expect(enoentAsync).toBe(missingAsync);

            // Directory path (non-file) yields null on both paths.
            setScanCleanupEngineWasmPathOverrideForTests(dir);
            setScanCleanupEngineThreadsWasmPathOverrideForTests(dir);
            const dirAsyncIdentity = await getScanCleanupEngineIdentity();
            expect(dirAsyncIdentity).toBeNull();
            const dirAsync = createOcrCheckpointFingerprint({...job, scanCleanup: dirAsyncIdentity});
            clearScanCleanupEngineIdentityCacheForTests();
            expect(dirAsync).toBe(createOcrCheckpointFingerprint(job));
            expect(dirAsync).toBe(missingAsync);

            // Present single module with missing threads module stays byte-identical across async and uncached sync.
            setScanCleanupEngineWasmPathOverrideForTests(singleFixturePath);
            setScanCleanupEngineThreadsWasmPathOverrideForTests(null);
            const singleOnlyIdentity = await getScanCleanupEngineIdentity();
            expect(singleOnlyIdentity).not.toBeNull();
            expect(singleOnlyIdentity?.modules.threads).toBeNull();
            const singleOnlyAsync = createOcrCheckpointFingerprint({...job, scanCleanup: singleOnlyIdentity});
            clearScanCleanupEngineIdentityCacheForTests();
            expect(singleOnlyAsync).toBe(createOcrCheckpointFingerprint(job));
            expect(singleOnlyAsync).not.toBe(missingAsync);
        } finally {
            setScanCleanupEngineWasmPathOverrideForTests(undefined);
            setScanCleanupEngineThreadsWasmPathOverrideForTests(undefined);
            clearScanCleanupEngineIdentityCacheForTests();
        }
    });
});

describe('claimOcrCheckpointDir', () => {
    const DAY_MS = 24 * 60 * 60 * 1000;

    async function makeAgedDir(path: string, ageMs: number) {
        await mkdir(path, {recursive: true});
        await writeFile(join(path, 'page-1.json'), '{}');
        const then = new Date(Date.now() - ageMs);
        await utimes(path, then, then);
    }

    it('resumes an eight-day-old directory, marks it used now and sweeps the other stale ones', async () => {
        const root = await makeCheckpointDir();
        await makeAgedDir(join(root, 'resumed'), 8 * DAY_MS);
        await makeAgedDir(join(root, 'abandoned'), 8 * DAY_MS);
        await makeAgedDir(join(root, 'recent'), DAY_MS);

        const claim = await claimOcrCheckpointDir(root, 'resumed');
        try {
            expect(claim.dir).toBe(join(root, 'resumed'));
            expect(existsSync(join(claim.dir, 'page-1.json'))).toBe(true);
            expect(Date.now() - (await stat(claim.dir)).mtimeMs).toBeLessThan(DAY_MS);
            expect(existsSync(join(root, 'abandoned'))).toBe(false);
            expect(existsSync(join(root, 'recent'))).toBe(true);
        } finally {
            claim.release();
        }
    });

    it('gives a concurrent twin its own directory and never sweeps a directory a job holds', async () => {
        const root = await makeCheckpointDir();
        const first = await claimOcrCheckpointDir(root, 'job');
        const twin = await claimOcrCheckpointDir(root, 'job');
        expect(twin.dir).toMatch(/job-concurrent-/u);
        const old = new Date(Date.now() - 8 * DAY_MS);
        await Promise.all([utimes(first.dir, old, old), utimes(twin.dir, old, old)]);

        const other = await claimOcrCheckpointDir(root, 'other');
        expect(existsSync(first.dir)).toBe(true);
        expect(existsSync(twin.dir)).toBe(true);

        first.release();
        twin.release();
        other.release();
        (await claimOcrCheckpointDir(root, 'other')).release();
        expect(existsSync(first.dir)).toBe(false);
        expect(existsSync(twin.dir)).toBe(false);
    });
});
