import { runPdfImageCombineHostInWorker } from '@node-runtime/pdfImageCombineHostWasmRunner';
import { PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME } from '@contracts/pdfImageCombineHostAbi';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { copyFile, mkdir, mkdtemp, open, readFile, readdir, rename, rm, stat, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { availableParallelism, tmpdir, totalmem } from 'node:os';
import * as v from 'valibot';
import { SCAN_CLEANUP_OUTPUT_HALVES, SCAN_CLEANUP_OUTPUT_MODES } from '@contracts/scan-cleanup/domain';
import type {
    IScanCleanupDetectionResult,
    IScanCleanupOptions,
    TScanCleanupOutputModeSetting,
    TScanCleanupProgress,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IScanCleanupRuntimePolicy } from '@contracts/resourcePolicies';
import { DEFAULT_SCAN_CLEANUP_PREFERENCES } from '@contracts/scan-cleanup/scanCleanupSettings';
import {
    createScanCleanupDetectionSignature,
    createScanCleanupPlacementAnchorCalibrationSignature,
} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {
    buildScanCleanupPlacementAnchorSummary,
    resolveScanCleanupDocumentPlacementAnchors,
    toScanCleanupInkSheet,
} from '@evb/scan-cleanup/core/placementAnchors';
import { usesScanCleanupInkAlignment } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import { createFileBackedScanCleanupDetectionResultStore } from '@evb/scan-cleanup/core/fileBackedResultStore';
import { ScanCleanupPdfValidationError, ScanCleanupStreamingEvidenceError } from '@evb/scan-cleanup/core/errors';
import { extractPdfMrcLayers, extractPdfMrcLayersBatch } from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import { createPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { readAvailableScratchBytes } from '@evb/scan-cleanup/core/resolveRasterHandoff';
import { createScanCleanupPageRasterSource, detectSourceDpiDetails } from '@evb/scan-cleanup/core/sourceDpiDetection';
import { SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@evb/scan-cleanup/core/pageBatches';
import { runScanCleanupDetection, type IScanCleanupDetectionDependencies } from '@evb/scan-cleanup/core/detection';
import {
    runScanCleanupConversion,
    type IRunScanCleanupPipelineRequest,
    type IScanCleanupWorkerPaths,
} from '@evb/scan-cleanup/core/runScanCleanupConversion';
import {
    parseScanCleanupCompactManifest,
    resolveScanCleanupPageScope,
    type IScanCleanupOutputMapping,
    type IScanCleanupOutputPageForSummary,
    type IScanCleanupRepresentationReport,
} from '@evb/scan-cleanup/core/index';
import {
    SCAN_CLEANUP_HOST_RASTER_SENTINEL,
    type IScanCleanupProcessResult,
    type IScanCleanupDetectionResultStore,
    type IScanCleanupPageRasterSource,
    type IRunScanCleanupPipelineDependencies,
    type TScanCleanupGetPageCount,
    type TScanCleanupRunCommand,
    type IScanCleanupRunCommandOptions,
    type TScanCleanupLog,
} from '@evb/scan-cleanup/core/types';
import { isScanCleanupCliFallbackSentinel } from '@evb/scan-cleanup/core/compactManifest';
import { resolveExternalPdfOracle } from '@scripts/externalPdfOracle.mjs';
import {
    CLI_RUST_RASTER_IDENTITY,
    createCliRenderers,
    createCliRustRenderers,
    buildCliRawMaskEvidenceManifest,
    compactScanCleanupDetectionVerdicts,
    requireCliPublishedRaster,
    resolveCliNativeToolPath,
    resolveCliScanCleanupEngine,
    runCliNativeToolCommand,
    runCliPageOps,
    runCliQpdf,
    runScanCleanupEngineManifest,
    snapshotCliDiagnosticMasks,
    writeCliWasmPdfPage,
    type ICliPdfCombineWasmPage,
    type ICliRawMaskEvidence,
} from '@scripts/scanCleanupCliAdapters';
import { createCliRetention } from '@scripts/createCliRetention';
import { flattenLayeredManifestPage } from '@scripts/flattenLayeredManifestPage';
import {
    createScanCleanupDetectionCacheKey,
    DEFAULT_SCAN_CLEANUP_DETECTION_CACHE_PATH,
    runScanCleanupDetectionWithCache,
    type IScanCleanupDetectionRunResult,
} from '@scripts/scanCleanupDetectionCache';

const IMAGE_COMBINE_FALLBACK = '__scan_cleanup_cli_image_combine_fallback__';

const cliDetectionFileSystem: NonNullable<IScanCleanupDetectionDependencies['fileSystem']> = {
    copyFile,
    mkdir,
    mkdtemp,
    open,
    readFile: async (path, encoding) => readFile(path, encoding),
    readdir: async (path, options) => readdir(path, options),
    rename,
    rm,
    stat,
    writeFile,
};

interface IScanCleanupCliArguments {
    sourcePdfPath: string;
    outputPdfPath: string;
    pages?: number[];
    parity: boolean;
    diagnosticEvidenceDirectory?: string;
    diagnosticMaskPages?: number[];
    detectionCachePath?: string;
    refreshDetection: boolean;
    options: IScanCleanupOptions;
}

const scanCleanupOutputMappingSchema: v.GenericSchema<unknown, IScanCleanupOutputMapping> = v.object({
    sourcePage: v.number(),
    half: v.picklist(SCAN_CLEANUP_OUTPUT_HALVES),
    outputOrdinal: v.nullable(v.number()),
    rotationDegrees: v.picklist([0, 90, 180, 270] as const),
    excluded: v.boolean(),
    blank: v.boolean(),
});

const scanCleanupOutputPageSummarySchema = v.looseObject({
    outputPageNumber: v.number(),
    sourcePageNumber: v.number(),
    semanticMode: v.picklist(SCAN_CLEANUP_OUTPUT_MODES),
    representation: v.string(),
    preservationReason: v.nullable(v.string()),
    sourceDpi: v.nullable(v.number()),
    sourceBackgroundDpi: v.nullable(v.number()),
    renderDpi: v.number(),
    illuminationNormalized: v.boolean(),
    textToneApplied: v.boolean(),
    binarizationMode: v.nullable(v.string()),
    half: v.picklist(SCAN_CLEANUP_OUTPUT_HALVES),
    outputOrdinal: v.number(),
    rotationDegrees: v.picklist([0, 90, 180, 270] as const),
    excluded: v.boolean(),
    blank: v.boolean(),
}) satisfies v.GenericSchema<unknown, IScanCleanupOutputPageForSummary>;

const scanCleanupRepresentationReportSchema = v.looseObject({
    outputBytes: v.optional(v.number()),
    outputToSourceByteRatio: v.optional(v.number()),
    outputMappings: v.array(scanCleanupOutputMappingSchema),
    pages: v.array(scanCleanupOutputPageSummarySchema),
    outputMappingsSidecarPath: v.optional(v.string()),
    pagesSidecarPath: v.optional(v.string()),
});

const scanCleanupProvenanceStampSummarySchema = v.looseObject({
    resolvedPlanSha256: v.optional(v.string()),
    buildIds: v.looseObject({
        assemblerBackend: v.string(),
        transportMode: v.string(),
    }),
});

function requireFlagValue(args: readonly string[], flag: string): string {
    const index = args.indexOf(flag);
    const value = index >= 0 ? args[index + 1] : undefined;
    if (value === undefined) {
        throw new Error(`Missing required ${flag} argument for ${IMAGE_COMBINE_FALLBACK}`);
    }
    return value;
}

function buildSourcePageToOutputPages(report: Pick<IScanCleanupRepresentationReport, 'pages' | 'outputMappings'>) {
    const outputPageByOrdinal = new Map(report.pages.map((page) => [page.outputOrdinal, page.outputPageNumber] as const));
    const outputPagesBySource = new Map<number, number[]>();
    for (const mapping of report.outputMappings) {
        const outputPages = outputPagesBySource.get(mapping.sourcePage) ?? [];
        if (mapping.outputOrdinal !== null) {
            const outputPageNumber = outputPageByOrdinal.get(mapping.outputOrdinal);
            if (outputPageNumber === undefined) {
                throw new Error(`Representation report is missing output ordinal ${String(mapping.outputOrdinal)}`);
            }
            outputPages.push(outputPageNumber);
        }
        outputPagesBySource.set(mapping.sourcePage, outputPages);
    }
    return [...outputPagesBySource]
        .sort(([left], [right]) => left - right)
        .map(([sourcePage, outputPages]) => ({
            outputPages,
            sourcePage,
        }));
}

function printUsage() {
    process.stderr.write(
        [
            'Usage: pnpm tsx scripts/scan-cleanup-convert.ts --source <pdf> --out <pdf> [flags]',
            '',
            'Flags:',
            '  --no-crop-content',
            '  --no-match-page-size',
            '  --output-mode auto|bw|gray|color|mixed',
            '  --pages <list-or-ranges>',
            '  --preserve-original-quality',
            '  --layout-mode auto|force-single|force-two-page',
            '  --binarization auto|otsu|sauvola|wolf',
            '  --no-normalize-illumination',
            '  --reading-order ltr|rtl',
            '  --thickness <number>',
            '  --despeckle-level off|cautious|normal|aggressive',
            '  --auto-dewarp [--auto-dewarp-depth <number>]',
            '  --skip-blank-pages',
            '  --parity',
            `  --detection-cache [<directory-or-json-path>] (default: ${DEFAULT_SCAN_CLEANUP_DETECTION_CACHE_PATH})`,
            '  --refresh-detection',
            '  --diagnostic-evidence-dir <directory>',
            '  --diagnostic-mask-pages <output-page-list-or-ranges>',
        ].join('\n') + '\n',
    );
}

function parsePageList(value: string) {
    const pages: number[] = [];
    for (const token of value.split(',')) {
        const range = token.trim();
        if (!range) {
            continue;
        }
        const separator = range.indexOf('-');
        if (separator < 0) {
            const page = Number.parseInt(range, 10);
            if (!Number.isSafeInteger(page) || page < 1) {
                throw new Error(`Invalid page selector: ${range}`);
            }
            pages.push(page);
            continue;
        }
        const first = Number.parseInt(range.slice(0, separator), 10);
        const last = Number.parseInt(range.slice(separator + 1), 10);
        if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first < 1 || last < first) {
            throw new Error(`Invalid page range: ${range}`);
        }
        for (let page = first; page <= last; page += 1) {
            pages.push(page);
        }
    }
    if (pages.length === 0) {
        throw new Error('The --pages selector is empty');
    }
    const orderedPages = pages.sort((left, right) => left - right);
    for (let index = 1; index < orderedPages.length; index += 1) {
        if (orderedPages[index] === orderedPages[index - 1]) {
            throw new Error(`Duplicate page selector: ${String(orderedPages[index])}`);
        }
    }
    return orderedPages;
}

function parseMargins(value: string) {
    const values = value.split(',').map((item) => Number.parseFloat(item.trim()));
    if (values.length === 1 && Number.isFinite(values[0])) {
        return {
            leftMm: values[0]!,
            topMm: values[0]!,
            rightMm: values[0]!,
            bottomMm: values[0]!,
        };
    }
    if (values.length !== 4 || values.some((valueItem) => !Number.isFinite(valueItem))) {
        throw new Error(`Invalid margins: ${value}`);
    }
    return {
        leftMm: values[0]!,
        topMm: values[1]!,
        rightMm: values[2]!,
        bottomMm: values[3]!,
    };
}

function parseArguments(argv: readonly string[]): IScanCleanupCliArguments {
    const options: IScanCleanupOptions = {
        ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
        marginsMm: { ...DEFAULT_SCAN_CLEANUP_PREFERENCES.marginsMm },
        layoutMode: 'auto',
        outputMode: 'auto',
        pageOverrides: {},
    };
    let sourcePdfPath: string | undefined;
    let outputPdfPath: string | undefined;
    let pages: number[] | undefined;
    let parity = false;
    let diagnosticEvidenceDirectory: string | undefined;
    let diagnosticMaskPages: number[] | undefined;
    let detectionCachePath: string | undefined;
    let refreshDetection = false;
    const valueFor = (index: number, flag: string) => {
        const value = argv[index + 1];
        if (value === undefined || value.startsWith('--')) {
            throw new Error(`${flag} requires a value`);
        }
        return value;
    };
    for (let index = 0; index < argv.length; index += 1) {
        const argument = argv[index]!;
        if (argument === '--') {
            continue;
        }
        switch (argument) {
            case '--source':
                sourcePdfPath = resolve(valueFor(index, argument));
                index += 1;
                break;
            case '--out':
                outputPdfPath = resolve(valueFor(index, argument));
                index += 1;
                break;
            case '--no-crop-content':
                options.crop = false;
                break;
            case '--no-match-page-size':
                options.matchPageSize = false;
                break;
            case '--output-mode': {
                const value = valueFor(index, argument);
                const normalized = value === 'gray' ? 'grayscale' : value;
                if (!['auto', 'bw', 'grayscale', 'color', 'mixed'].includes(normalized)) {
                    throw new Error(`Invalid output mode: ${value}`);
                }
                options.outputMode = normalized as TScanCleanupOutputModeSetting;
                index += 1;
                break;
            }
            case '--pages':
                pages = parsePageList(valueFor(index, argument));
                index += 1;
                break;
            case '--preserve-original-quality':
                options.preserveOriginalQuality = true;
                break;
            case '--layout-mode': {
                const value = valueFor(index, argument);
                if (!['auto', 'force-single', 'force-two-page'].includes(value)) {
                    throw new Error(`Invalid layout mode: ${value}`);
                }
                options.layoutMode = value as IScanCleanupOptions['layoutMode'];
                index += 1;
                break;
            }
            case '--binarization': {
                const value = valueFor(index, argument);
                if (!['auto', 'otsu', 'sauvola', 'wolf'].includes(value)) {
                    throw new Error(`Invalid binarization method: ${value}`);
                }
                options.binarization = value as NonNullable<IScanCleanupOptions['binarization']>;
                index += 1;
                break;
            }
            case '--no-normalize-illumination':
                options.normalizeIllumination = false;
                break;
            case '--reading-order': {
                const value = valueFor(index, argument);
                if (value !== 'ltr' && value !== 'rtl') {
                    throw new Error(`Invalid reading order: ${value}`);
                }
                options.readingOrder = value;
                index += 1;
                break;
            }
            case '--thickness': {
                const value = Number.parseFloat(valueFor(index, argument));
                if (!Number.isFinite(value) || value < -5 || value > 5) {
                    throw new Error(`Invalid thickness: ${String(value)}`);
                }
                options.thickness = value;
                index += 1;
                break;
            }
            case '--margins-mm':
                options.marginsMm = parseMargins(valueFor(index, argument));
                index += 1;
                break;
            case '--despeckle-level': {
                const value = valueFor(index, argument);
                if (!['off', 'cautious', 'normal', 'aggressive'].includes(value)) {
                    throw new Error(`Invalid despeckle level: ${value}`);
                }
                options.despeckleLevel = value as NonNullable<IScanCleanupOptions['despeckleLevel']>;
                index += 1;
                break;
            }
            case '--auto-dewarp':
                options.autoDewarp = true;
                break;
            case '--auto-dewarp-depth': {
                const value = Number.parseFloat(valueFor(index, argument));
                if (!Number.isFinite(value) || value < 0.5 || value > 4) {
                    throw new Error(`Invalid auto-dewarp depth: ${String(value)}`);
                }
                options.autoDewarpDepth = value;
                options.autoDewarp = true;
                index += 1;
                break;
            }
            case '--skip-blank-pages':
                options.skipBlankPages = true;
                break;
            case '--parity':
                parity = true;
                break;
            case '--detection-cache': {
                const value = argv[index + 1];
                detectionCachePath =
                    value === undefined || value.startsWith('--') ? resolve(DEFAULT_SCAN_CLEANUP_DETECTION_CACHE_PATH) : resolve(value);
                if (value !== undefined && !value.startsWith('--')) {
                    index += 1;
                }
                break;
            }
            case '--refresh-detection':
                refreshDetection = true;
                break;
            case '--diagnostic-evidence-dir':
                diagnosticEvidenceDirectory = resolve(valueFor(index, argument));
                index += 1;
                break;
            case '--diagnostic-mask-pages':
                diagnosticMaskPages = parsePageList(valueFor(index, argument));
                index += 1;
                break;
            case '--help':
            case '-h':
                printUsage();
                process.exitCode = 0;
                throw new Error('');
            default:
                throw new Error(`Unknown argument: ${argument}`);
        }
    }
    if (sourcePdfPath === undefined || outputPdfPath === undefined) {
        printUsage();
        throw new Error('--source and --out are required');
    }
    if (sourcePdfPath === outputPdfPath) {
        throw new Error('--source and --out must differ');
    }
    if ((diagnosticEvidenceDirectory === undefined) !== (diagnosticMaskPages === undefined)) {
        throw new Error('--diagnostic-evidence-dir and --diagnostic-mask-pages must be used together');
    }
    return {
        sourcePdfPath,
        outputPdfPath,
        ...(pages === undefined ? {} : { pages }),
        parity,
        ...(detectionCachePath === undefined ? {} : { detectionCachePath }),
        refreshDetection,
        ...(diagnosticEvidenceDirectory === undefined ? {} : { diagnosticEvidenceDirectory }),
        ...(diagnosticMaskPages === undefined ? {} : { diagnosticMaskPages }),
        options,
    };
}

function resolveTool(binaryName: string, crateName: string, envName?: string) {
    const envOverride = envName === undefined ? undefined : process.env[envName];
    const resolved = resolveCliNativeToolPath(binaryName, crateName, process.cwd(), envOverride);
    if (resolved === null) {
        const hint = envName ? ` Set ${envName} or install ${binaryName} on PATH.` : '';
        throw new Error(`Native tool is unavailable: ${crateName}/${binaryName}.${hint}`);
    }
    if (isScanCleanupCliFallbackSentinel(resolved)) {
        throw new Error(`Native tool path collides with the CLI fallback sentinel namespace: ${resolved}`);
    }
    return resolved;
}

function cliLog(level: 'debug' | 'warn' | 'error', message: string) {
    if (level !== 'debug' || process.env.EVB_SCAN_CLEANUP_CLI_DEBUG === '1') {
        process.stderr.write(`[scan-cleanup] ${level}: ${message}\n`);
    }
}

function nativeOptions(options: IScanCleanupRunCommandOptions | undefined, fallbackLog: TScanCleanupLog): IScanCleanupRunCommandOptions {
    return {
        ...(options ?? {}),
        log: options?.log ?? fallbackLog,
    };
}

function resolveWasmManifestPage(parts: string[]): ICliPdfCombineWasmPage | null {
    const kind = parts[0];
    const widthPoints = Number.parseFloat(parts[1] ?? '');
    const heightPoints = Number.parseFloat(parts[2] ?? '');
    if (!Number.isFinite(widthPoints) || widthPoints <= 0 || !Number.isFinite(heightPoints) || heightPoints <= 0) {
        return null;
    }
    if (kind === 'image-bilevel' && parts[3] !== undefined) {
        return {
            heightPoints,
            input: {
                kind: 'mask',
                imagePath: parts[3],
            },
            widthPoints,
        };
    }
    if (kind === 'image' && parts[3] !== undefined) {
        return {
            heightPoints,
            input: {
                kind: 'image',
                imagePath: parts[3],
            },
            widthPoints,
        };
    }
    if (kind === 'image-jpeg' && parts[4] !== undefined) {
        const jpegQuality = Number.parseInt(parts[3] ?? '', 10);
        return Number.isSafeInteger(jpegQuality) && jpegQuality > 0
            ? {
                  heightPoints,
                  input: {
                      kind: 'image',
                      imagePath: parts[4],
                  },
                  jpegQuality,
                  widthPoints,
              }
            : null;
    }
    if (kind === 'layered-jpeg' && parts[5] !== undefined) {
        const jpegQuality = Number.parseInt(parts[3] ?? '', 10);
        return Number.isSafeInteger(jpegQuality) && jpegQuality > 0 && parts[4] !== undefined
            ? {
                  heightPoints,
                  input: {
                      backgroundPath: parts[4],
                      kind: 'layered',
                      maskPath: parts[5],
                  },
                  jpegQuality,
                  widthPoints,
              }
            : null;
    }
    if (kind === 'layered-color-jpeg' && parts[8] !== undefined) {
        const jpegQuality = Number.parseInt(parts[3] ?? '', 10);
        const color = [Number.parseInt(parts[6] ?? '', 10), Number.parseInt(parts[7] ?? '', 10), Number.parseInt(parts[8], 10)];
        return Number.isSafeInteger(jpegQuality) &&
            jpegQuality > 0 &&
            parts[4] !== undefined &&
            parts[5] !== undefined &&
            color.every((channel) => Number.isSafeInteger(channel) && channel >= 0 && channel <= 255)
            ? {
                  heightPoints,
                  input: {
                      backgroundPath: parts[4],
                      foregroundColor: color as [number, number, number],
                      kind: 'layered-color',
                      maskPath: parts[5],
                  },
                  jpegQuality,
                  widthPoints,
              }
            : null;
    }
    return null;
}

async function combineCliPagePdfs(
    pagePdfPaths: readonly string[],
    outputPath: string,
    qpdfBinary: string,
    options: IScanCleanupRunCommandOptions,
) {
    const qpdfArgs = ['--empty', '--pages', ...pagePdfPaths.flatMap((pagePath) => [pagePath, '1']), '--', outputPath];
    await runCliNativeToolCommand(qpdfBinary, qpdfArgs, options);
}

async function runImageCombineFallback(
    outputPath: string,
    manifestPath: string,
    qpdfBinary: string,
    img2pdfBinary: string,
    magickBinary: string,
    options: IScanCleanupRunCommandOptions,
) {
    const temporaryDirectory = await mkdtemp(join(tmpdir(), 'scan-cleanup-combine-'));
    try {
        const lines = parseScanCleanupCompactManifest(await readFile(manifestPath, 'utf8'));
        const pagePdfPaths: string[] = [];
        for (const [index, line] of lines.entries()) {
            const parts = line.split('\t');
            const kind = parts[0];
            if (kind === undefined || parts[1] === undefined || parts[2] === undefined) {
                throw new Error(`Invalid scan-cleanup combine manifest line ${String(index + 1)}`);
            }
            const pagePdfPath = join(temporaryDirectory, `page-${String(index + 1)}.pdf`);
            const wasmPage = resolveWasmManifestPage(parts);
            let writtenWithWasm = false;
            if (wasmPage !== null) {
                try {
                    writtenWithWasm = await writeCliWasmPdfPage(wasmPage, pagePdfPath, temporaryDirectory, magickBinary, index, options);
                } catch (error) {
                    options.log?.('debug', `CLI PDF image combine WASM skipped page ${String(index + 1)}: ${String(error)}`);
                }
            }
            if (!writtenWithWasm) {
                let inputPath: string;
                if (
                    kind === 'layered-jpeg' ||
                    kind === 'soft-layered-jpeg' ||
                    kind === 'affine-masked-layered-jpeg' ||
                    kind === 'layered-color-jpeg'
                ) {
                    inputPath = await flattenLayeredManifestPage(parts, temporaryDirectory, magickBinary, options);
                } else {
                    const manifestInputPath = parts.at(-1);
                    if (manifestInputPath === undefined) {
                        throw new Error(`Image-combine manifest page ${String(index + 1)} has no input path`);
                    }
                    inputPath = manifestInputPath;
                }
                await runCliNativeToolCommand(
                    img2pdfBinary,
                    [
                        '--nodate',
                        '--pillow-limit-break',
                        '--pagesize',
                        `${parts[1]}ptx${parts[2]}pt`,
                        '--fit',
                        'fill',
                        '--output',
                        pagePdfPath,
                        inputPath,
                    ],
                    options,
                );
            }
            pagePdfPaths.push(pagePdfPath);
            options.onStdout?.(
                JSON.stringify({
                    type: 'progress',
                    processed: index + 1,
                    total: lines.length,
                    percent: ((index + 1) / Math.max(1, lines.length)) * 100,
                    elapsedMs: 0,
                }) + '\n',
            );
        }
        await combineCliPagePdfs(pagePdfPaths, outputPath, qpdfBinary, options);
        return {
            exitCode: 0,
            stdout: '',
            stderr: '',
        } satisfies IScanCleanupProcessResult;
    } finally {
        await rm(temporaryDirectory, {
            force: true,
            recursive: true,
        });
    }
}

function getProgressKey(progress: TScanCleanupProgress) {
    return `${progress.stage}:${String(progress.completedUnits)}:${String(progress.totalUnits)}`;
}

type TScanCleanupCliDetectionRequestFields = Pick<
    IRunScanCleanupPipelineRequest,
    | 'detectionResultStore'
    | 'documentPriorByPage'
    | 'layoutByPage'
    | 'outputModeRecommendations'
    | 'pagePlanEvidenceByPage'
    | 'placementAnchorsByPage'
    | 'placementAnchorSummary'
    | 'softAlphaForegroundRecommendations'
    | 'sourcePageMetadataByPage'
>;

/**
 * Keep the CLI's legacy object fields as a small-document adapter. A large
 * detection result is handed to conversion as its open sidecar store, so
 * this helper never creates one object entry per source page.
 */
export function buildScanCleanupCliDetectionRequestFields(
    detection: IScanCleanupDetectionRunResult & Pick<IRunScanCleanupPipelineRequest, 'placementAnchorSummary'>,
    options: IScanCleanupOptions,
): TScanCleanupCliDetectionRequestFields {
    const placementFields =
        detection.placementAnchorSummary === undefined ? {} : { placementAnchorSummary: detection.placementAnchorSummary };
    if (
        detection.resultStore !== undefined &&
        (detection.results.length === 0 || detection.resultStore.pageCount > SCAN_CLEANUP_STREAMING_BATCH_PAGES)
    ) {
        return {
            detectionResultStore: detection.resultStore,
            ...placementFields,
        };
    }
    const layoutByPage: NonNullable<IRunScanCleanupPipelineRequest['layoutByPage']> = {};
    const pagePlanEvidenceByPage: NonNullable<IRunScanCleanupPipelineRequest['pagePlanEvidenceByPage']> = {};
    const outputModeRecommendations: NonNullable<IRunScanCleanupPipelineRequest['outputModeRecommendations']> = {};
    const softAlphaForegroundRecommendations: NonNullable<IRunScanCleanupPipelineRequest['softAlphaForegroundRecommendations']> = {};
    const sourcePageMetadataByPage: NonNullable<IRunScanCleanupPipelineRequest['sourcePageMetadataByPage']> = {};
    const documentPriorByPage: NonNullable<IRunScanCleanupPipelineRequest['documentPriorByPage']> = {};
    // Documents whose results are all at hand place `ink` the way the app's
    // renderer does, from every sheet, so the CLI prints what a run prints.
    const placementAnchorsByPage: NonNullable<IRunScanCleanupPipelineRequest['placementAnchorsByPage']> = Object.fromEntries(
        [
            ...resolveScanCleanupDocumentPlacementAnchors(
                options,
                detection.results.map(toScanCleanupInkSheet),
                detection.placementAnchorSummary,
            ),
        ].map(([pageNumber, anchors]) => [String(pageNumber), anchors]),
    );
    for (const result of detection.results) {
        const key = String(result.pageNumber);
        layoutByPage[key] = result.classification;
        if (result.pagePlanEvidence !== undefined) {
            pagePlanEvidenceByPage[key] = result.pagePlanEvidence;
        }
        if (result.recommendedOutputMode !== undefined) {
            outputModeRecommendations[key] = result.recommendedOutputMode;
        }
        if (result.softAlphaForegroundRecommendation !== undefined) {
            softAlphaForegroundRecommendations[key] = result.softAlphaForegroundRecommendation;
        }
        if (result.sourcePageMetadata !== undefined) {
            sourcePageMetadataByPage[key] = result.sourcePageMetadata;
        }
        if (result.documentPrior !== null) {
            documentPriorByPage[key] = result.documentPrior;
        }
    }
    return {
        documentPriorByPage,
        layoutByPage,
        outputModeRecommendations,
        pagePlanEvidenceByPage,
        ...placementFields,
        ...(Object.keys(placementAnchorsByPage).length === 0 ? {} : { placementAnchorsByPage }),
        softAlphaForegroundRecommendations,
        sourcePageMetadataByPage,
    };
}

export async function main() {
    const argumentsValue = parseArguments(process.argv.slice(2));
    const sourceStats = await stat(argumentsValue.sourcePdfPath);
    const qpdfBinary = resolveTool('qpdf', 'qpdf', 'EVB_QPDF_PATH');
    const explicitPdftoppmPath = process.env.EVB_PDFTOPPM_PATH?.trim();
    const useExternalPdftoppmOracle = Boolean(explicitPdftoppmPath);
    const pdftoppmBinary = useExternalPdftoppmOracle
        ? resolveExternalPdfOracle('pdftoppm', { override: explicitPdftoppmPath })
        : SCAN_CLEANUP_HOST_RASTER_SENTINEL;
    const scanCleanupEngine = resolveCliScanCleanupEngine();
    const scanCleanupBinary = scanCleanupEngine.binaryPath;
    // Page geometry and annotation overlays share the Wasm page-ops owner.
    // Outside parity mode the CLI retains per-page assembly and its fallback.
    const nativePageOpsBinary = resolveTool('evb-pdf-page-ops', 'pdf-page-ops', 'EVB_PDF_PAGE_OPS_PATH');
    const imageCombineBinary = argumentsValue.parity
        ? resolve('public', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME)
        : IMAGE_COMBINE_FALLBACK;
    const img2pdfBinary = process.env.EVB_SCAN_CLEANUP_IMG2PDF_PATH ?? 'img2pdf';
    const magickBinary = process.env.EVB_SCAN_CLEANUP_MAGICK_PATH ?? 'magick';
    let retainTemporaryRoot = false;
    const temporaryRoot = await mkdtemp(join(tmpdir(), 'scan-cleanup-cli-'));
    const detectionEvidenceDirectory = join(temporaryRoot, 'detection-evidence');
    const conversionEvidenceDirectory = join(temporaryRoot, 'conversion-evidence');
    const nativeEvidenceDirectory =
        argumentsValue.diagnosticEvidenceDirectory === undefined
            ? conversionEvidenceDirectory
            : join(argumentsValue.diagnosticEvidenceDirectory, 'native');
    await mkdir(detectionEvidenceDirectory, { recursive: true });
    await mkdir(conversionEvidenceDirectory, { recursive: true });
    if (argumentsValue.diagnosticEvidenceDirectory !== undefined) {
        await mkdir(join(argumentsValue.diagnosticEvidenceDirectory, 'native'), { recursive: true });
    }
    const log = cliLog satisfies TScanCleanupLog;
    let rawMaskEvidence: ICliRawMaskEvidence[] = [];
    const runCommand: TScanCleanupRunCommand = async (command, args, options) => {
        if (command === IMAGE_COMBINE_FALLBACK) {
            return runImageCombineFallback(
                requireFlagValue(args, '--output'),
                requireFlagValue(args, '--compact-manifest'),
                qpdfBinary,
                img2pdfBinary,
                magickBinary,
                nativeOptions(options, log),
            );
        }
        return runCliNativeToolCommand(command, args, nativeOptions(options, log));
    };
    const renderers = useExternalPdftoppmOracle
        ? createCliRenderers(runCommand)
        : createCliRustRenderers(process.cwd(), {
              pdfPageOpsBinary: nativePageOpsBinary,
              layerPolicy: 'pdf-default',
          });
    const getPageCount: TScanCleanupGetPageCount = async (pdfPath, options) => {
        const result = await runCommand(qpdfBinary, ['--show-npages', pdfPath], {
            allowedExitCodes: [0, 3],
            commandLabel: 'qpdf(cli-page-count)',
            ...(options?.signal === undefined ? {} : { signal: options.signal }),
            log,
        });
        const pageCount = Number.parseInt(result.stdout.trim(), 10);
        if (!Number.isSafeInteger(pageCount) || pageCount < 1) {
            throw new Error('Failed to read PDF page count');
        }
        return pageCount;
    };
    const detectSourceDpi = async (
        pdfPath: string,
        sourceLog: TScanCleanupLog,
        signal?: AbortSignal,
        pages?: readonly number[],
        onProgress?: (completedPages: number, totalPages: number) => void,
    ) =>
        detectSourceDpiDetails(pdfPath, sourceLog, signal, pages, onProgress, runCliPageOps, {
            pdfPageOpsBinary: nativePageOpsBinary,
        });
    const detectRasterPages = async (pdfPath: string, signal: AbortSignal): Promise<IScanCleanupPageRasterSource> =>
        createScanCleanupPageRasterSource({
            pdfPath,
            pdfPageOpsBinary: nativePageOpsBinary,
            detectSourceDpi,
            log,
            signal,
            documentPageCount: await getPageCount(pdfPath, { signal }),
        });
    const getPageSizeStoreForDetection = (pdfPath: string, signal: AbortSignal) =>
        Promise.resolve(
            createPdfPageSizeStore(pdfPath, {
                pdfPageOpsBinary: nativePageOpsBinary,
                qpdfBinary,
                log,
                runPageOps: runCliPageOps,
                signal,
                tempDir: temporaryRoot,
            }),
        );
    const retention = createCliRetention(
        temporaryRoot,
        argumentsValue.sourcePdfPath,
        (pdfPath, signal) => getPageCount(pdfPath, { signal }),
        detectRasterPages,
        getPageSizeStoreForDetection,
    );
    const policy: IScanCleanupRuntimePolicy = {
        logicalCpus: availableParallelism(),
        rasterConcurrency: Math.max(1, Math.min(8, availableParallelism())),
        totalRamBytes: totalmem(),
    };
    const logProgress = (prefix: string) => {
        let previous = '';
        return (_results: IScanCleanupDetectionResult[], progress: TScanCleanupProgress) => {
            const key = getProgressKey(progress);
            if (key === previous) {
                return;
            }
            previous = key;
            process.stderr.write(
                `[scan-cleanup] ${prefix} ${progress.stage} ${String(progress.completedUnits)}/${String(progress.totalUnits)}\n`,
            );
        };
    };
    const startedAt = performance.now();
    let detectionResultStore: IScanCleanupDetectionResultStore | undefined;
    try {
        const detectionCacheKey =
            argumentsValue.detectionCachePath === undefined
                ? undefined
                : await createScanCleanupDetectionCacheKey(argumentsValue.sourcePdfPath, argumentsValue.options, {
                      ...(useExternalPdftoppmOracle
                          ? { pdftoppmBinaryPath: pdftoppmBinary }
                          : { rasterIdentity: CLI_RUST_RASTER_IDENTITY, pdfPageOpsBinaryPath: nativePageOpsBinary }),
                      scanCleanupEngineIdentity: scanCleanupEngine.engineIdentity,
                  });
        const documentPageCount = await getPageCount(argumentsValue.sourcePdfPath);
        // An omitted CLI page list means the complete source. Keep that scope
        // lazy so a million-page conversion does not allocate one number per
        // page before detection or conversion starts.
        const sourcePageNumbers =
            argumentsValue.pages === undefined ? undefined : resolveScanCleanupPageScope(argumentsValue.pages, documentPageCount);
        const detectionStartedAt = performance.now();
        const detectionDependencies: IScanCleanupDetectionDependencies = {
            evidenceDirectory: detectionEvidenceDirectory,
            fileSystem: cliDetectionFileSystem,
            getAvailableScratchBytes: readAvailableScratchBytes,
            getTempDir: () => temporaryRoot,
            getPdftoppmBinary: () => pdftoppmBinary,
            getQpdfBinary: () => qpdfBinary,
            resolveBinary: () => scanCleanupBinary,
            renderPage: renderers.renderPage,
            renderPagePpm: renderers.renderPagePpm,
            runSidecar: runScanCleanupEngineManifest,
            runQpdf: runCliQpdf,
        };
        const documentRevision = `${String(sourceStats.mtimeMs)}:${String(sourceStats.size)}`;
        const detection: IScanCleanupDetectionRunResult & Pick<IRunScanCleanupPipelineRequest, 'placementAnchorSummary'> =
            await runScanCleanupDetectionWithCache({
                cachePath: argumentsValue.detectionCachePath,
                key: detectionCacheKey,
                refresh: argumentsValue.refreshDetection,
                log: (message) => process.stderr.write(`[scan-cleanup] ${message}\n`),
                detect: () =>
                    runScanCleanupDetection(
                        {
                            ownerId: 'scan-cleanup-cli',
                            documentRevision,
                            sourcePdfPath: argumentsValue.sourcePdfPath,
                            options: argumentsValue.options,
                        },
                        new AbortController().signal,
                        retention,
                        detectionDependencies,
                        policy,
                        logProgress('detect'),
                        log,
                    ),
            });
        const detectionDurationMs = performance.now() - detectionStartedAt;
        detectionResultStore = detection.resultStore;
        if (detection.results.length === 0 && detectionResultStore === undefined) {
            throw new Error('Scan cleanup detection returned no bounded result store');
        }
        let placementAnchorSummary = detection.placementAnchorSummary;
        if (usesScanCleanupInkAlignment(argumentsValue.options) && placementAnchorSummary === undefined) {
            // Cache entries retain detection evidence, not its ink calibration.
            // Reuse the same bounded calibration as a cold app detection run.
            if (detectionResultStore === undefined) {
                detectionResultStore = await createFileBackedScanCleanupDetectionResultStore({
                    rootDir: temporaryRoot,
                    pageCount: documentPageCount,
                });
                for (const result of detection.results) {
                    await detectionResultStore.append(result);
                }
            }
            placementAnchorSummary = await buildScanCleanupPlacementAnchorSummary({
                options: argumentsValue.options,
                resultStore: detectionResultStore,
                signal: new AbortController().signal,
                identity: {
                    documentRevision,
                    detectionSignature: createScanCleanupDetectionSignature(argumentsValue.options),
                    calibrationSignature: createScanCleanupPlacementAnchorCalibrationSignature(argumentsValue.options),
                },
            });
        }
        if (argumentsValue.diagnosticEvidenceDirectory !== undefined) {
            const evidenceDirectory = argumentsValue.diagnosticEvidenceDirectory;
            await Promise.all(
                detection.results.map((result) =>
                    writeFile(
                        join(evidenceDirectory, `analysis-${String(result.pageNumber)}.json`),
                        JSON.stringify(
                            {
                                pageNumber: result.pageNumber,
                                classification: result.classification,
                                ...(result.recommendedOutputMode === undefined
                                    ? {}
                                    : { recommendedOutputMode: result.recommendedOutputMode }),
                                ...(result.recommendedOutputModeReason === undefined
                                    ? {}
                                    : { recommendedOutputModeReason: result.recommendedOutputModeReason }),
                                ...(result.outputModeDiagnostics === undefined
                                    ? {}
                                    : { outputModeDiagnostics: result.outputModeDiagnostics }),
                            },
                            null,
                            2,
                        ) + '\n',
                    ),
                ),
            );
        }
        const conversionStartedAt = performance.now();
        const conversionDependencies: IRunScanCleanupPipelineDependencies = {
            evidenceDirectory: nativeEvidenceDirectory,
            getPageCount,
            getPageSizeStore: (pdfPath, options) =>
                createPdfPageSizeStore(pdfPath, {
                    ...options,
                    runPageOps: runCliPageOps,
                }),
            detectSourceDpi,
            renderPage: renderers.renderPage,
            renderPagePpm: renderers.renderPagePpm,
            runSidecar: runScanCleanupEngineManifest,
            runCommand,
            runPageOps: runCliPageOps,
            runQpdf: runCliQpdf,
            getAvailableScratchBytes: readAvailableScratchBytes,
            extractMrcLayers: extractPdfMrcLayers,
            extractMrcLayersBatch: extractPdfMrcLayersBatch,
            requirePublishedRaster: requireCliPublishedRaster,
            async combineCompactManifest(input) {
                if (argumentsValue.diagnosticEvidenceDirectory !== undefined && argumentsValue.diagnosticMaskPages !== undefined) {
                    rawMaskEvidence = await snapshotCliDiagnosticMasks(
                        input.manifestPath,
                        argumentsValue.diagnosticMaskPages,
                        argumentsValue.diagnosticEvidenceDirectory,
                    );
                }
                await runPdfImageCombineHostInWorker({
                    wasmPath: input.wasmPath,
                    compactManifestPath: input.manifestPath,
                    outputPath: input.outputPath,
                    maxPages: input.outputPageCount,
                    maxOutputBytes: input.maxOutputBytes,
                    signal: AbortSignal.any([input.signal, AbortSignal.timeout(input.timeoutMs)]),
                    onProgress: (progress) => input.onProgress(progress.processed, progress.total),
                });
            },
        };
        const paths: IScanCleanupWorkerPaths = {
            qpdfBinary,
            pdftoppmBinary,
            scanCleanupBinary,
            ...(scanCleanupEngine.threadsBinaryPath === undefined ? {} : { scanCleanupThreadsBinary: scanCleanupEngine.threadsBinaryPath }),
            pdfImageCombineBinary: imageCombineBinary,
            pdfPageOpsBinary: nativePageOpsBinary,
            provenanceStampSupport: true,
            tempDir: temporaryRoot,
        };
        const request: IRunScanCleanupPipelineRequest = {
            sourcePdfPath: argumentsValue.sourcePdfPath,
            outputPdfPath: argumentsValue.outputPdfPath,
            options: argumentsValue.options,
            ...(sourcePageNumbers === undefined ? {} : { sourcePageNumbers }),
            ...buildScanCleanupCliDetectionRequestFields(
                {
                    results: detection.results,
                    ...(detectionResultStore === undefined ? {} : { resultStore: detectionResultStore }),
                    ...(placementAnchorSummary === undefined ? {} : { placementAnchorSummary }),
                },
                argumentsValue.options,
            ),
        };
        const summary = await runScanCleanupConversion(
            request,
            paths,
            new AbortController().signal,
            (progress) => {
                const next = getProgressKey(progress);
                process.stderr.write(`[scan-cleanup] convert ${next}\n`);
            },
            policy,
            log,
            conversionDependencies,
        );
        const conversionDurationMs = performance.now() - conversionStartedAt;
        const outputStats = await stat(argumentsValue.outputPdfPath);
        const rawReportDescriptor: unknown = JSON.parse(
            await readFile(join(nativeEvidenceDirectory, 'scan-cleanup-representation-report.json'), 'utf8'),
        );
        const reportDescriptor = v.parse(scanCleanupRepresentationReportSchema, rawReportDescriptor);
        // A multi-batch run streams its mappings and page records to sidecars,
        // one record a line; the summary reports them like a one-batch run's.
        const readRecordSidecar = async <T>(
            inline: T[],
            sidecarPath: string | undefined,
            schema: v.GenericSchema<unknown, T>,
        ): Promise<T[]> =>
            inline.length > 0 || sidecarPath === undefined
                ? inline
                : (await readFile(sidecarPath, 'utf8'))
                      .split('\n')
                      .filter((line) => line.trim() !== '')
                      .map((line) => {
                          const parsedLine: unknown = JSON.parse(line);
                          return v.parse(schema, parsedLine);
                      });
        const report = {
            ...reportDescriptor,
            outputMappings: await readRecordSidecar(
                reportDescriptor.outputMappings,
                reportDescriptor.outputMappingsSidecarPath,
                scanCleanupOutputMappingSchema,
            ),
            pages: await readRecordSidecar(reportDescriptor.pages, reportDescriptor.pagesSidecarPath, scanCleanupOutputPageSummarySchema),
        };
        const rawStamp: unknown = JSON.parse(await readFile(join(nativeEvidenceDirectory, 'scan-cleanup-provenance-stamp.json'), 'utf8'));
        const stamp = v.parse(scanCleanupProvenanceStampSummarySchema, rawStamp);
        const summaryPath = `${argumentsValue.outputPdfPath}.summary.json`;
        const machineSummary = {
            source: argumentsValue.sourcePdfPath,
            output: argumentsValue.outputPdfPath,
            pages: summary.inputPages,
            outputPages: summary.outputPages,
            sourceBytes: sourceStats.size,
            outputBytes: outputStats.size,
            outputToSourceRatio: outputStats.size / sourceStats.size,
            parity: argumentsValue.parity,
            assemblerBackend: stamp.buildIds.assemblerBackend,
            transportMode: stamp.buildIds.transportMode,
            timings: {
                detectionMs: detectionDurationMs,
                conversionMs: conversionDurationMs,
                totalMs: performance.now() - startedAt,
            },
            detection: {
                pages: detectionResultStore?.pageCount ?? detection.results.length,
                results: detection.results.length === 0 ? [] : compactScanCleanupDetectionVerdicts(detection.results),
            },
            conversionSummary: summary,
            sourcePageToOutputPages: buildSourcePageToOutputPages(report),
            perPageStreamSizes: report.pages,
            representation: {
                outputBytes: report.outputBytes,
                outputToSourceByteRatio: report.outputToSourceByteRatio,
                outputMappings: report.outputMappings,
                resolvedPlanSha256: stamp.resolvedPlanSha256,
                assemblerBackend: stamp.buildIds.assemblerBackend,
                transportMode: stamp.buildIds.transportMode,
            },
        };
        await writeFile(summaryPath, JSON.stringify(machineSummary, null, 2) + '\n');
        if (argumentsValue.diagnosticEvidenceDirectory !== undefined) {
            const evidenceManifest = buildCliRawMaskEvidenceManifest(argumentsValue.outputPdfPath, rawMaskEvidence, report.pages);
            await writeFile(
                join(argumentsValue.diagnosticEvidenceDirectory, 'raw-mask-manifest.json'),
                JSON.stringify(evidenceManifest, null, 2) + '\n',
            );
        }
        process.stderr.write(`[scan-cleanup] wrote ${summaryPath}\n`);
    } catch (error) {
        // This CLI owns the scratch the run wrote; an invalid output it names
        // is the diagnostic, so it stays where the error says it is.
        retainTemporaryRoot = error instanceof ScanCleanupPdfValidationError || error instanceof ScanCleanupStreamingEvidenceError;
        throw error;
    } finally {
        try {
            await detectionResultStore?.close();
        } finally {
            await renderers.dispose().catch(() => undefined);
            if (retainTemporaryRoot) {
                process.stderr.write(`[scan-cleanup] kept diagnostics in ${temporaryRoot}\n`);
            } else {
                await rm(temporaryRoot, {
                    force: true,
                    recursive: true,
                });
            }
        }
    }
}

if (process.argv[1] !== undefined && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    void main().catch((error) => {
        if (error instanceof Error && getErrorMessage(error) === '') {
            return;
        }
        process.stderr.write(`[scan-cleanup] error: ${getErrorMessage(error)}\n`);
        process.exitCode = 1;
    });
}
