import { existsSync, readFileSync } from 'node:fs';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { createCanvas } from '@napi-rs/canvas';
import { PDFDocument } from 'pdf-lib';
import { afterEach, describe, expect, it } from 'vitest';
import {
    buildOcrJobRequest,
    classifyOcrPreprocessingState,
    createEvbEngineServer,
    createLosslessRasterPdf,
    expandRequiredOcrModels,
    extractPageOcrMeasurement,
    OCR_QUALITY_RECOGNITION_PRESETS,
    ocrLayerText,
    ocrLayerWords,
    parseEvbEngineEvent,
    POOR_SCAN_OCR_RECOGNITION_OPTIONS,
    readOcrCheckpoints,
    resolveOcrJobModelInputs,
    runEvbEngineJob,
} from '@scripts/ocrQualityEngine.mjs';
import { resolveEvbEngineBinary } from '@scripts/lib/evbEngineBinary.mjs';

const tempDirs: string[] = [];

async function makeTempDir(prefix: string) {
    const root = resolve('.devkit/tmp');
    await mkdir(root, { recursive: true });
    const dir = await mkdtemp(join(root, prefix));
    tempDirs.push(dir);
    return dir;
}

afterEach(async () => {
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop();
        if (dir) {
            await rm(dir, { recursive: true, force: true });
        }
    }
});

