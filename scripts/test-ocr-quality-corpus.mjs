import {execFile} from 'node:child_process';
import {access, copyFile, mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile} from 'node:fs/promises';
import {constants as fsConstants, existsSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {basename, dirname, join, resolve} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {promisify} from 'node:util';
import {createCanvas, GlobalFonts} from '@napi-rs/canvas';
import {build} from 'esbuild';
import {PDFDocument} from 'pdf-lib';
import {findExternalExecutableOnPath, isBundledPopplerResourcePath, resolveExternalPdfOracle} from './externalPdfOracle.mjs';
import {measureOcrQuality, measureUnicodeMarks, retainsFaithfulCriticalToken, retainsCriticalToken} from './ocrQualityMetrics.mjs';
import {
    DEGRADATION_PROFILES,
    encodeOcrQualityPng,
    generateOcrLanguageQualityFixture,
    LANGUAGE_CODES,
    PAGE_DPI,
    transformPageGeometry,
    realizeOcrQualityProfile,
} from './ocrLanguageQualityFixtures.mjs';

const execFileAsync = promisify(execFile);
const scriptDir = dirname(fileURLToPath(import.meta.url));
const repositoryRoot = dirname(scriptDir);
const corpus = JSON.parse(await readFile(join(scriptDir, 'fixtures', 'ocr-quality-corpus.json'), 'utf8'));
function resolveOptionalExternalBinary(name, envVar) {
    const override = process.env[envVar]?.trim();
    if (override) {
        const isBare = !override.includes('/') && !override.includes('\\');
        if (isBare) {
            return findExternalExecutableOnPath(override) ?? override;
        }
        const resolved = resolve(override);
        if (isBundledPopplerResourcePath(resolved)) {
            throw new Error(`External oracle '${name}' (${envVar}="${resolved}") must not point into app-bundled resources.`);
        }
        return resolved;
    }
    return findExternalExecutableOnPath(name) ?? name;
}

// The OCR engine the app runs, as `scripts/ensure-wasm-artifacts.mjs` stages it.
const engineDirectory = process.env.EVB_OCR_ENGINE_DIR ?? join(repositoryRoot, 'public', 'wasm');
const scanCleanupWasmPath = join(repositoryRoot, 'public', 'wasm', 'evb-scan-cleanup.wasm');
const scanCleanupWorkerPath = join(repositoryRoot, 'dist-electron', 'scan-cleanup-engine-worker.js');
const pdftotext = resolveExternalPdfOracle('pdftotext');
const pdftoppm = resolveExternalPdfOracle('pdftoppm', {required: false}) ?? 'pdftoppm';
const qpdf = resolveOptionalExternalBinary('qpdf', 'EVB_QPDF_PATH');
const pdfPageOps = process.env.EVB_PDF_PAGE_OPS_PATH ?? join(repositoryRoot, 'public', 'wasm', 'evb-pdf-page-ops.wasm');
const required = process.env.EVB_OCR_QUALITY_REQUIRED === '1';
const degradedOptIn = required || process.env.EVB_OCR_QUALITY_DEGRADED === '1';
const tessdataDirectory = process.env.EVB_TESSDATA_PATH ?? join(repositoryRoot, 'resources', 'tesseract', 'tessdata');
const fontPath = join(repositoryRoot, 'public', 'pdf', 'standard_fonts', 'LiberationSans-Regular.ttf');
const scratchRoot = join(repositoryRoot, '.devkit', 'tmp');
await mkdir(scratchRoot, {recursive: true});
const workDirectory = await mkdtemp(join(scratchRoot, 'evb-ocr-quality-'));
// MLOCR-02/03 measure what users get: the popup defaults, or its Poor scan
// profile when EVB_OCR_QUALITY_OPTIONS=poor-scan. Both come from the shared
// contract once the production runner bundle loads.
const recognitionPreset = process.env.EVB_OCR_QUALITY_OPTIONS ?? 'defaults';
let recognitionOptions;
let runEngine;

function deterministicNoise(seed) {
    let state = seed >>> 0;
    return () => {
        state = (Math.imul(state, 1_664_525) + 1_013_904_223) >>> 0;
        return state / 0x1_0000_0000;
    };
}

function renderCorpusImage(testCase, index) {
    const width = 1_440;
    const height = 480;
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    const {profile} = testCase;
    context.fillStyle = `rgb(${profile.background}, ${profile.background - 2}, ${profile.background - 5})`;
    context.fillRect(0, 0, width, height);
    context.save();
    context.translate(width / 2, height / 2);
    context.rotate((profile.rotationDegrees * Math.PI) / 180);
    context.translate(-width / 2, -height / 2);
    context.fillStyle = `rgb(${profile.foreground}, ${profile.foreground}, ${profile.foreground})`;
    context.font = '50px EvbOcrCorpus';
    context.textBaseline = 'alphabetic';
    testCase.lines.forEach((line, lineIndex) => {
        context.fillText(line, 94, 130 + lineIndex * 112);
    });
    context.restore();

    const image = context.getImageData(0, 0, width, height);
    const random = deterministicNoise(0x45564200 + index);
    for (let pixel = 0; pixel < width * height; pixel += 1) {
        const offset = pixel * 4;
        const noise = Math.round((random() - 0.5) * profile.noiseAmplitude * 2);
        const row = Math.floor(pixel / width);
        const scanLine = row % profile.scanLineEvery === 0 ? -10 : 0;
        const speckle = pixel % profile.speckleEvery === 0 ? -55 : 0;
        for (let channel = 0; channel < 3; channel += 1) {
            image.data[offset + channel] = Math.max(0, Math.min(255, image.data[offset + channel] + noise + scanLine + speckle));
        }
    }
    context.putImageData(image, 0, 0);
    return encodeOcrQualityPng(canvas);
}

/**
 * Explicit native-CLI comparison adapter used ONLY when `EVB_SCAN_CLEANUP_PATH`
 * is explicitly configured by the caller. Production runs (no env override)
 * bundle the unmodified Wasm `tryPreprocessOcrImage` module with zero plugins.
 */
function createNativeScanCleanupComparisonPlugin(nativeBinary) {
    const serializedBinary = JSON.stringify(nativeBinary);
    return {
        name: 'evb-native-scan-cleanup-comparison',
        setup(buildApi) {
            // esbuild compiles plugin filter regexes with Go's RE2 engine, which does not support JS `/u` (`(?u)`).
            buildApi.onResolve({filter: /(?:^@electron\/features\/ocr\/pipeline\/|\/)tryPreprocessOcrImage(?:\.ts)?$/}, () => ({
                path: 'evb-native-scan-cleanup-comparison',
                namespace: 'evb-native-scan-cleanup-comparison',
            }));
            buildApi.onLoad({filter: /.*/, namespace: 'evb-native-scan-cleanup-comparison'}, () => ({
                loader: 'ts',
                resolveDir: repositoryRoot,
                contents: `
                    import {execFile} from 'node:child_process';
                    import {open, readFile, rm, stat} from 'node:fs/promises';
                    import {promisify} from 'node:util';
                    import {decode as decodePng} from 'fast-png';
                    import {requirePageNumber} from '@contracts/pageNumbers';
                    import {ocrAffineFromMatrix} from '@contracts/ocrStructuredPageLayer';
                    import {decodeNativeScanCleanupOutputMetadataJson} from '@contracts/scan-cleanup/nativeArtifactCodecs';
                    import {
                        createOcrPreprocessingGeometryDiagnostic,
                        createOcrScanCleanupOptions,
                        readOcrScanCleanupGeometry,
                        type TOcrScanCleanupMode,
                    } from '@contracts/scan-cleanup/ocrPreprocessing';
                    import type {IOcrDiagnostic} from '@contracts/electronApiOcr';
                    import {encodePnm, readPnmSize} from '@ocr-core/ppmRaster';
                    import type {IOcrPageRaster} from '@ocr-core/recognizeOcrPages';
                    import type {IOcrEngineImageFile} from '@electron/features/ocr/main/ocrEngineHostProtocol';
                    import type {TWorkerLog} from '@electron/features/ocr/pipeline/types';

                    const execFileAsync = promisify(execFile);
                    const NATIVE_SCAN_CLEANUP_BINARY = ${serializedBinary};
                    export const OCR_PREPROCESS_TIMEOUT_MS = 30_000;

                    export async function readOcrRasterDimensions(path: string): Promise<{width: number; height: number}> {
                        const handle = await open(path, 'r');
                        try {
                            const header = Buffer.alloc(64);
                            const {bytesRead} = await handle.read(header, 0, header.length, 0);
                            if (bytesRead > 0 && header[0] === 0x50) {
                                return readPnmSize(header.subarray(0, bytesRead));
                            }
                            if (
                                bytesRead >= 24 &&
                                header[0] === 0x89 &&
                                header[1] === 0x50 &&
                                header[2] === 0x4e &&
                                header[3] === 0x47 &&
                                header[4] === 0x0d &&
                                header[5] === 0x0a &&
                                header[6] === 0x1a &&
                                header[7] === 0x0a &&
                                header.toString('ascii', 12, 16) === 'IHDR'
                            ) {
                                const width = header.readUInt32BE(16);
                                const height = header.readUInt32BE(20);
                                if (width > 0 && height > 0) {
                                    return {width, height};
                                }
                            }
                        } finally {
                            await handle.close();
                        }
                        const decoded = decodePng(await readFile(path));
                        return {width: decoded.width, height: decoded.height};
                    }

                    async function readOcrRasterFile(path: string) {
                        const bytes = await readFile(path);
                        if (bytes[0] === 0x50) {
                            return {
                                ...readPnmSize(bytes),
                                image: new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength),
                            };
                        }
                        const png = decodePng(bytes);
                        if (png.depth !== 8 || (png.channels !== 1 && png.channels !== 3)) {
                            throw new Error(\`OCR raster is an unsupported \${png.depth}-bit, \${png.channels}-channel PNG\`);
                        }
                        return {
                            width: png.width,
                            height: png.height,
                            image: encodePnm(png.width, png.height, png.channels, png.data as Uint8Array),
                        };
                    }

                    async function runNativeComparisonCleanup(input: {
                        inputPath: string;
                        outputPath: string;
                        metadataPath: string;
                        dpi: number;
                        mode: TOcrScanCleanupMode;
                        log: TWorkerLog;
                        signal: AbortSignal;
                        onDiagnostic?: (diagnostic: IOcrDiagnostic) => void;
                    }) {
                        try {
                            await execFileAsync(
                                NATIVE_SCAN_CLEANUP_BINARY,
                                [
                                    '--input',
                                    input.inputPath,
                                    '--output',
                                    input.outputPath,
                                    '--metadata',
                                    input.metadataPath,
                                    '--ocr-mode',
                                    '--options',
                                    JSON.stringify(createOcrScanCleanupOptions(input.mode, input.dpi)),
                                ],
                                {
                                    timeout: OCR_PREPROCESS_TIMEOUT_MS,
                                    signal: input.signal,
                                },
                            );
                            const info = await stat(input.outputPath);
                            if (info.size > 0) {
                                const metadata = decodeNativeScanCleanupOutputMetadataJson(await readFile(input.metadataPath, 'utf8'));
                                return {
                                    path: input.outputPath,
                                    ...readOcrScanCleanupGeometry(metadata),
                                };
                            }
                        } catch (error) {
                            if (input.signal.aborted) {
                                throw error;
                            }
                            const message = error instanceof Error ? error.message : String(error);
                            input.log('warn', \`Native scan cleanup comparison failed; using raw page render: \${message}\`);
                        }
                        input.onDiagnostic?.({
                            code: 'OCR_PREPROCESSING_FAILED',
                            severity: 'warning',
                            message: 'OCR preprocessing failed; using raw page render',
                        });
                        return {path: input.inputPath};
                    }

                    export async function prepareOcrPageRaster(input: {
                        renderedPath: string;
                        pageNumber: number;
                        dpi: number;
                        cleanupMode: TOcrScanCleanupMode | undefined;
                        log: TWorkerLog;
                        signal: AbortSignal;
                    }): Promise<IOcrPageRaster<Uint8Array>> {
                        if (input.cleanupMode === undefined) {
                            return readOcrRasterFile(input.renderedPath);
                        }
                        const renderedSize = await readOcrRasterDimensions(input.renderedPath);
                        const cleanedPath = \`\${input.renderedPath}-clean.pnm\`;
                        const metadataPath = \`\${cleanedPath}.json\`;
                        const pageNumber = requirePageNumber(input.pageNumber);
                        let diagnostic: IOcrDiagnostic | undefined;
                        try {
                            const cleaned = await runNativeComparisonCleanup({
                                inputPath: input.renderedPath,
                                outputPath: cleanedPath,
                                metadataPath,
                                dpi: input.dpi,
                                mode: input.cleanupMode,
                                log: input.log,
                                signal: input.signal,
                                onDiagnostic: (reported) => {
                                    diagnostic = {...reported, pageNumber};
                                },
                            });
                            if (cleaned.path === input.renderedPath) {
                                const rendered = await readOcrRasterFile(input.renderedPath);
                                return {...rendered, ...(diagnostic ? {diagnostic} : {})};
                            }
                            const page = await readOcrRasterFile(cleaned.path);
                            if (page.width !== renderedSize.width || page.height !== renderedSize.height) {
                                const rendered = await readOcrRasterFile(input.renderedPath);
                                return {
                                    ...rendered,
                                    diagnostic: createOcrPreprocessingGeometryDiagnostic(pageNumber, renderedSize, page),
                                };
                            }
                            return {
                                width: renderedSize.width,
                                height: renderedSize.height,
                                image: page.image,
                                ...(cleaned.inverseTransform ? {preprocessInverse: ocrAffineFromMatrix(cleaned.inverseTransform.matrix)} : {}),
                            };
                        } finally {
                            await Promise.all([cleanedPath, metadataPath].map((path) => rm(path, {force: true}))).catch(() => undefined);
                        }
                    }

                    export async function prepareOcrPageRasterFile(input: {
                        renderedPath: string;
                        pageNumber: number;
                        dpi: number;
                        cleanupMode: TOcrScanCleanupMode | undefined;
                        log: TWorkerLog;
                        signal: AbortSignal;
                    }): Promise<IOcrPageRaster<IOcrEngineImageFile>> {
                        const renderedSize = await readOcrRasterDimensions(input.renderedPath);
                        if (input.cleanupMode === undefined) {
                            return {
                                ...renderedSize,
                                image: {kind: 'file', path: input.renderedPath, ...renderedSize},
                            };
                        }
                        const cleanedPath = \`\${input.renderedPath}-clean.pnm\`;
                        const metadataPath = \`\${cleanedPath}.json\`;
                        const pageNumber = requirePageNumber(input.pageNumber);
                        let diagnostic: IOcrDiagnostic | undefined;
                        let keepCleanedPath = false;
                        try {
                            const cleaned = await runNativeComparisonCleanup({
                                inputPath: input.renderedPath,
                                outputPath: cleanedPath,
                                metadataPath,
                                dpi: input.dpi,
                                mode: input.cleanupMode,
                                log: input.log,
                                signal: input.signal,
                                onDiagnostic: (reported) => {
                                    diagnostic = {...reported, pageNumber};
                                },
                            });
                            if (cleaned.path === input.renderedPath) {
                                return {
                                    ...renderedSize,
                                    image: {kind: 'file', path: input.renderedPath, ...renderedSize},
                                    ...(diagnostic ? {diagnostic} : {}),
                                };
                            }
                            const cleanedSize = await readOcrRasterDimensions(cleaned.path);
                            if (cleanedSize.width !== renderedSize.width || cleanedSize.height !== renderedSize.height) {
                                return {
                                    ...renderedSize,
                                    image: {kind: 'file', path: input.renderedPath, ...renderedSize},
                                    diagnostic: createOcrPreprocessingGeometryDiagnostic(pageNumber, renderedSize, cleanedSize),
                                };
                            }
                            keepCleanedPath = true;
                            await rm(input.renderedPath, {force: true}).catch(() => undefined);
                            return {
                                ...renderedSize,
                                image: {kind: 'file', path: cleaned.path, ...cleanedSize},
                                ...(cleaned.inverseTransform ? {preprocessInverse: ocrAffineFromMatrix(cleaned.inverseTransform.matrix)} : {}),
                            };
                        } finally {
                            const pathsToRemove = keepCleanedPath ? [metadataPath] : [cleanedPath, metadataPath];
                            await Promise.all(pathsToRemove.map((path) => rm(path, {force: true}))).catch(() => undefined);
                        }
                    }
                `,
            }));
        },
    };
}

async function loadProductionRunner(nativeComparisonBinary) {
    const bundlePath = join(
        workDirectory,
        nativeComparisonBinary ? 'ocr-quality-native-comparison-runner.mjs' : 'ocr-quality-production-runner.mjs',
    );
    await build({
        bundle: true,
        stdin: {
            contents: `
                export {runProductionOcrQualityCase} from './electron/features/ocr/pipeline/runProductionOcrQualityCase.ts';
                export {getScanCleanupEngineIdentity} from './electron/features/scan-cleanup/public/scanCleanupEngine.ts';
                export {createTesseractEngine} from './packages/ocr-core/tesseractEngine.ts';
                export {ocrPageLayerText} from './packages/ocr-core/ocrPageLayer.ts';
                export {DEFAULT_OCR_RECOGNITION_OPTIONS, POOR_SCAN_OCR_RECOGNITION_OPTIONS} from './packages/contracts/electronApiOcr.ts';
                export {readOcrEngineImage} from './electron/features/ocr/main/ocrEngineImage.ts';
            `,
            resolveDir: repositoryRoot,
            sourcefile: 'ocr-quality-production-runner.ts',
        },
        plugins: nativeComparisonBinary ? [createNativeScanCleanupComparisonPlugin(nativeComparisonBinary)] : [],
        format: 'esm',
        outfile: bundlePath,
        platform: 'node',
        target: 'node22',
        tsconfig: join(repositoryRoot, 'tsconfig.base.json'),
    });
    return import(`${pathToFileURL(bundlePath).href}?run=${Date.now()}`);
}

async function loadProductionPipeline(nativeComparisonBinary) {
    const bundlePath = join(
        workDirectory,
        nativeComparisonBinary ? 'ocr-quality-native-comparison-pipeline.mjs' : 'ocr-quality-production-pipeline.mjs',
    );
    await build({
        bundle: true,
        stdin: {
            contents: `
                export {runOcrJob} from './electron/features/ocr/pipeline/runOcrJob.ts';
                export {configureMainJobBroker} from './electron/resources/jobBroker.ts';
                export {initializeHostResourceProfile} from './electron/resources/hostResourceProfile.ts';
            `,
            resolveDir: repositoryRoot,
            sourcefile: 'ocr-quality-production-pipeline.ts',
        },
        // The engine pool imports Electron for its utility process; this run
        // injects its own engine, and Electron's CommonJS entry cannot be
        // bundled into ESM.
        external: ['electron'],
        plugins: nativeComparisonBinary ? [createNativeScanCleanupComparisonPlugin(nativeComparisonBinary)] : [],
        format: 'esm',
        outfile: bundlePath,
        platform: 'node',
        target: 'node22',
        tsconfig: join(repositoryRoot, 'tsconfig.base.json'),
    });
    const pipeline = await import(`${pathToFileURL(bundlePath).href}?run=${Date.now()}`);
    // The app configures these at startup; OCR page leases need them.
    pipeline.configureMainJobBroker(
        pipeline.initializeHostResourceProfile({
            app: {getGPUFeatureStatus: () => ({})},
            performanceMode: 'auto',
        }),
    );
    return pipeline;
}

/**
 * The production writer on a blank page the size of the recognized raster at
 * `dpi`: it writes the page's structured layer as the app writes it. A page
 * read without words has no layer, so, as in the app, the page stays as it
 * was and is measured for text that should not be there.
 */
async function writeSinglePageTextLayer(pdfPageOpsBinary, result, dpi, directory) {
    const inputPath = join(directory, 'page.pdf');
    const outputPath = join(directory, 'searchable.pdf');
    const instructionsPath = join(directory, 'text-layer.json');
    const page = await PDFDocument.create();
    page.addPage([(result.imageWidth * 72) / dpi, (result.imageHeight * 72) / dpi]);
    await writeFile(inputPath, await page.save());
    if (result.layerPath === null) {
        return inputPath;
    }
    await writeFile(instructionsPath, JSON.stringify({pages: [{pageNumber: 1, source: result.layerPath}]}));
    const pageOpsArgs = ['ocr-text-layer', '--input', inputPath, '--output', outputPath, '--instructions-file', instructionsPath];
    if (pdfPageOpsBinary.toLowerCase().endsWith('.wasm')) {
        await execFileAsync(
            process.execPath,
            ['--import', 'tsx', join(repositoryRoot, 'scripts', 'runPdfPageOpsWasmCli.ts'), ...pageOpsArgs],
            {
                env: {
                    ...process.env,
                    EVB_PDF_PAGE_OPS_PATH: pdfPageOpsBinary,
                },
                timeout: 30_000,
            },
        );
    } else {
        await execFileAsync(pdfPageOpsBinary, pageOpsArgs, {timeout: 30_000});
    }
    return outputPath;
}

async function loadPdfjsTextExtractor() {
    const bundlePath = join(workDirectory, 'ocr-quality-pdfjs-extractor.mjs');
    await build({
        bundle: true,
        entryPoints: [join(repositoryRoot, 'electron', 'features', 'search', 'pdfjsPageTexts.ts')],
        format: 'esm',
        outfile: bundlePath,
        platform: 'node',
        target: 'node22',
        tsconfig: join(repositoryRoot, 'tsconfig.base.json'),
    });
    return import(`${pathToFileURL(bundlePath).href}?run=${Date.now()}`);
}

let pdfjsTextExtractor;

async function runProductionOcrQualityDocument({pipeline, sourcePdfPath, pages, tempDirectory, scanCleanupBinary, pdfPageOpsBinary}) {
    await mkdir(tempDirectory, {recursive: true});
    return pipeline.runOcrJob({
        jobId: `ocr-quality-language-${Date.now()}`,
        sourcePdfPath,
        documentRevision: {
            version: 1,
            documentRef: sourcePdfPath,
            authority: 'electron-working-copy',
            token: 'ocr-quality-language-fixture-v1',
            contentRevision: 1,
            mintedAt: Date.UTC(2026, 8, 1),
        },
        pages: pages.map((page) => ({
            pageNumber: page.pageNumber,
            languages: [page.language],
        })),
        options: {
            renderDpi: PAGE_DPI,
            ...recognitionOptions,
            supersessionPolicy: 'replace-all',
            replaceAllAcknowledged: true,
        },
        runEngine,
        // The corpus starts only once every model it reads is in tessdataDirectory.
        prepareLanguageModels: async () => {},
        prepareEarlyPrintModels: async () => {},
        paths: {
            tessdataPath: tessdataDirectory,
            pdftoppmBinary: pdftoppm,
            pdftotextBinary: pdftotext,
            qpdfBinary: qpdf,
            tempDir: tempDirectory,
            ...(scanCleanupBinary ? {scanCleanupBinary} : {}),
            ...(pdfPageOpsBinary ? {pdfPageOpsBinary} : {}),
        },
        signal: new AbortController().signal,
        publish: () => undefined,
        log: () => undefined,
    });
}

/** Each checkpointed page's recognized text, from the layer files the writer reads. */
async function collectCheckpointPageText(tempDirectory, ocrPageLayerText) {
    const checkpointRoot = join(tempDirectory, 'ocr-checkpoints');
    const pageFiles = [];
    async function visit(directory) {
        for (const entry of await readdir(directory, {withFileTypes: true})) {
            const path = join(directory, entry.name);
            if (entry.isDirectory()) {
                await visit(path);
            } else if (/[/\\]page-\d+\.layer\.json$/u.test(path)) {
                pageFiles.push(path);
            }
        }
    }
    await visit(checkpointRoot);
    const pages = new Map();
    for (const pageFile of pageFiles) {
        const match = /^page-(\d+)\.layer\.json$/u.exec(basename(pageFile));
        if (!match) {
            continue;
        }
        pages.set(Number(match[1]), ocrPageLayerText(JSON.parse(await readFile(pageFile, 'utf8'))));
    }
    return pages;
}

async function extractPdfjsPageText(pdfPath) {
    pdfjsTextExtractor ??= await loadPdfjsTextExtractor();
    const pages = await pdfjsTextExtractor.extractTextWithPdfjs(pdfPath);
    return pages.map((page) => page.text);
}

async function extractPopplerPageText(pdfPath) {
    const {stdout} = await execFileAsync(pdftotext, [pdfPath, '-'], {
        maxBuffer: 128 * 1024 * 1024,
        timeout: 30_000,
    });
    const pages = stdout.split('\f');
    if (pages.at(-1) === '') {
        pages.pop();
    }
    return pages;
}

function aggregateQuality(samples) {
    const result = {
        sampleCount: samples.length,
        faithful: {
            cerNumerator: 0,
            cerDenominator: 0,
            werNumerator: 0,
            werDenominator: 0,
        },
        compatibility: {
            cerNumerator: 0,
            cerDenominator: 0,
            werNumerator: 0,
            werDenominator: 0,
        },
        marks: {
            expected: 0,
            actual: 0,
            missing: 0,
            extra: 0,
        },
    };
    for (const sample of samples) {
        const metrics = measureOcrQuality(sample.expected, sample.actual);
        for (const key of ['faithful', 'compatibility']) {
            result[key].cerNumerator += metrics[key].cer * metrics[key].denominator.cer;
            result[key].cerDenominator += metrics[key].denominator.cer;
            result[key].werNumerator += metrics[key].wer * metrics[key].denominator.wer;
            result[key].werDenominator += metrics[key].denominator.wer;
        }
        const marks = measureUnicodeMarks(sample.expected, sample.actual);
        result.marks.expected += marks.expected;
        result.marks.actual += marks.actual;
        result.marks.missing += marks.missing;
        result.marks.extra += marks.extra;
    }
    return Object.fromEntries(
        ['faithful', 'compatibility']
            .map((key) => [
                key,
                {
                    cer: result[key].cerDenominator === 0 ? 0 : result[key].cerNumerator / result[key].cerDenominator,
                    wer: result[key].werDenominator === 0 ? 0 : result[key].werNumerator / result[key].werDenominator,
                    denominator: {
                        cer: result[key].cerDenominator,
                        wer: result[key].werDenominator,
                    },
                },
            ])
            .concat([
                [
                    'marks',
                    {
                        ...result.marks,
                        retainedRatio:
                            result.marks.expected === 0
                                ? result.marks.actual === 0
                                    ? 1
                                    : 0
                                : Math.min(result.marks.expected, result.marks.actual) / result.marks.expected,
                    },
                ],
            ]),
    );
}

function scoreCleanLanguageSamples(manifest, rawPages, pdfjsPages, popplerPages) {
    const byLanguage = new Map(
        LANGUAGE_CODES.map((code) => [
            code,
            {
                language: code,
                sampleCount: 0,
                invalidFixtureCount: 0,
                coverageGaps: [],
                rawOcr: [],
                pdfjsText: [],
                popplerText: [],
            },
        ]),
    );
    for (const page of manifest.pages) {
        if (page.kind !== 'language') {
            continue;
        }
        const language = byLanguage.get(page.language);
        if (!page.coverage.valid) {
            language.invalidFixtureCount += 1;
            language.coverageGaps.push({
                pageId: page.id,
                missingGlyphs: page.coverage.missingGlyphs,
            });
            continue;
        }
        language.sampleCount += 1;
        language.rawOcr.push({
            expected: page.text,
            actual: rawPages.get(page.pageNumber) ?? '',
        });
        language.pdfjsText.push({
            expected: page.text,
            actual: pdfjsPages[page.pageNumber - 1] ?? '',
        });
        language.popplerText.push({
            expected: page.text,
            actual: popplerPages[page.pageNumber - 1] ?? '',
        });
    }
    return [...byLanguage.values()].map((language) => {
        const scores = {
            rawOcr: aggregateQuality(language.rawOcr),
            pdfjsText: aggregateQuality(language.pdfjsText),
            popplerText: aggregateQuality(language.popplerText),
        };
        const recognitionDefects = ['rawOcr', 'pdfjsText', 'popplerText'].filter(
            (extractor) => language[extractor].length > 0 && (scores[extractor].faithful.cer > 0 || scores[extractor].faithful.wer > 0),
        );
        return {
            language: language.language,
            sampleCount: language.sampleCount,
            invalidFixtureCount: language.invalidFixtureCount,
            coverageGaps: language.coverageGaps,
            scores,
            recognitionDefects,
            failures: recognitionDefects.map((extractor) => `${extractor} faithful score is non-zero`),
        };
    });
}

async function directoryBytes(directory) {
    let total = 0;
    for (const entry of await readdir(directory, {withFileTypes: true})) {
        const path = join(directory, entry.name);
        if (entry.isDirectory()) {
            total += await directoryBytes(path);
        } else {
            total += (await stat(path)).size;
        }
    }
    return total;
}

function polygonIntersectionOverUnion(first, second) {
    const left = Math.max(first.x, second.x);
    const top = Math.max(first.y, second.y);
    const right = Math.min(first.x + first.width, second.x + second.width);
    const bottom = Math.min(first.y + first.height, second.y + second.height);
    const intersection = Math.max(0, right - left) * Math.max(0, bottom - top);
    const firstArea = first.width * first.height;
    const secondArea = second.width * second.height;
    return intersection / Math.max(1, firstArea + secondArea - intersection);
}

function tokenOverlap(first, second) {
    const firstTokens = new Set(first.toLocaleLowerCase('und').match(/[\p{L}\p{M}\p{N}]+/gu) ?? []);
    const secondTokens = new Set(second.toLocaleLowerCase('und').match(/[\p{L}\p{M}\p{N}]+/gu) ?? []);
    if (firstTokens.size === 0 || secondTokens.size === 0) {
        return 0;
    }
    let intersection = 0;
    for (const token of firstTokens) {
        if (secondTokens.has(token)) {
            intersection += 1;
        }
    }
    return intersection / Math.max(firstTokens.size, secondTokens.size);
}

function referenceLines(page) {
    return page.blocks.flatMap((block) =>
        block.lines.map((line) => ({
            ...line,
            blockId: block.id,
            language: block.language,
            role: block.role,
        })),
    );
}

function emittedRegions(words) {
    const regions = [];
    for (const word of words) {
        const polygon = {
            x: word.x,
            y: word.y,
            width: word.width,
            height: word.height,
        };
        const centerY = polygon.y + polygon.height / 2;
        const previous = regions.at(-1);
        if (!previous || Math.abs(centerY - previous.centerY) > Math.max(polygon.height, previous.polygon.height) * 0.75) {
            regions.push({
                text: word.text,
                polygon,
                centerY,
                words: [word],
            });
            continue;
        }
        previous.text = `${previous.text} ${word.text}`;
        previous.words.push(word);
        const right = Math.max(previous.polygon.x + previous.polygon.width, polygon.x + polygon.width);
        const bottom = Math.max(previous.polygon.y + previous.polygon.height, polygon.y + polygon.height);
        previous.polygon = {
            x: Math.min(previous.polygon.x, polygon.x),
            y: Math.min(previous.polygon.y, polygon.y),
            width: right - Math.min(previous.polygon.x, polygon.x),
            height: bottom - Math.min(previous.polygon.y, polygon.y),
        };
        previous.centerY = previous.polygon.y + previous.polygon.height / 2;
    }
    return regions;
}

function evaluatePageOutput(page, result, pdfjsText, searchablePdfText, transformedPage) {
    const expected = page.text ?? '';
    const raw = measureOcrQuality(expected, result.text);
    const pdfjs = measureOcrQuality(expected, pdfjsText);
    const searchablePdf = measureOcrQuality(expected, searchablePdfText);
    const marks = measureUnicodeMarks(expected, result.text);
    const expectedLines = referenceLines(transformedPage);
    const predictedRegions = emittedRegions(result.words ?? []);
    const usedReferences = new Set();
    const matches = [];
    for (const predicted of predictedRegions) {
        let best = null;
        expectedLines.forEach((reference, index) => {
            if (usedReferences.has(index)) {
                return;
            }
            const geometry = polygonIntersectionOverUnion(predicted.polygon, reference.polygon);
            const text = tokenOverlap(predicted.text, reference.text);
            const score = geometry * 0.65 + text * 0.35;
            if (!best || score > best.score) {
                best = {
                    index,
                    geometry,
                    text,
                    score,
                };
            }
        });
        if (best && (best.geometry >= 0.05 || best.text >= 0.25)) {
            usedReferences.add(best.index);
            matches.push({
                predicted,
                referenceIndex: best.index,
                geometry: best.geometry,
            });
        }
    }
    const unmatchedReferenceRegions = expectedLines.length - matches.length;
    const extraPredictedRegions = predictedRegions.length - matches.length;
    const orderIndexes = matches.map((match) => match.referenceIndex);
    let orderFailureCount = 0;
    if (!page.readingOrderAmbiguous) {
        for (let left = 0; left < orderIndexes.length; left += 1) {
            for (let right = left + 1; right < orderIndexes.length; right += 1) {
                if (orderIndexes[left] > orderIndexes[right]) {
                    orderFailureCount += 1;
                }
            }
        }
    }
    const actualLines = result.text
        .split(/\r?\n/gu)
        .map((line) => line.trim())
        .filter(Boolean);
    const availableExpectedLines = expectedLines.map((line) => line.text);
    const usedActualLines = new Set();
    let missingLineCount = 0;
    for (const expectedLine of availableExpectedLines) {
        let bestIndex = -1;
        let bestScore = 0;
        actualLines.forEach((actualLine, index) => {
            if (usedActualLines.has(index)) {
                return;
            }
            const score = tokenOverlap(expectedLine, actualLine);
            if (score > bestScore) {
                bestScore = score;
                bestIndex = index;
            }
        });
        if (bestIndex >= 0 && bestScore >= 0.25) {
            usedActualLines.add(bestIndex);
        } else {
            missingLineCount += 1;
        }
    }
    let duplicateLineCount = 0;
    for (const [index, actualLine] of actualLines.entries()) {
        if (usedActualLines.has(index)) {
            continue;
        }
        if (availableExpectedLines.some((expectedLine) => tokenOverlap(expectedLine, actualLine) >= 0.25)) {
            duplicateLineCount += 1;
        }
    }
    const criticalTokens = page.criticalTokens ?? [];
    const missingCriticalTokens = criticalTokens.filter(
        (token) =>
            !retainsFaithfulCriticalToken(result.text, token) ||
            !retainsFaithfulCriticalToken(pdfjsText, token) ||
            !retainsFaithfulCriticalToken(searchablePdfText, token),
    );
    return {
        rawOcr: raw,
        pdfjsText: pdfjs,
        searchablePdf,
        marks,
        criticalTokenCount: criticalTokens.length,
        missingCriticalTokens,
        missingLineCount,
        duplicateLineCount,
        geometry: {
            referenceRegionCount: expectedLines.length,
            predictedRegionCount: predictedRegions.length,
            matchedRegionCount: matches.length,
            unmatchedReferenceRegions,
            extraPredictedRegions,
            meanIntersectionOverUnion:
                matches.length === 0
                    ? expectedLines.length === 0
                        ? 1
                        : 0
                    : matches.reduce((sum, match) => sum + match.geometry, 0) / matches.length,
        },
        order: {
            ambiguous: page.readingOrderAmbiguous,
            excludedFromAcceptance: page.readingOrderAmbiguous,
            failureCount: orderFailureCount,
            emittedRegionOrder: orderIndexes,
        },
    };
}

function summarizeDegradedEntries(entries) {
    const groups = new Map();
    for (const entry of entries) {
        const key = `${entry.profileId}|${entry.severity}|${entry.language}`;
        const group = groups.get(key) ?? {
            profileId: entry.profileId,
            severity: entry.severity,
            language: entry.language,
            entries: [],
        };
        group.entries.push(entry);
        groups.set(key, group);
    }
    return [...groups.values()].map((group) => {
        const rawEntries = group.entries.map((entry) => ({
            expected: entry.expected,
            actual: entry.rawActual,
        }));
        const pdfEntries = group.entries.map((entry) => ({
            expected: entry.expected,
            actual: entry.pdfActual,
        }));
        const pdfjsEntries = group.entries.map((entry) => ({
            expected: entry.expected,
            actual: entry.pdfjsActual,
        }));
        const rawCharacterWeighted = aggregateQuality(rawEntries);
        const pdfjsCharacterWeighted = aggregateQuality(pdfjsEntries);
        const pdfCharacterWeighted = aggregateQuality(pdfEntries);
        const rawMacro = {
            cer: group.entries.reduce((sum, entry) => sum + entry.evaluation.rawOcr.faithful.cer, 0) / group.entries.length,
            wer: group.entries.reduce((sum, entry) => sum + entry.evaluation.rawOcr.faithful.wer, 0) / group.entries.length,
        };
        const pdfMacro = {
            cer: group.entries.reduce((sum, entry) => sum + entry.evaluation.searchablePdf.faithful.cer, 0) / group.entries.length,
            wer: group.entries.reduce((sum, entry) => sum + entry.evaluation.searchablePdf.faithful.wer, 0) / group.entries.length,
        };
        const pdfjsMacro = {
            cer: group.entries.reduce((sum, entry) => sum + entry.evaluation.pdfjsText.faithful.cer, 0) / group.entries.length,
            wer: group.entries.reduce((sum, entry) => sum + entry.evaluation.pdfjsText.faithful.wer, 0) / group.entries.length,
        };
        return {
            profileId: group.profileId,
            severity: group.severity,
            language: group.language,
            sampleCount: group.entries.length,
            acceptanceEligible: group.entries.every((entry) => entry.acceptanceEligible),
            purpose: group.entries[0].purpose,
            rawOcr: {
                macro: rawMacro,
                characterWeighted: rawCharacterWeighted,
            },
            pdfjsText: {
                macro: pdfjsMacro,
                characterWeighted: pdfjsCharacterWeighted,
            },
            searchablePdf: {
                macro: pdfMacro,
                characterWeighted: pdfCharacterWeighted,
            },
            marks: group.entries.reduce(
                (summary, entry) => {
                    summary.expected += entry.evaluation.marks.expected;
                    summary.actual += entry.evaluation.marks.actual;
                    summary.missing += entry.evaluation.marks.missing;
                    summary.extra += entry.evaluation.marks.extra;
                    return summary;
                },
                {
                    expected: 0,
                    actual: 0,
                    missing: 0,
                    extra: 0,
                },
            ),
            criticalTokens: {
                expected: group.entries.reduce((sum, entry) => sum + entry.evaluation.criticalTokenCount, 0),
                missing: group.entries.reduce((sum, entry) => sum + entry.evaluation.missingCriticalTokens.length, 0),
            },
            criticalNumbers: {
                expected: group.entries.reduce((sum, entry) => sum + entry.evaluation.criticalTokenCount, 0),
                missing: group.entries.reduce((sum, entry) => sum + entry.evaluation.missingCriticalTokens.length, 0),
            },
            completeness: {
                missingLines: group.entries.reduce((sum, entry) => sum + entry.evaluation.missingLineCount, 0),
                duplicateLines: group.entries.reduce((sum, entry) => sum + entry.evaluation.duplicateLineCount, 0),
                unmatchedReferenceRegions: group.entries.reduce(
                    (sum, entry) => sum + entry.evaluation.geometry.unmatchedReferenceRegions,
                    0,
                ),
                extraPredictedRegions: group.entries.reduce((sum, entry) => sum + entry.evaluation.geometry.extraPredictedRegions, 0),
            },
            geometry: {
                meanIntersectionOverUnion:
                    group.entries.reduce((sum, entry) => sum + entry.evaluation.geometry.meanIntersectionOverUnion, 0) /
                    group.entries.length,
            },
            order: {
                ambiguousPages: group.entries.filter((entry) => entry.evaluation.order.ambiguous).length,
                failures: group.entries.reduce((sum, entry) => sum + entry.evaluation.order.failureCount, 0),
            },
            resources: {
                runtimeMs: {
                    mean: group.entries.reduce((sum, entry) => sum + entry.runtimeMs, 0) / group.entries.length,
                    max: Math.max(...group.entries.map((entry) => entry.runtimeMs)),
                },
                peakRssBytes: Math.max(...group.entries.map((entry) => entry.peakRssBytes)),
                scratchBytes: Math.max(...group.entries.map((entry) => entry.scratchBytes)),
            },
        };
    });
}

async function runMeasuredDegradedCase({
    page,
    profile,
    cleanRaster,
    cleanImageSha256,
    transformedPage,
    outputDirectory,
    selectedLanguage,
    productionRunner,
    pdfPageOpsBinary,
}) {
    const {raster, realized} = await realizeOcrQualityProfile({
        cleanRaster,
        profile,
    });
    const caseDirectory = join(outputDirectory, `${page.id}__${profile.id}`);
    await mkdir(caseDirectory, {recursive: true});
    const imagePath = join(caseDirectory, 'degraded-input.png');
    await writeFile(imagePath, raster);
    const memorySamples = [process.memoryUsage().rss];
    const memoryMonitor = setInterval(() => {
        memorySamples.push(process.memoryUsage().rss);
    }, 25);
    const startedAt = process.hrtime.bigint();
    let result;
    try {
        result = await productionRunner.runProductionOcrQualityCase({
            dpi: realized.dpi,
            recognitionOptions,
            inputPath: imagePath,
            language: selectedLanguage,
            outputDirectory: caseDirectory,
            tessdataDirectory,
            runEngine,
        });
    } finally {
        clearInterval(memoryMonitor);
        memorySamples.push(process.memoryUsage().rss);
    }
    const runtimeMs = Number(process.hrtime.bigint() - startedAt) / 1_000_000;
    const textLayerStartedAt = process.hrtime.bigint();
    const repairedPdfPath = await writeSinglePageTextLayer(pdfPageOpsBinary, result, realized.dpi, caseDirectory);
    const textLayerRuntimeMs = Number(process.hrtime.bigint() - textLayerStartedAt) / 1_000_000;
    const searchablePdfText = (
        await execFileAsync(pdftotext, [repairedPdfPath, '-'], {
            maxBuffer: 16 * 1024 * 1024,
            timeout: 30_000,
        })
    ).stdout;
    const pdfjsText = (await extractPdfjsPageText(repairedPdfPath))[0] ?? '';
    const transformed = transformPageGeometry(page, realized.affine);
    const evaluation = evaluatePageOutput(page, result, pdfjsText, searchablePdfText, transformedPage ?? transformed);
    const scratchBytes = await directoryBytes(caseDirectory);
    const resourceUsage = process.resourceUsage();
    const peakRssBytes = Math.max(...memorySamples, resourceUsage.maxRSS * 1024);
    return {
        pageId: page.id,
        sourceDocumentId: page.sourceDocumentId,
        cohortId: page.cohortId,
        split: page.split,
        profileId: profile.id,
        severity: profile.severity,
        purpose: profile.purpose,
        acceptanceEligible: profile.acceptanceEligible,
        language: page.language,
        selectedLanguages: page.selectedLanguages ?? [page.language],
        productionLanguage: selectedLanguage,
        expected: page.text,
        rawActual: result.text,
        pdfjsActual: pdfjsText,
        pdfActual: searchablePdfText,
        cleanImageSha256,
        realized,
        imageSha256: realized.imageSha256,
        evaluation,
        runtimeMs,
        textLayerRuntimeMs,
        peakRssBytes,
        scratchBytes,
        preprocessing: result.preprocessing,
        wordCount: result.wordCount,
    };
}

function selectDegradedPages(manifest) {
    return manifest.pages.filter(
        (page) =>
            (page.kind === 'language' && page.evaluationEligible && page.coverage.valid) ||
            (page.kind === 'mixed' && page.evaluationEligible && page.coverage.valid) ||
            page.control === 'blank' ||
            page.control === 'image-only',
    );
}

async function runDegradedLanguageBenchmark({fixture, productionRunner, pdfPageOpsBinary}) {
    const profileById = new Map(DEGRADATION_PROFILES.map((profile) => [profile.id, profile]));
    const cleanProfile = profileById.get('clean-300dpi');
    if (!cleanProfile) {
        throw new Error('MLOCR-03 clean control profile is missing');
    }
    const pageImages = new Map(fixture.pageImages.map((entry) => [entry.page.id, entry.raster]));
    const pages = selectDegradedPages(fixture.manifest);
    const outputDirectory = join(workDirectory, 'ocr-language-quality-degraded');
    const cleanImageHashes = new Map();
    const entries = [];
    const profiles = DEGRADATION_PROFILES;
    const selectedLanguagesByPage = new Map();
    for (const page of pages) {
        const cleanRaster = pageImages.get(page.id);
        if (!cleanRaster) {
            throw new Error(`Missing clean counterpart for ${page.id}`);
        }
        const clean = await realizeOcrQualityProfile({
            cleanRaster,
            profile: cleanProfile,
        });
        cleanImageHashes.set(page.id, clean.realized.imageSha256);
    }
    for (const profile of profiles) {
        for (const page of pages) {
            const cleanRaster = pageImages.get(page.id);
            if (!cleanRaster || !page.coverage.valid) {
                continue;
            }
            const selectedLanguage = page.control
                ? 'eng'
                : (page.selectedLanguages?.length > 0 ? page.selectedLanguages : [page.language]).join('+');
            const priorLanguages = selectedLanguagesByPage.get(page.id);
            if (priorLanguages !== undefined && priorLanguages !== selectedLanguage) {
                throw new Error(`Selected languages changed across profiles for ${page.id}`);
            }
            selectedLanguagesByPage.set(page.id, selectedLanguage);
            const entry = await runMeasuredDegradedCase({
                page,
                profile,
                cleanRaster,
                cleanImageSha256: cleanImageHashes.get(page.id),
                outputDirectory,
                selectedLanguage,
                productionRunner,
                pdfPageOpsBinary,
            });
            entries.push(entry);
            process.stdout.write(
                `MLOCR-03 ${profile.id} ${page.id}: raw CER=${entry.evaluation.rawOcr.faithful.cer.toFixed(4)}, WER=${entry.evaluation.rawOcr.faithful.wer.toFixed(4)}, missingLines=${entry.evaluation.missingLineCount}, duplicateLines=${entry.evaluation.duplicateLineCount}, unmatchedRegions=${entry.evaluation.geometry.unmatchedReferenceRegions}, extraRegions=${entry.evaluation.geometry.extraPredictedRegions}, orderFailures=${entry.evaluation.order.failureCount}, runtimeMs=${entry.runtimeMs.toFixed(1)}\n`,
            );
        }
    }
    return {
        status: 'complete',
        benchmark: 'MLOCR-03',
        pdfStage: 'native-ocr-text-layer',
        pdfWriter: {
            binary: pdfPageOpsBinary,
            sha256: createHash('sha256')
                .update(await readFile(pdfPageOpsBinary))
                .digest('hex'),
        },
        runtimeStage: 'recognition-and-preprocessing',
        recognitionOptions,
        frozenPolicy: fixture.manifest.policy,
        frozenDefinition: fixture.manifest.frozen,
        split: fixture.manifest.corpusSplit,
        pageCount: pages.length,
        profileCount: profiles.length,
        cleanCounterparts: Object.fromEntries(cleanImageHashes),
        imageHashes: entries.map((entry) => ({
            pageId: entry.pageId,
            profileId: entry.profileId,
            cleanImageSha256: entry.cleanImageSha256,
            degradedImageSha256: entry.imageSha256,
            realized: entry.realized,
        })),
        pages: entries.map((entry) => ({
            pageId: entry.pageId,
            sourceDocumentId: entry.sourceDocumentId,
            cohortId: entry.cohortId,
            split: entry.split,
            profileId: entry.profileId,
            severity: entry.severity,
            purpose: entry.purpose,
            acceptanceEligible: entry.acceptanceEligible,
            language: entry.language,
            selectedLanguages: entry.selectedLanguages,
            evaluation: entry.evaluation,
            runtimeMs: entry.runtimeMs,
            textLayerRuntimeMs: entry.textLayerRuntimeMs,
            peakRssBytes: entry.peakRssBytes,
            scratchBytes: entry.scratchBytes,
            preprocessing: entry.preprocessing,
            wordCount: entry.wordCount,
        })),
        summaries: summarizeDegradedEntries(entries),
    };
}

async function runCleanLanguageBenchmark({productionRunner, scanCleanupBinary, pdfPageOpsBinary}) {
    const fixtureDirectory = join(workDirectory, 'ocr-language-quality');
    const fixture = await generateOcrLanguageQualityFixture({
        repositoryRoot,
        outputDirectory: fixtureDirectory,
    });
    const workerTempDirectory = join(fixtureDirectory, 'worker-tmp');
    await mkdir(workerTempDirectory, {recursive: true});
    const sourcePdfPath = join(workerTempDirectory, 'source.pdf');
    await copyFile(fixture.pdfPath, sourcePdfPath);
    const sourceText = await execFileAsync(pdftotext, [sourcePdfPath, '-'], {timeout: 30_000});
    if (sourceText.stdout.replace(/\f/gu, '').trim() !== '') {
        throw new Error('MLOCR-02 source PDF contains extractable text');
    }
    const pipeline = await loadProductionPipeline(scanCleanupBinary);
    const cleanPages = fixture.manifest.pages.filter((page) => page.kind === 'language');
    // Keep every page on the frozen fixture. Reusing each result as the next
    // input makes later language jobs render an accumulating PDF.
    const workerResult = await runProductionOcrQualityDocument({
        pipeline,
        sourcePdfPath,
        pages: cleanPages,
        tempDirectory: workerTempDirectory,
        scanCleanupBinary,
        pdfPageOpsBinary,
    });
    if (!workerResult.success) {
        throw new Error(`MLOCR-02 production PDF OCR failed: ${workerResult.errors.join('; ')}`);
    }
    const rawPages = await collectCheckpointPageText(workerTempDirectory, productionRunner.ocrPageLayerText);
    const pdfjsPages = await extractPdfjsPageText(workerResult.pdfPath);
    const popplerPages = await extractPopplerPageText(workerResult.pdfPath);
    const languages = scoreCleanLanguageSamples(fixture.manifest, rawPages, pdfjsPages, popplerPages);
    const report = {
        status: 'complete',
        pdfStage: 'production-pipeline-native-ocr-text-layer',
        pdfWriter: {
            binary: pdfPageOpsBinary,
            sha256: createHash('sha256')
                .update(await readFile(pdfPageOpsBinary))
                .digest('hex'),
        },
        recognitionOptions,
        fixture: {
            languageCount: languages.length,
            pageCount: cleanPages.length,
            pdfSha256: fixture.manifest.artifact.pdfSha256,
            outputPdfSha256: workerResult.resultSha256,
            sourceTextEmpty: true,
            physicalPage: fixture.manifest.physicalPage,
            pageOrder: cleanPages.map((page) => page.id),
            rasterSha256ByPage: Object.fromEntries(cleanPages.map((page) => [page.id, page.imageSha256])),
            fontSha256ById: Object.fromEntries(Object.entries(fixture.manifest.fonts).map(([id, font]) => [id, font.sha256])),
            extractorPageCounts: {
                rawOcr: rawPages.size,
                pdfjsText: pdfjsPages.length,
                popplerText: popplerPages.length,
            },
        },
        languages,
    };
    process.stdout.write(`MLOCR-02 clean raster report: ${JSON.stringify(report)}\n`);
    return report;
}

// Faithful [CER, WER] ceilings per language and extractor on the MLOCR-02
// clean pages, from the tessdata-v4 run (fixture PDF 0b63c789…, 144 pages).
// Each ceiling is the measured rate rounded up to four decimals; every
// denominator is below 10,000 characters, so no ceiling admits one more error
// than was measured. Lower a ceiling when recognition improves, and raise one
// only with a measured reason in the same change.
const MLOCR_02_BASELINE_MAX_ERRORS = {
    eng: {rawOcr: [0.0002, 0], pdfjsText: [0.0002, 0], popplerText: [0.0002, 0]},
    fra: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    spa: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0.0002, 0.0026]},
    por: {rawOcr: [0.0006, 0.0038], pdfjsText: [0.0006, 0.0038], popplerText: [0.0006, 0.0038]},
    ita: {rawOcr: [0.0062, 0], pdfjsText: [0.0062, 0], popplerText: [0.0062, 0]},
    nld: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    deu: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    pol: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0.0019, 0.0119]},
    ces: {rawOcr: [0.0014, 0], pdfjsText: [0.0014, 0], popplerText: [0.0014, 0]},
    slk: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    hun: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    ron: {rawOcr: [0.0004, 0.0029], pdfjsText: [0.0004, 0.0029], popplerText: [0.0004, 0.0029]},
    swe: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    dan: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    nor: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    fin: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0.0422, 0.0505]},
    hrv: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0.0391, 0.0342]},
    ind: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    vie: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    lat: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    tur: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    ell: {rawOcr: [0.0013, 0.0085], pdfjsText: [0.0013, 0.0085], popplerText: [0.0013, 0.0085]},
    grc: {rawOcr: [0.0012, 0.006], pdfjsText: [0.0012, 0.006], popplerText: [0.0024, 0.0084]},
    kmr: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0.0043, 0.0183]},
    lit: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    lav: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    isl: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    sqi: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0.0009, 0.0026]},
    rus: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0.0328, 0.0289]},
    ukr: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    bul: {rawOcr: [0.0003, 0.0015], pdfjsText: [0.0003, 0.0015], popplerText: [0.0003, 0.0015]},
    srp: {rawOcr: [0, 0], pdfjsText: [0, 0], popplerText: [0, 0]},
    kat: {rawOcr: [0.001, 0.0149], pdfjsText: [0.001, 0.0149], popplerText: [0.001, 0.0149]},
    ara: {rawOcr: [0.0295, 0.0431], pdfjsText: [0.0295, 0.0431], popplerText: [0.1082, 0.0728]},
    heb: {rawOcr: [0.0043, 0.0245], pdfjsText: [0.0043, 0.0245], popplerText: [0.0439, 0.0367]},
    syr: {rawOcr: [0.0124, 0.0583], pdfjsText: [0.0124, 0.0583], popplerText: [0.0821, 0.0583]},
};

