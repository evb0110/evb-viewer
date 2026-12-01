import {mkdir, mkdtemp, readFile, rm, stat, utimes, writeFile} from 'node:fs/promises';
import {existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import type {IDocumentRevisionInfo} from '@contracts/documentRevision';
import type {IOcrSearchablePdfOptions, TOcrDiagnosticCode} from '@contracts/electronApiOcr';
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
import type {IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';
import {afterEach, describe, expect, it} from 'vitest';

const tempDirs: string[] = [];

async function makeCheckpointDir() {
    const dir = await mkdtemp(join(tmpdir(), 'evb-ocr-page-checkpoints-'));
    tempDirs.push(dir);
    return dir;
}

function makeRecognizedPage(overrides: Partial<IOcrRecognizedPage> = {}): IOcrRecognizedPage {
    return {
        pageNumber: 1,
        languages: ['eng'],
        pdf: Buffer.from('%PDF-1.7\n% page 1\n%%EOF\n'),
        text: 'Hello OCR',
        wordEdits: [],
        wordGeometry: {
            rasterWidthPx: 100,
            rasterHeightPx: 200,
            words: [
                {
                    text: 'Hello',
                    x: 10,
                    y: 20,
                    width: 40,
                    height: 20,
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
        const pdfPath = join(dir, 'page-1.pdf');
        const stored = JSON.parse(await readFile(jsonPath, 'utf8')) as {
            version: number;
            pdfSha256: string;
            page: Record<string, unknown>;
        };
        stored.page.diagnostics = badDiagnostics;
        await writeFile(jsonPath, JSON.stringify(stored), 'utf8');

        // A page this run accepted is never written from a malformed record.
        await expect(collect(iterateOcrPageCheckpoints(new Set([1]), dir, new AbortController().signal))).rejects.toThrow('page 1');

        // Restore rejects and cleans up the corrupt checkpoint pair.
        expect(await restoreOcrPageCheckpoint(dir, 1)).toBeNull();
        expect(existsSync(jsonPath)).toBe(false);
        expect(existsSync(pdfPath)).toBe(false);
    });

    it('writes only the pages this run accepted and refuses an accepted page whose PDF changed', async () => {
        const dir = await makeCheckpointDir();
        await persistOcrPageCheckpoint(dir, makeRecognizedPage());
        await persistOcrPageCheckpoint(dir, makeRecognizedPage({pageNumber: 2, pdf: Buffer.from('%PDF-1.7\n% page 2\n%%EOF\n')}));
        const signal = new AbortController().signal;

        // Page 1's checkpoint is an earlier run's; this run accepted page 2 only.
        const written = await collect(iterateOcrPageCheckpoints(new Set([2]), dir, signal));
        expect(written.map((item) => item.page.pageNumber)).toEqual([2]);

        const pdfPath = join(dir, 'page-2.pdf');
        const pdf = await readFile(pdfPath);
        pdf[0] = pdf[0]! ^ 1;
        await writeFile(pdfPath, pdf);
        await expect(collect(iterateOcrPageCheckpoints(new Set([1, 2]), dir, signal))).rejects.toThrow('page 2');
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
        expect(written.map((item) => item.page.pageNumber)).toEqual([1]);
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
});

describe('describeOcrRecipePlan', () => {
    /** What the engine's plan for a pass recognizes with, apart from its files, resolution and outputs. */
    const engineRecipe = (languages: readonly string[], options: IOcrSearchablePdfOptions) => {
        const plan = createTesseractPassPlan({outputBase: '/work/out', languages, dpi: 300, options, outputs: {tsv: true}});
        return {
            languages: plan.languages,
            initVariables: plan.initVariables,
            ...(plan.runtime.psm === undefined ? {} : {psm: plan.runtime.psm}),
            ...(plan.runtime.thresholdingMethod === undefined ? {} : {thresholdingMethod: plan.runtime.thresholdingMethod}),
        };
    };

    it.each([
        ['Latin accurate, which keeps the dictionaries', ['eng'], {qualityProfile: 'accurate'}, [['eng'], ['ita_old'], ['fra']]],
        ['Latin balanced', ['eng', 'deu'], {qualityProfile: 'balanced'}, [['eng', 'deu'], ['ita_old'], ['fra']]],
        ['a poor Hebrew scan in a fixed layout', ['heb', 'eng'], {qualityProfile: 'poor-scan', pageSegmentationMode: 6}, [['heb', 'eng']]],
    ] as const)('records the recipe the engine runs for %s', (_label, languages, options, passLanguages) => {
        const [plan] = describeOcrRecipePlan([{pageNumber: requirePageNumber(1), languages: [...languages]}], options);
        expect(plan!.passes).toEqual(passLanguages.map((pass) => engineRecipe(pass, options)));
    });

    it('records the dictionaries as off only when the engine turns them off', () => {
        const recordedConfig = (options: IOcrSearchablePdfOptions) =>
            describeOcrRecipePlan([{pageNumber: requirePageNumber(1), languages: ['eng']}], options)[0]!.passes[0]!.initVariables;
        expect(recordedConfig({qualityProfile: 'accurate'})).not.toContainEqual(['load_system_dawg', '0']);
        expect(recordedConfig({qualityProfile: 'balanced'})).toContainEqual(['load_system_dawg', '0']);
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