describe('OCR quality evb-engine helpers', () => {
    it('rejects viewer-only damage even when raw OCR, printed text and all key tokens are correct', async () => {
        const { legacyErrorLimitFailures } = await import(resolve('scripts/test-ocr-quality-corpus.mjs'));
        const { measureOcrQuality } = await import('@scripts/ocrQualityMetrics.mjs');
        const reference = 'Receipt for the full amount 145.90';
        const good = measureOcrQuality(reference, reference);
        const lost = measureOcrQuality(reference, '145.90');
        const ceilings = { maxCer: 0.12, maxWer: 0.2 };
        expect(legacyErrorLimitFailures(ceilings, good, good, good)).toEqual([]);
        expect(legacyErrorLimitFailures(ceilings, good, lost, good)).toEqual([
            expect.stringContaining('viewerText faithful CER'),
            expect.stringContaining('viewerText faithful WER'),
        ]);
        expect(legacyErrorLimitFailures(ceilings, good, good, lost)).toHaveLength(2);
    });

    it('writes a failed full outcome if the only error is in a clean language', async () => {
        const { fullQualityOutcome } = await import(resolve('scripts/test-ocr-quality-corpus.mjs'));
        const { LANGUAGE_CODES } = await import(resolve('scripts/ocrLanguageQualityFixtures.mjs'));
        const report = {
            fixture: { pageCount: LANGUAGE_CODES.length, extractorPageCounts: { viewerText: LANGUAGE_CODES.length } },
            languages: LANGUAGE_CODES.map((language: string) => ({
                language,
                sampleCount: 1,
                invalidFixtureCount: 0,
                coverageGaps: [],
                scores: {
                    rawOcr: { faithful: { cer: 0, wer: 0 } },
                    viewerText: { faithful: { cer: 0, wer: 0 } },
                    popplerText: { faithful: { cer: 0, wer: 0 } },
                },
            })),
        };
        expect(fullQualityOutcome([], report)).toEqual({ status: 'passed', failures: [] });
        report.languages.find((row: { language: string }) => row.language === 'eng').scores.viewerText.faithful.wer = 0.01;
        expect(fullQualityOutcome([], report)).toMatchObject({
            status: 'failed',
            failures: [{ id: 'clean-languages', failures: expect.arrayContaining([expect.stringContaining('eng: viewerText wer')]) }],
        });
    });

    it('resolves evb-engine binary from EVB_ENGINE_PATH or standard workspace paths', () => {
        const envHit = resolveEvbEngineBinary('/repo', {
            env: { EVB_ENGINE_PATH: '/custom/bin/evb-engine' },
            exists: (path) => path === '/custom/bin/evb-engine',
        });
        expect(envHit).toMatchObject({
            binaryPath: '/custom/bin/evb-engine',
            source: 'env',
        });

        const discovered = resolveEvbEngineBinary('/repo', {
            env: {},
            platform: 'darwin',
            arch: 'arm64',
            exists: (path) => path === '/repo/.tmp/evb-engine/darwin-arm64/bin/evb-engine',
        });
        expect(discovered.binaryPath).toBe('/repo/.tmp/evb-engine/darwin-arm64/bin/evb-engine');
        expect(discovered.source).toBe('discovered');

        const windowsRelease = resolveEvbEngineBinary('/repo', {
            env: {},
            platform: 'win32',
            arch: 'x64',
            exists: (path) =>
                path.endsWith('x86_64-pc-windows-msvc/release/evb-engine.exe') ||
                path.endsWith('x86_64-pc-windows-msvc\\release\\evb-engine.exe'),
        });
        expect(windowsRelease.binaryPath).toContain('evb-engine.exe');

        const missing = resolveEvbEngineBinary('/repo', {
            env: {},
            exists: () => false,
        });
        expect(missing.binaryPath).toBeNull();
    });

    it('expands required sub-languages and lazy early-print models in exact input order', () => {
        expect(expandRequiredOcrModels(['eng+ell', 'rus'])).toEqual(['eng', 'ell', 'grc', 'rus']);
        expect(expandRequiredOcrModels(['lat'], { requireEarlyPrintModels: true })).toEqual(['lat', 'ita_old', 'fra', 'lat_dictionary']);

        const existing = new Set([
            '/tess/lat.traineddata',
            '/tess/ita_old.traineddata',
            '/tess/fra.traineddata',
            '/tess/lat_dictionary.traineddata',
        ]);
        const resolved = resolveOcrJobModelInputs({
            tessdataDirectory: '/tess',
            requiredLanguages: ['lat'],
            exists: (path) => existing.has(path),
        });
        expect(resolved.missingModels).toEqual([]);
        expect(resolved.models).toEqual(['lat', 'ita_old', 'fra', 'lat_dictionary']);
        expect(resolved.modelPaths).toEqual([
            '/tess/lat.traineddata',
            '/tess/ita_old.traineddata',
            '/tess/fra.traineddata',
            '/tess/lat_dictionary.traineddata',
        ]);

        const missingModel = resolveOcrJobModelInputs({
            tessdataDirectory: '/tess',
            requiredLanguages: ['ell'],
            exists: (path) => path === '/tess/ell.traineddata',
        });
        expect(missingModel.missingModels).toEqual(['grc']);
    });

    it('builds protocol-valid evb-engine OCR requests and enforces invariants', () => {
        const request = buildOcrJobRequest({
            sourcePdfPath: '/work/source.pdf',
            scratchDir: '/work/scratch',
            pages: { kind: 'pages', pages: [{ pageNumber: 1, languages: ['eng', 'rus'] }] },
            models: ['eng', 'rus'],
            modelPaths: ['/tess/eng.traineddata', '/tess/rus.traineddata'],
            renderDpi: 300,
            recognitionOptions: POOR_SCAN_OCR_RECOGNITION_OPTIONS,
            cores: 2,
            memoryMb: 2048,
        });
        expect(request).toEqual({
            inputs: ['/work/source.pdf', '/tess/eng.traineddata', '/tess/rus.traineddata'],
            scratch: '/work/scratch',
            job: {
                kind: 'ocr',
                options: {
                    pages: { kind: 'pages', pages: [{ pageNumber: 1, languages: ['eng', 'rus'] }] },
                    models: ['eng', 'rus'],
                    renderDpi: 300,
                    qualityProfile: 'poor-scan',
                    preprocessingMode: 'clean',
                    supersessionPolicy: 'replace-all',
                    replaceAllAcknowledged: true,
                },
            },
            cores: 2,
            memoryMb: 2048,
        });

        expect(() =>
            buildOcrJobRequest({
                sourcePdfPath: '/work/source.pdf',
                scratchDir: '/work/scratch',
                pages: { kind: 'all', languages: ['eng'] },
                models: ['eng'],
                modelPaths: [],
            }),
        ).toThrow(/model count/u);

        expect(() =>
            buildOcrJobRequest({
                sourcePdfPath: '/work/source.pdf',
                scratchDir: '/work/scratch',
                pages: { kind: 'all', languages: ['eng'] },
                models: ['eng'],
                modelPaths: ['/tess/eng.traineddata'],
                supersessionPolicy: 'replace-all',
                replaceAllAcknowledged: false,
            }),
        ).toThrow(/replaceAllAcknowledged=true/u);

        expect(Object.keys(OCR_QUALITY_RECOGNITION_PRESETS)).toEqual(['defaults', 'balanced-clean', 'accurate', 'poor-scan']);
    });

    it('embeds PNG and JPEG rasters losslessly into real single-page PDFs at exact physical DPI', async () => {
        const dir = await makeTempDir('ocr-quality-pdf-');
        const canvas = createCanvas(300, 150);
        const ctx = canvas.getContext('2d');
        ctx.fillStyle = '#ffffff';
        ctx.fillRect(0, 0, 300, 150);
        const png = canvas.toBuffer('image/png');
        const pngPdfPath = join(dir, 'from-png.pdf');
        const pngResult = await createLosslessRasterPdf({
            raster: png,
            dpi: 300,
            outputPath: pngPdfPath,
        });
        expect(pngResult).toMatchObject({ width: 300, height: 150, dpi: 300, format: 'png' });
        expect(existsSync(pngPdfPath)).toBe(true);
        const loadedPngPdf = await PDFDocument.load(readFileSync(pngPdfPath));
        expect(loadedPngPdf.getPageCount()).toBe(1);
        expect(loadedPngPdf.getPage(0).getSize()).toEqual({ width: 72, height: 36 });

        const jpg = readFileSync(resolve('tests/fixtures/electron/early-print/breviary-1677-rubrics.jpg'));
        const jpgPdfPath = join(dir, 'from-jpg.pdf');
        const jpgResult = await createLosslessRasterPdf({
            raster: jpg,
            dpi: 72,
            outputPath: jpgPdfPath,
        });
        expect(jpgResult).toMatchObject({ width: 880, height: 960, dpi: 72, format: 'jpeg' });
        const loadedJpgPdf = await PDFDocument.load(readFileSync(jpgPdfPath));
        expect(loadedJpgPdf.getPage(0).getSize()).toEqual({ width: 880, height: 960 });
    });

    it('reads per-page checkpoints for both written and no-text-recognized outcomes and classifies preprocessing', async () => {
        const dir = await makeTempDir('ocr-quality-checkpoint-');
        const identityDir = join(dir, 'abc123');
        await mkdir(identityDir, { recursive: true });
        await writeFile(join(identityDir, 'output'), Buffer.from('%PDF-1.4\n'));
        await writeFile(
            join(identityDir, 'page-1.json'),
            JSON.stringify({
                version: 1,
                pageNumber: 1,
                layer: {
                    rasterWidthPx: 1440,
                    rasterHeightPx: 480,
                    blocks: [
                        {
                            lines: [
                                {
                                    bbox: [90, 80, 620, 140],
                                    direction: 'ltr',
                                    words: [
                                        { text: 'INVOICE', bbox: [90, 80, 320, 140], direction: 'ltr', spaceAfter: true },
                                        { text: 'INV-2048', bbox: [340, 80, 620, 140], direction: 'ltr', spaceAfter: false },
                                    ],
                                },
                            ],
                        },
                    ],
                },
                text: 'INVOICE INV-2048',
                words: [
                    { text: 'INVOICE', bbox: [90, 80, 320, 140], confidence: 95.5 },
                    { text: 'INV-2048', bbox: [340, 80, 620, 140], confidence: 93.5 },
                ],
                meanConfidence: 94.5,
                diagnostics: [],
            }),
        );

        const { checkpoints } = await readOcrCheckpoints(dir, 'abc123/output');
        const cp = checkpoints.get(1);
        expect(cp).toBeDefined();
        expect(ocrLayerText(cp?.layer)).toBe('INVOICE INV-2048');
        expect(ocrLayerWords(cp?.layer)).toHaveLength(2);

        const measured = extractPageOcrMeasurement({
            pageNumber: 1,
            checkpoint: cp,
            report: {
                outcome: 'written',
                pageCount: 1,
                requestedPages: 1,
                recognizedPages: 1,
                neededModels: [],
                optionalModels: [],
                errors: [],
                diagnostics: [],
                omittedCount: 0,
            },
            preprocessingMode: 'clean',
        });
        expect(measured).toMatchObject({
            text: 'INVOICE INV-2048',
            wordCount: 2,
            meanConfidence: 94.5,
            preprocessing: 'clean-applied',
            imageWidth: 1440,
            imageHeight: 480,
        });

        expect(classifyOcrPreprocessingState('clean', [{ code: 'OCR_PREPROCESSING_FAILED', severity: 'warning', message: 'failed' }])).toBe(
            'raw-fallback',
        );
        expect(classifyOcrPreprocessingState('off', [])).toBe('off');

        // Also reads checkpoints when result.output is null (e.g. blank control no-text-recognized).
        const blankDir = await makeTempDir('ocr-quality-blank-');
        const blankIdentity = join(blankDir, 'def456');
        await mkdir(blankIdentity, { recursive: true });
        await writeFile(
            join(blankIdentity, 'page-1.json'),
            JSON.stringify({
                version: 1,
                pageNumber: 1,
                layer: null,
                text: '',
                words: [],
                meanConfidence: null,
                diagnostics: [
                    {
                        code: 'OCR_NO_TEXT_RECOGNIZED',
                        severity: 'warning',
                        message: 'No text was recognized',
                        pageNumber: 1,
                    },
                ],
            }),
        );
        const blankRead = await readOcrCheckpoints(blankDir, null);
        expect(blankRead.checkpoints.get(1)).toMatchObject({
            pageNumber: 1,
            layer: null,
            text: '',
            words: [],
            meanConfidence: null,
        });
    });

    it('executes NDJSON run and serve protocol cleanly over stdio', async () => {
        const dir = await makeTempDir('ocr-quality-stdio-');
        const fakeEnginePath = join(dir, 'fake-evb-engine.mjs');
        await writeFile(
            fakeEnginePath,
            `#!/usr/bin/env node
import { createInterface } from 'node:readline';
const mode = process.argv[2];
const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
for await (const line of rl) {
    if (!line.trim()) continue;
    const req = JSON.parse(line);
    if (req.job?.kind === 'fail') {
        process.stdout.write(JSON.stringify({ type: 'error', code: 'invalid-request', message: 'forced error' }) + '\\n');
        if (mode === 'run') process.exit(1);
        continue;
    }
    process.stdout.write(JSON.stringify({ type: 'progress', completed: 0, total: 1 }) + '\\n');
    process.stdout.write(JSON.stringify({ type: 'progress', completed: 1, total: 1 }) + '\\n');
    process.stdout.write(JSON.stringify({ type: 'result', result: { output: 'id/output', kind: req.job.kind, report: { ok: true, count: req.inputs.length } } }) + '\\n');
    if (mode === 'run') break;
}
`,
            { mode: 0o755 },
        );

        expect(parseEvbEngineEvent('{"type":"progress","completed":1,"total":3}')).toEqual({
            type: 'progress',
            completed: 1,
            total: 3,
        });

        const runRes = await runEvbEngineJob(fakeEnginePath, {
            inputs: ['/a.pdf', '/eng.traineddata'],
            scratch: dir,
            job: { kind: 'ocr', options: {} },
        });
        expect(runRes.progressEvents).toEqual([
            { completed: 0, total: 1 },
            { completed: 1, total: 1 },
        ]);
        expect(runRes.result).toEqual({
            output: 'id/output',
            kind: 'ocr',
            report: { ok: true, count: 2 },
        });

        await expect(
            runEvbEngineJob(fakeEnginePath, {
                inputs: ['/a.pdf'],
                scratch: dir,
                job: { kind: 'fail' },
            }),
        ).rejects.toMatchObject({ code: 'invalid-request', message: 'forced error' });

        const server = createEvbEngineServer(fakeEnginePath);
        try {
            const r1 = await server.execute({ inputs: ['/a.pdf'], scratch: dir, job: { kind: 'search', options: {} } });
            const r2 = await server.execute({ inputs: ['/b.pdf', '/c.pdf'], scratch: dir, job: { kind: 'pdf-structure', options: {} } });
            expect(r1).toMatchObject({ kind: 'search', report: { ok: true, count: 1 } });
            expect(r2).toMatchObject({ kind: 'pdf-structure', report: { ok: true, count: 2 } });
        } finally {
            await server.close();
        }
    });

    it('keeps the production OCR quality runner free of legacy TS pipeline, tesseract, qpdf, scan, and page-ops worker dependencies', () => {
        const runnerSource = readFileSync(resolve('scripts/test-ocr-quality-corpus.mjs'), 'utf8');
        const engineSource = readFileSync(resolve('scripts/ocrQualityEngine.mjs'), 'utf8');
        const combined = `${runnerSource}\n${engineSource}`;
        for (const forbidden of [
            'runOcrJob',
            'runProductionOcrQualityCase',
            'tesseractEngine',
            'evb-tesseract',
            'scanCleanupCliAdapters',
            'scan-cleanup-engine-worker',
            'pdf-page-ops-worker',
            'evb-pdf-page-ops.wasm',
            'evb-scan-cleanup.wasm',
            'pageOpsQpdfTestLane',
            'desktopWasmWorkerPool',
            'WebAssembly.compile',
            'WebAssembly.instantiate',
        ]) {
            expect(combined).not.toContain(forbidden);
        }
        // Independent readers remain preserved.
        expect(runnerSource).toContain('pdftotext');
        expect(engineSource).toContain('packages/pdf-core/pdfPageText.ts');
    });

    it('labels checkpoint layer text vs candidate word stages while keeping existing keys and numeric scores', async () => {
        const { scoreCleanLanguageSamples, formatCleanLanguageSummary } = await import(resolve('scripts/test-ocr-quality-corpus.mjs'));
        const manifest = {
            pages: [
                {
                    id: 'eng-1',
                    kind: 'language',
                    language: 'eng',
                    pageNumber: 1,
                    text: 'alpha beta gamma delta',
                    coverage: { valid: true, missingGlyphs: [] },
                },
            ],
        };
        const checkpoints = new Map([
            [
                1,
                {
                    pageNumber: 1,
                    text: 'alpha beta gamma delta',
                    layer: {
                        rasterWidthPx: 1000,
                        rasterHeightPx: 400,
                        blocks: [
                            {
                                lines: [
                                    {
                                        words: [
                                            { text: 'alpha', bbox: [10, 10, 100, 40], spaceAfter: true },
                                            { text: 'beta', bbox: [110, 10, 200, 40], spaceAfter: true },
                                            { text: 'gamma', bbox: [210, 10, 320, 40], spaceAfter: true },
                                            { text: 'delta', bbox: [330, 10, 440, 40], spaceAfter: false },
                                        ],
                                    },
                                ],
                            },
                        ],
                    },
                    words: [
                        { text: 'alpha', bbox: [10, 10, 100, 40], confidence: 90 },
                        { text: 'beta', bbox: [110, 10, 200, 40], confidence: 80 },
                        { text: 'gamma', bbox: [210, 10, 320, 40], confidence: 70 },
                        { text: 'delta', bbox: [330, 10, 440, 40], confidence: 60 },
                        { text: 'filtered', bbox: [450, 10, 540, 40], confidence: 50 },
                    ],
                    meanConfidence: 70,
                },
            ],
        ]);
        const languages = scoreCleanLanguageSamples(manifest, checkpoints, ['alpha beta gamma delta'], ['alpha beta gamma delta']);
        const eng = languages.find((entry: { language: string }) => entry.language === 'eng');
        expect(eng).toBeDefined();
        expect(eng.wordCount).toBe(5);
        expect(eng.meanConfidence).toBe(70);
        expect(eng.scores.rawOcr.faithful.cer).toBe(0);
        expect(eng.scores.viewerText.faithful.cer).toBe(0);
        expect(eng.scores.popplerText.faithful.cer).toBe(0);
        expect(eng.measurementStages).toEqual({
            rawOcr: 'checkpoint-layer-text',
            wordCount: 'checkpoint-candidate-words',
            meanConfidence: 'checkpoint-candidate-words',
            viewerText: 'searchable-pdf-viewer-text',
            popplerText: 'searchable-pdf-poppler-text',
        });

        const summary = formatCleanLanguageSummary({
            languages,
            measurementStages: eng.measurementStages,
        });
        expect(summary).toContain('rawOcr=checkpoint-layer-text');
        expect(summary).toContain('wordCount=checkpoint-candidate-words');
        expect(summary).toContain('meanConfidence=checkpoint-candidate-words');
        expect(summary).toContain('viewerText=searchable-pdf-viewer-text');
        expect(summary).toContain('popplerText=searchable-pdf-poppler-text');
    });
});