// The report keeps every non-zero score in `failures`; the run fails only when
// a page goes unscored, the PDF.js text layer reads worse than recognition, or
// any score rises above its baseline ceiling.
function assertCleanLanguageReport(report) {
    const pagesPerLanguage = report.fixture.pageCount / LANGUAGE_CODES.length;
    const reportedLanguages = report.languages.map((language) => language.language);
    const failures = [
        ...Object.entries(report.fixture.extractorPageCounts)
            .filter(([, count]) => count !== report.fixture.pageCount)
            .map(([extractor, count]) => `${extractor} read ${count} of ${report.fixture.pageCount} pages`),
        ...reportedLanguages.filter((code) => !Object.hasOwn(MLOCR_02_BASELINE_MAX_ERRORS, code)).map((code) => `${code}: no baseline`),
        ...Object.keys(MLOCR_02_BASELINE_MAX_ERRORS)
            .filter((code) => !reportedLanguages.includes(code))
            .map((code) => `${code}: baseline language was not measured`),
        ...report.languages.flatMap((language) => {
            const {rawOcr, pdfjsText} = language.scores;
            const ceilings = MLOCR_02_BASELINE_MAX_ERRORS[language.language] ?? {};
            return [
                ...(language.sampleCount === pagesPerLanguage && language.invalidFixtureCount === 0 && language.coverageGaps.length === 0
                    ? []
                    : [
                          `${language.language}: ${language.sampleCount} of ${pagesPerLanguage} pages scored, ${language.coverageGaps.length} with missing glyphs`,
                      ]),
                ...['cer', 'wer']
                    .filter((metric) => pdfjsText.faithful[metric] > rawOcr.faithful[metric])
                    .map(
                        (metric) =>
                            `${language.language}: pdfjsText ${metric} ${pdfjsText.faithful[metric]} exceeds rawOcr ${rawOcr.faithful[metric]}`,
                    ),
                ...Object.entries(ceilings).flatMap(([extractor, [maxCer, maxWer]]) =>
                    Object.entries({cer: maxCer, wer: maxWer})
                        .filter(([metric, ceiling]) => !(language.scores[extractor].faithful[metric] <= ceiling))
                        .map(
                            ([metric, ceiling]) =>
                                `${language.language}: ${extractor} ${metric} ${language.scores[extractor].faithful[metric]} exceeds baseline ${ceiling}`,
                        ),
                ),
            ];
        }),
    ];
    if (failures.length > 0) {
        throw new Error(`MLOCR-02 clean raster regression:\n${failures.join('\n')}`);
    }
    process.stdout.write(`MLOCR-02 clean raster passed: ${report.languages.length} languages within baseline\n`);
}

