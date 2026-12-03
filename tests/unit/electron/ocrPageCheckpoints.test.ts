import {createHash} from 'node:crypto';
import {mkdir, mkdtemp, readdir, readFile, rm, stat, utimes, writeFile} from 'node:fs/promises';
import {existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import type {IDocumentRevisionInfo} from '@contracts/documentRevision';
import type {IOcrSearchablePdfOptions, TOcrDiagnosticCode} from '@contracts/electronApiOcr';
import {OCR_LANGUAGE_MODEL_SHA256} from '@contracts/ocrLanguages';
import {OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES} from '@contracts/ocrStructuredPageLayer';
import {requirePageNumber} from '@contracts/pageNumbers';
import {
    claimOcrCheckpointDir,
    createOcrCheckpointFingerprint,
    describeOcrRecipePlan,
    iterateOcrPageCheckpoints,
    persistOcrPageCheckpoint,
    resolveOcrRasterRecipeIdentity,
    restoreOcrPageCheckpoint,
} from '@electron/features/ocr/pipeline/ocrPageCheckpoints';
import {OCR_RASTER_PAINT_OPTIONS, OCR_RASTER_POLICY_VERSION} from '@electron/features/ocr/pipeline/popplerStage';
import {MULTILINGUAL_FUSION_RECIPE_REVISION} from '@ocr-core/multilingualFusion';
import type {IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
import {createTesseractPassPlan, resolveTesseractRecipe} from '@ocr-core/tesseractRecipe';
import {BROWSER_OCR_ENGINE_REVISION} from '@contracts/browserOcrEngine';
import {BROWSER_QPDF_ENGINE_WASM_SHA256} from '@contracts/browserQpdfEngine';
import {getScanCleanupEngineIdentitySync} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {getNativeToolBuildIdentity, getRuntimeToolArchiveIdentity} from '@electron/native-tools/runNativeToolCommand';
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

    it('stores the layer the writer reads beside a record naming its SHA-256', async () => {
        const dir = await makeCheckpointDir();
        const page = makeRecognizedPage();
        await persistOcrPageCheckpoint(dir, page);
        const layer = await readFile(join(dir, 'page-1.layer.json'));
        expect(JSON.parse(layer.toString('utf8'))).toEqual(page.layer);
        expect(JSON.parse(await readFile(join(dir, 'page-1.json'), 'utf8'))).toEqual({
            version: 6,
            layerSha256: createHash('sha256').update(layer).digest('hex'),
            page: {pageNumber: 1, diagnostics: page.diagnostics},
        });
        expect(existsSync(join(dir, 'page-1.pdf'))).toBe(false);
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

    it('rejects a legacy Poppler rasterBackend checkpoint while restoring a pdf-raster-host checkpoint', async () => {
        const dir = await makeCheckpointDir();
        const page = makeRecognizedPage({pageNumber: 1});
        await persistOcrPageCheckpoint(dir, page, {rasterBackend: 'pdf-raster-host'});
        const jsonPath = join(dir, 'page-1.json');
        const stored = JSON.parse(await readFile(jsonPath, 'utf8')) as Record<string, unknown>;
        await writeFile(jsonPath, JSON.stringify({...stored, rasterBackend: 'pdftoppm'}));

        // Legacy Poppler checkpoint misses cleanly and is purged on restore.
        expect(await restoreOcrPageCheckpoint(dir, 1, 'pdf-raster-host')).toBeNull();
        expect(existsSync(jsonPath)).toBe(false);
        expect(existsSync(join(dir, 'page-1.layer.json'))).toBe(false);

        // Host-rendered checkpoint persists, merges, and restores cleanly.
        const page2 = makeRecognizedPage({pageNumber: 2}, 'HostWord');
        await persistOcrPageCheckpoint(dir, page2, {rasterBackend: 'pdf-raster-host'});
        expect(await restoreOcrPageCheckpoint(dir, 2, 'pdf-raster-host')).toEqual(page2);
        const merged = await collect(iterateOcrPageCheckpoints(new Set([2]), dir, new AbortController().signal));
        expect(merged).toEqual([{pageNumber: 2, layerPath: join(dir, 'page-2.layer.json')}]);
    });

    it('rejects persisting an oversized (>16 MiB) page layer before writing any checkpoint files', async () => {
        const dir = await makeCheckpointDir();
        const oversizedPage = makeRecognizedPage({}, 'a'.repeat(OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES));

        await expect(persistOcrPageCheckpoint(dir, oversizedPage)).rejects.toThrow(RangeError);
        expect(await readdir(dir)).toEqual([]);
    });

    it('starts over from a version 5 checkpoint, which held a Tesseract page PDF', async () => {
        const dir = await makeCheckpointDir();
        await writeFile(join(dir, 'page-1.pdf'), '%PDF-1.7\n%%EOF\n');
        await writeFile(
            join(dir, 'page-1.json'),
            JSON.stringify({version: 5, pdfSha256: 'a'.repeat(64), page: {pageNumber: 1, diagnostics: []}}),
        );
        expect(await restoreOcrPageCheckpoint(dir, 1)).toBeNull();
        expect(existsSync(join(dir, 'page-1.json'))).toBe(false);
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

    it('changes the checkpoint fingerprint relative to the pre-PR-C recipe without early-print revision and pass modes', () => {
        const earlyPrintJob = {
            ...job,
            pages: [{pageNumber: requirePageNumber(1), languages: ['lat']}],
        };
        const [plan] = describeOcrRecipePlan(earlyPrintJob.pages, earlyPrintJob.options);
        const prePrCLegacyFingerprint = createHash('sha256')
            .update(
                JSON.stringify({
                    sourcePdfPath: earlyPrintJob.sourcePdfPath,
                    documentRevision: earlyPrintJob.documentRevision.token,
                    pages: earlyPrintJob.pages,
                    options: earlyPrintJob.options,
                    recipe: {
                        version: 6,
                        engine: BROWSER_OCR_ENGINE_REVISION,
                        scanCleanup: getNativeToolBuildIdentity('evb-scan-cleanup'),
                        pageOps: getNativeToolBuildIdentity('evb-pdf-page-ops'),
                        poppler: getRuntimeToolArchiveIdentity('poppler'),
                        qpdf: BROWSER_QPDF_ENGINE_WASM_SHA256,
                        plan: [{passes: plan!.passes, models: plan!.models}],
                    },
                }),
            )
            .digest('hex');
        expect(createOcrCheckpointFingerprint(earlyPrintJob)).not.toBe(prePrCLegacyFingerprint);
        expect(plan).toHaveProperty('earlyPrint');

        // Single-language `fra` reuses the base pass instead of scheduling a duplicate `fra` pass.
        const [fraPlan] = describeOcrRecipePlan([{pageNumber: requirePageNumber(1), languages: ['fra']}], earlyPrintJob.options);
        expect(fraPlan!.passes.map((pass) => pass.languages)).toEqual([['fra'], ['ita_old']]);
        expect(fraPlan).toMatchObject({
            earlyPrint: {
                passes: expect.arrayContaining([expect.objectContaining({role: 'ligatures', reusedFromBase: true})]),
            },
        });
    });
    it('distinguishes Primary language order for multi-script selections and includes fusion revision metadata', () => {
        const engPrimaryJob = {
            ...job,
            pages: [{pageNumber: requirePageNumber(1), languages: ['eng', 'heb']}],
        };
        const hebPrimaryJob = {
            ...job,
            pages: [{pageNumber: requirePageNumber(1), languages: ['heb', 'eng']}],
        };
        const engPrimary = createOcrCheckpointFingerprint(engPrimaryJob);
        const hebPrimary = createOcrCheckpointFingerprint(hebPrimaryJob);
        expect(engPrimary).not.toBe(hebPrimary);

        const [engPlan] = describeOcrRecipePlan(engPrimaryJob.pages, job.options);
        const [hebPlan] = describeOcrRecipePlan(hebPrimaryJob.pages, job.options);
        const expectedModels = [
            ['eng', OCR_LANGUAGE_MODEL_SHA256.eng],
            ['heb', OCR_LANGUAGE_MODEL_SHA256.heb],
        ];
        const expectedEngPlan = {
            passes: [resolveTesseractRecipe(['eng'], job.options), resolveTesseractRecipe(['heb'], job.options)],
            models: expectedModels,
            multilingualFusion: {
                revision: MULTILINGUAL_FUSION_RECIPE_REVISION,
                primaryLanguage: 'eng',
                primaryDirection: 'ltr',
                scripts: ['latin', 'hebrew'],
            },
        };
        const expectedHebPlan = {
            passes: [resolveTesseractRecipe(['heb'], job.options), resolveTesseractRecipe(['eng'], job.options)],
            models: expectedModels,
            multilingualFusion: {
                revision: MULTILINGUAL_FUSION_RECIPE_REVISION,
                primaryLanguage: 'heb',
                primaryDirection: 'rtl',
                scripts: ['hebrew', 'latin'],
            },
        };
        expect(engPlan).toEqual(expectedEngPlan);
        expect(hebPlan).toEqual(expectedHebPlan);
        expect(engPlan).not.toHaveProperty('earlyPrint');
        expect(hebPlan).not.toHaveProperty('earlyPrint');

        const raster = resolveOcrRasterRecipeIdentity();
        const scanCleanup = getScanCleanupEngineIdentitySync();
        expect(scanCleanup).toMatchObject({
            engine: 'wasm',
            modules: {
                single: expect.stringMatching(/^[\da-f]{64}$/u),
                threads: expect.stringMatching(/^[\da-f]{64}$/u),
            },
            runner: expect.any(String),
        });
        const buildExpectedFingerprint = (
            targetJob: typeof engPrimaryJob,
            plan: Record<string, unknown>,
            recipeVersion = 10,
            scanCleanupIdentity: unknown = scanCleanup,
            includePoppler = false,
        ) =>
            createHash('sha256')
                .update(
                    JSON.stringify({
                        sourcePdfPath: targetJob.sourcePdfPath,
                        documentRevision: targetJob.documentRevision.token,
                        pages: targetJob.pages,
                        options: targetJob.options,
                        recipe: {
                            version: recipeVersion,
                            engine: BROWSER_OCR_ENGINE_REVISION,
                            scanCleanup: scanCleanupIdentity,
                            pageOps: getNativeToolBuildIdentity('evb-pdf-page-ops'),
                            ...(includePoppler ? {poppler: getRuntimeToolArchiveIdentity('poppler')} : {}),
                            qpdf: BROWSER_QPDF_ENGINE_WASM_SHA256,
                            raster,
                            plan: [plan],
                        },
                    }),
                )
                .digest('hex');

        expect(engPrimary).toBe(buildExpectedFingerprint(engPrimaryJob, expectedEngPlan));
        expect(hebPrimary).toBe(buildExpectedFingerprint(hebPrimaryJob, expectedHebPlan));
        // Pre-P2-13 v9 checkpoint recipe with Poppler archive identity misses cleanly.
        expect(engPrimary).not.toBe(buildExpectedFingerprint(engPrimaryJob, expectedEngPlan, 9, scanCleanup, true));
        // Native-era v8 checkpoint recipe misses the Wasm scan-cleanup identity.
        expect(engPrimary).not.toBe(
            buildExpectedFingerprint(engPrimaryJob, expectedEngPlan, 8, getNativeToolBuildIdentity('evb-scan-cleanup'), true),
        );
        // Changing the Wasm module digest or runner revision invalidates checkpoints.
        expect(
            createOcrCheckpointFingerprint({
                ...engPrimaryJob,
                scanCleanup: {...scanCleanup!, modules: {single: '0'.repeat(64), threads: null}},
            }),
        ).not.toBe(engPrimary);
        // Dropping the Primary-order fusion metadata (for the exact same `pages`) must change the fingerprint.
        const {multilingualFusion: _omitted, ...planWithoutFusion} = expectedEngPlan;
        expect(engPrimary).not.toBe(buildExpectedFingerprint(engPrimaryJob, planWithoutFusion));
        expect(engPrimary).not.toBe(buildExpectedFingerprint(engPrimaryJob, expectedEngPlan, 7, scanCleanup, true));
        expect(engPrimary).not.toBe(buildExpectedFingerprint(engPrimaryJob, expectedEngPlan, 6, scanCleanup, true));
    });

    it('drops Poppler archive from the recipe and isolates checkpoints across PDF.js asset digests, paint options, and raster policy version', () => {
        const hostRaster = resolveOcrRasterRecipeIdentity();

        expect(hostRaster).toMatchObject({
            backend: 'pdf-raster-host',
            policyVersion: OCR_RASTER_POLICY_VERSION,
            paintOptions: {
                intent: OCR_RASTER_PAINT_OPTIONS.intent,
                annotations: OCR_RASTER_PAINT_OPTIONS.annotations,
                channels: OCR_RASTER_PAINT_OPTIONS.channels,
            },
        });
        expect(hostRaster.pdfjsVersion).toMatch(/^\d+\.\d+\.\d+/u);
        expect(hostRaster.pdfjsAssetDigest).toMatch(/^[\da-f]{64}$/u);

        const hostFp = createOcrCheckpointFingerprint({...job, raster: hostRaster});

        // Pre-P2-13 v9 fingerprint with Poppler archive identity misses cleanly.
        const legacyV9Fp = createHash('sha256')
            .update(
                JSON.stringify({
                    sourcePdfPath: job.sourcePdfPath,
                    documentRevision: job.documentRevision.token,
                    pages: job.pages,
                    options: job.options,
                    recipe: {
                        version: 9,
                        engine: BROWSER_OCR_ENGINE_REVISION,
                        scanCleanup: getScanCleanupEngineIdentitySync(),
                        pageOps: getNativeToolBuildIdentity('evb-pdf-page-ops'),
                        poppler: getRuntimeToolArchiveIdentity('poppler'),
                        qpdf: BROWSER_QPDF_ENGINE_WASM_SHA256,
                        raster: hostRaster,
                        plan: describeOcrRecipePlan(job.pages, job.options),
                    },
                }),
            )
            .digest('hex');
        expect(hostFp).not.toBe(legacyV9Fp);

        // Old version-7 pdftoppm fingerprint without raster identity never matches.
        const legacyV7Fp = createHash('sha256')
            .update(
                JSON.stringify({
                    sourcePdfPath: job.sourcePdfPath,
                    documentRevision: job.documentRevision.token,
                    pages: job.pages,
                    options: job.options,
                    recipe: {
                        version: 7,
                        engine: BROWSER_OCR_ENGINE_REVISION,
                        scanCleanup: getNativeToolBuildIdentity('evb-scan-cleanup'),
                        pageOps: getNativeToolBuildIdentity('evb-pdf-page-ops'),
                        poppler: getRuntimeToolArchiveIdentity('poppler'),
                        qpdf: BROWSER_QPDF_ENGINE_WASM_SHA256,
                        plan: describeOcrRecipePlan(job.pages, job.options),
                    },
                }),
            )
            .digest('hex');
        expect(hostFp).not.toBe(legacyV7Fp);

        // Changing PDF.js asset digest, version, paint options, or raster policy version invalidates checkpoints.
        expect(
            createOcrCheckpointFingerprint({
                ...job,
                raster: {...hostRaster, pdfjsAssetDigest: 'a'.repeat(64)},
            }),
        ).not.toBe(hostFp);
        expect(
            createOcrCheckpointFingerprint({
                ...job,
                raster: {...hostRaster, pdfjsVersion: '9.9.9'},
            }),
        ).not.toBe(hostFp);
        expect(
            createOcrCheckpointFingerprint({
                ...job,
                raster: {
                    ...hostRaster,
                    paintOptions: {...hostRaster.paintOptions, annotations: 'disable'},
                },
            }),
        ).not.toBe(hostFp);
        expect(
            createOcrCheckpointFingerprint({
                ...job,
                raster: {
                    ...hostRaster,
                    paintOptions: {...hostRaster.paintOptions, intent: 'print'},
                },
            }),
        ).not.toBe(hostFp);
        expect(
            createOcrCheckpointFingerprint({
                ...job,
                raster: {
                    ...hostRaster,
                    paintOptions: {...hostRaster.paintOptions, channels: 1},
                },
            }),
        ).not.toBe(hostFp);
        expect(
            createOcrCheckpointFingerprint({
                ...job,
                raster: {...hostRaster, policyVersion: hostRaster.policyVersion + 1},
            }),
        ).not.toBe(hostFp);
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
});

describe('describeOcrRecipePlan', () => {
    /** What the engine's plan for a pass recognizes with, apart from its files, resolution and outputs. */
    const engineRecipe = (languages: readonly string[], options: IOcrSearchablePdfOptions) => {
        const plan = createTesseractPassPlan({outputBase: '/work/out', languages, dpi: 300, options});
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
        [
            'a poor Hebrew-primary multilingual scan in a fixed layout',
            ['heb', 'eng'],
            {qualityProfile: 'poor-scan', pageSegmentationMode: 6},
            [['heb'], ['eng']],
        ],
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

    it('derives early-print pass entries from createTesseractPassPlan including lstm_choice_mode, hocrCharBoxes, and initKey', () => {
        const options: IOcrSearchablePdfOptions = {qualityProfile: 'poor-scan', pageSegmentationMode: 6};
        const [plan] = describeOcrRecipePlan([{pageNumber: requirePageNumber(1), languages: ['lat']}], options);
        const expectedBase = createTesseractPassPlan({outputBase: '/work/base', languages: ['lat'], dpi: 300, options, characters: true});
        const expectedLongS = createTesseractPassPlan({
            outputBase: '/work/longS',
            languages: ['ita_old'],
            dpi: 300,
            options,
            characters: true,
        });
        const expectedLigatures = createTesseractPassPlan({
            outputBase: '/work/ligatures',
            languages: ['fra'],
            dpi: 300,
            options,
            characters: false,
        });

        expect(plan!.earlyPrint?.passes).toEqual([
            {
                role: 'base',
                languages: expectedBase.languages,
                models: expectedBase.models,
                initVariables: expectedBase.initVariables,
                initKey: expectedBase.initKey,
                hocrCharBoxes: true,
                psm: 6,
                thresholdingMethod: 'sauvola',
            },
            {
                role: 'longS',
                languages: expectedLongS.languages,
                models: expectedLongS.models,
                initVariables: expectedLongS.initVariables,
                initKey: expectedLongS.initKey,
                hocrCharBoxes: true,
                psm: 6,
                thresholdingMethod: 'sauvola',
            },
            {
                role: 'ligatures',
                languages: expectedLigatures.languages,
                models: expectedLigatures.models,
                initVariables: expectedLigatures.initVariables,
                initKey: expectedLigatures.initKey,
                hocrCharBoxes: false,
                psm: 6,
                thresholdingMethod: 'sauvola',
            },
        ]);
        expect(expectedBase.initVariables).toContainEqual(['lstm_choice_mode', '2']);
        expect(expectedLongS.initVariables).toContainEqual(['lstm_choice_mode', '2']);
        expect(expectedLigatures.initVariables).not.toContainEqual(['lstm_choice_mode', '2']);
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