async function resolveOptionalNativeScanCleanupComparison() {
    const candidate = process.env.EVB_SCAN_CLEANUP_PATH;
    if (!candidate) {
        return {binary: undefined, error: undefined};
    }
    try {
        await access(candidate, fsConstants.X_OK);
        return {binary: candidate, error: undefined};
    } catch (error) {
        return {
            binary: undefined,
            error: `EVB_SCAN_CLEANUP_PATH is not executable (${candidate}): ${describeProbeError(error)}`,
        };
    }
}

function probeWasmScanCleanupArtifacts(scanCleanupEngineIdentity) {
    const missing = [];
    if (!existsSync(scanCleanupWasmPath) || !scanCleanupEngineIdentity) {
        missing.push(
            `required scan-cleanup Wasm module is missing or unreadable: ${scanCleanupWasmPath} (run "node scripts/ensure-wasm-artifacts.mjs")`,
        );
    }
    if (!existsSync(scanCleanupWorkerPath)) {
        missing.push(`required scan-cleanup engine worker bundle is missing: ${scanCleanupWorkerPath} (run "pnpm run build:electron")`);
    }
    return missing;
}

async function resolveOptionalPdfPageOps() {
    try {
        await access(pdfPageOps, pdfPageOps.toLowerCase().endsWith('.wasm') ? fsConstants.R_OK : fsConstants.X_OK);
        return pdfPageOps;
    } catch {
        return undefined;
    }
}

function describeProbeError(error) {
    if (error instanceof Error) {
        return error.message;
    }
    return String(error);
}

async function probeNativeOcrExecutables() {
    const probes = [['pdftotext', pdftotext, ['-v']]];
    const missing = [];
    for (const [name, binary, args] of probes) {
        try {
            const result = await execFileAsync(binary, args, {timeout: 10_000});
            process.stdout.write(
                `OCR executable identity: ${JSON.stringify({
                    name,
                    binary,
                    version: `${result.stdout}\n${result.stderr}`.trim(),
                    ...(existsSync(binary)
                        ? {
                              sha256: createHash('sha256')
                                  .update(await readFile(binary))
                                  .digest('hex'),
                          }
                        : {}),
                })}\n`,
            );
        } catch (error) {
            missing.push(`${name} (${binary}): ${describeProbeError(error)}`);
        }
    }
    return missing;
}

async function probeOcrEngineAndModels() {
    const requested = [...new Set([...LANGUAGE_CODES, ...corpus.flatMap((testCase) => testCase.language.split('+'))])];
    return [
        ...['evb-tesseract.mjs', 'evb-tesseract.wasm']
            .filter((name) => !existsSync(join(engineDirectory, name)))
            .map((name) => `OCR engine file ${name} is not available in ${engineDirectory}`),
        ...requested
            .filter((language) => !existsSync(join(tessdataDirectory, `${language}.traineddata`)))
            .map((language) => `model ${language} is not available in ${tessdataDirectory}`),
    ];
}

function reportIncomplete(reasons) {
    process.stdout.write(
        `OCR quality corpus incomplete: ${JSON.stringify({
            status: 'incomplete',
            reasons,
        })}\n`,
    );
    process.exitCode = 2;
}

try {
    const missingTools = await probeNativeOcrExecutables();
    if (missingTools.length > 0) {
        reportIncomplete(missingTools);
    } else {
        const missingModels = await probeOcrEngineAndModels();
        if (missingModels.length > 0) {
            reportIncomplete(missingModels);
        } else if (!GlobalFonts.registerFromPath(fontPath, 'EvbOcrCorpus')) {
            reportIncomplete([`OCR corpus font could not be registered: ${fontPath}`]);
        } else {
            const {binary: scanCleanupBinary, error: scanCleanupBinaryError} = await resolveOptionalNativeScanCleanupComparison();
            const pdfPageOpsBinary = await resolveOptionalPdfPageOps();
            if (scanCleanupBinaryError) {
                reportIncomplete([scanCleanupBinaryError]);
            } else if (!pdfPageOpsBinary) {
                reportIncomplete([`required OCR text-layer writer is unavailable: ${pdfPageOps}`]);
            } else {
                const productionRunner = await loadProductionRunner(scanCleanupBinary);
                const scanCleanupEngineIdentity = scanCleanupBinary ? null : await productionRunner.getScanCleanupEngineIdentity();
                const missingWasmArtifacts = scanCleanupBinary ? [] : probeWasmScanCleanupArtifacts(scanCleanupEngineIdentity);
                const recognize = productionRunner.createTesseractEngine({
                    loadEngine: async () => ({
                        factory: (await import(pathToFileURL(join(engineDirectory, 'evb-tesseract.mjs')).href)).default,
                        module: await WebAssembly.compile(await readFile(join(engineDirectory, 'evb-tesseract.wasm'))),
                    }),
                    loadModel: async (code) => new Uint8Array(await readFile(join(tessdataDirectory, `${code}.traineddata`))),
                });
                // The OCR job hands the engine host page rasters as files, as on desktop.
                runEngine = async (request) => recognize({...request, image: await productionRunner.readOcrEngineImage(request.image)});
                const recognitionPresets = {
                    defaults: productionRunner.DEFAULT_OCR_RECOGNITION_OPTIONS,
                    'balanced-clean': {
                        ...productionRunner.DEFAULT_OCR_RECOGNITION_OPTIONS,
                        preprocessingMode: 'clean',
                    },
                    'poor-scan': productionRunner.POOR_SCAN_OCR_RECOGNITION_OPTIONS,
                };
                recognitionOptions = recognitionPresets[recognitionPreset];
                process.stdout.write(
                    `OCR quality configuration: ${JSON.stringify({
                        recognitionPreset,
                        recognitionOptions,
                        tessdataDirectory,
                        scanCleanupMode: scanCleanupBinary ? 'native-comparison' : 'wasm',
                        ...(scanCleanupBinary ? {scanCleanupBinary} : {scanCleanupEngineIdentity}),
                    })}\n`,
                );
                if (!recognitionOptions) {
                    reportIncomplete([
                        `EVB_OCR_QUALITY_OPTIONS must be one of ${Object.keys(recognitionPresets).join(', ')}; got ${recognitionPreset}`,
                    ]);
                } else if (missingWasmArtifacts.length > 0) {
                    reportIncomplete(missingWasmArtifacts);
                } else {
                    // Asserted after the other corpora so every report is printed.
                    const cleanLanguageReport = await runCleanLanguageBenchmark({
                        productionRunner,
                        scanCleanupBinary,
                        pdfPageOpsBinary,
                    });
                    if (degradedOptIn) {
                        const fixtureDirectory = join(workDirectory, 'ocr-language-quality-degraded-fixture');
                        const fixture = await generateOcrLanguageQualityFixture({
                            repositoryRoot,
                            outputDirectory: fixtureDirectory,
                        });
                        const degradedReport = await runDegradedLanguageBenchmark({
                            fixture,
                            productionRunner,
                            pdfPageOpsBinary,
                        });
                        process.stdout.write(`MLOCR-03 degraded raster report: ${JSON.stringify(degradedReport)}\n`);
                    } else {
                        process.stdout.write(
                            'MLOCR-03 degraded raster benchmark skipped; set EVB_OCR_QUALITY_DEGRADED=1 or use the required quality command\n',
                        );
                    }
                    const failures = [];
                    const preprocessingCoverage = new Set();
                    for (const [index, testCase] of corpus.entries()) {
                        const imagePath = join(workDirectory, `${testCase.id}.png`);
                        await writeFile(imagePath, await renderCorpusImage(testCase, index));
                        const caseDirectory = join(workDirectory, testCase.id);
                        // The scan-like legacy diagnostic exists to exercise clean
                        // preprocessing, so it always uses the Poor scan profile.
                        const result = await productionRunner.runProductionOcrQualityCase({
                            dpi: 300,
                            recognitionOptions: productionRunner.POOR_SCAN_OCR_RECOGNITION_OPTIONS,
                            inputPath: imagePath,
                            language: testCase.language,
                            outputDirectory: caseDirectory,
                            tessdataDirectory,
                            runEngine,
                        });
                        preprocessingCoverage.add(result.preprocessing);
                        const repairedPdfPath = await writeSinglePageTextLayer(pdfPageOpsBinary, result, 300, caseDirectory);
                        const {stdout: searchablePdfText} = await execFileAsync(pdftotext, [repairedPdfPath, '-'], {timeout: 30_000});
                        const expected = testCase.lines.join('\n');
                        const metrics = measureOcrQuality(expected, result.text);
                        const pdfMetrics = measureOcrQuality(expected, searchablePdfText);
                        const faithfulMissingTokens = testCase.criticalTokens.filter(
                            (token) =>
                                !retainsFaithfulCriticalToken(result.text, token) ||
                                !retainsFaithfulCriticalToken(searchablePdfText, token),
                        );
                        const compatibilityMissingTokens = testCase.criticalTokens.filter(
                            (token) => !retainsCriticalToken(result.text, token) || !retainsCriticalToken(searchablePdfText, token),
                        );
                        process.stdout.write(
                            `${testCase.id}: faithful CER=${metrics.faithful.cer.toFixed(4)} / ${metrics.faithful.denominator.cer} Unicode scalars, WER=${metrics.faithful.wer.toFixed(4)} / ${metrics.faithful.denominator.wer} tokens (NFC, ${metrics.faithful.tokenizer}); compatibility CER=${metrics.compatibility.cer.toFixed(4)} / ${metrics.compatibility.denominator.cer} Unicode scalars, WER=${metrics.compatibility.wer.toFixed(4)} / ${metrics.compatibility.denominator.wer} tokens (${metrics.compatibility.normalization}, ${metrics.compatibility.tokenizer}); searchable PDF faithful CER=${pdfMetrics.faithful.cer.toFixed(4)} / ${pdfMetrics.faithful.denominator.cer} Unicode scalars, WER=${pdfMetrics.faithful.wer.toFixed(4)} / ${pdfMetrics.faithful.denominator.wer} tokens (NFC, ${pdfMetrics.faithful.tokenizer}); searchable PDF compatibility CER=${pdfMetrics.compatibility.cer.toFixed(4)} / ${pdfMetrics.compatibility.denominator.cer} Unicode scalars, WER=${pdfMetrics.compatibility.wer.toFixed(4)} / ${pdfMetrics.compatibility.denominator.wer} tokens (${pdfMetrics.compatibility.normalization}, ${pdfMetrics.compatibility.tokenizer}); words=${result.wordCount}; empty reference=${metrics.faithful.referenceEmpty}\n`,
                        );
                        if (
                            metrics.faithful.cer > testCase.maxCer ||
                            metrics.faithful.wer > testCase.maxWer ||
                            pdfMetrics.faithful.cer > testCase.maxCer ||
                            pdfMetrics.faithful.wer > testCase.maxWer ||
                            result.wordCount === 0 ||
                            faithfulMissingTokens.length > 0
                        ) {
                            failures.push({
                                id: testCase.id,
                                faithfulActual: metrics.faithful.normalizedActual,
                                faithfulCer: metrics.faithful.cer,
                                faithfulWer: metrics.faithful.wer,
                                faithfulCerDenominator: metrics.faithful.denominator.cer,
                                faithfulWerDenominator: metrics.faithful.denominator.wer,
                                compatibilityActual: metrics.compatibility.normalizedActual,
                                compatibilityCer: metrics.compatibility.cer,
                                compatibilityWer: metrics.compatibility.wer,
                                pdfFaithfulActual: pdfMetrics.faithful.normalizedActual,
                                pdfFaithfulCer: pdfMetrics.faithful.cer,
                                pdfFaithfulWer: pdfMetrics.faithful.wer,
                                pdfCompatibilityActual: pdfMetrics.compatibility.normalizedActual,
                                pdfCompatibilityCer: pdfMetrics.compatibility.cer,
                                pdfCompatibilityWer: pdfMetrics.compatibility.wer,
                                maxCer: testCase.maxCer,
                                maxWer: testCase.maxWer,
                                faithfulMissingTokens,
                                compatibilityMissingTokens,
                            });
                        }
                    }
                    if (failures.length > 0) {
                        throw new Error(`OCR quality regression:\n${JSON.stringify(failures, null, 2)}`);
                    }
                    assertCleanLanguageReport(cleanLanguageReport);
                    if (required && !preprocessingCoverage.has('clean-applied')) {
                        reportIncomplete(['required OCR quality coverage did not exercise successful clean preprocessing']);
                    } else {
                        process.stdout.write(
                            `Production coverage: runOcrFileBased profile/hOCR structured layer/native ocr-text-layer searchable PDF; preprocessing=${[...preprocessingCoverage].join(',')} (legacy image-only diagnostic; Poppler rasterization is covered by OCR pipeline integration tests)\n`,
                        );
                        process.stdout.write(`Legacy image-only diagnostic passed (${corpus.length} degraded multilingual cases)\n`);
                    }
                }
            }
        }
    }
} finally {
    await rm(workDirectory, {
        recursive: true,
        force: true,
    });
}
