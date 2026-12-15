import { lstat, readFile, realpath, stat } from 'node:fs/promises';
import { basename, dirname, isAbsolute, join, normalize, resolve } from 'node:path';
import * as v from 'valibot';
import { requirePageNumber } from '@contracts/pageNumbers';
import { isRecord } from '@contracts/runtimeGuards';
import {
    NATIVE_SCAN_CLEANUP_DOCUMENT_INK_PRIOR_SCHEMA,
    type INativeScanCleanupManifestV3,
    type INativeScanCleanupPageV3,
    type TNativeScanCleanupDocumentInkPriorV3,
    type TNativeScanCleanupProgressV3,
} from '@contracts/scan-cleanup/nativeProtocolV3';
import {
    decodeNativeScanCleanupPageMetadataJson,
    decodeScanCleanupAnalyzeDetails,
    decodeScanCleanupPlanAnalysisDetails,
    InvalidScanCleanupNativeArtifactError,
    validateScanCleanupAnalysisJobs,
    type INativeScanCleanupPageArtifactMetadataV3,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import { isScanCleanupInkSampleEligible } from '@contracts/scan-cleanup/scanCleanupInkCalibration';
import type {
    AnalysisJob,
    BackgroundFile,
    CleanupOptions,
    DetailRenderGeometry,
    DocumentInkSample,
    OutputPlanes,
    ReconciliationCandidate,
    WasmAnalysisPageV3,
    WasmAnalyzePageRequestV2,
    WasmPageAnalysisV3,
    WasmPlanAnalysisRequestV3,
    WasmReduceInkPriorRequestV3,
    WasmRenderInkConsistencyV3,
    WasmRenderPageRequestV2,
    WasmSampleInkRequestV3,
} from '@contracts/scan-cleanup/nativeWire.generated';
import type { TWorkerLog } from '@electron/features/ocr/publicNative';
import {
    estimateScanCleanupEnginePageResidentBytes,
    resolveScanCleanupEngineMemoryBoundedConcurrency,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    probeScanCleanupRasterPixelCount,
    releaseScanCleanupEngineLeaseWorkers,
    runScanCleanupEngineCall,
    withScanCleanupEngineSession,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import {
    isScanCleanupEngineError,
    type IScanCleanupEngineAttachment,
    type IScanCleanupEngineOutputDestination,
    type IScanCleanupEngineResult,
    type TScanCleanupEngineVariant,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import {
    ScanCleanupEnginePublicationTransaction,
    type IStagedDestinationFile,
} from '@electron/features/scan-cleanup/engine/scanCleanupEnginePublication';
import { NativeScanCleanupError, replayScanCleanupPublicationJournal } from '@electron/features/scan-cleanup/worker/runScanCleanupSidecar';
import {
    chainJobBrokerRunContext,
    getActiveJobBrokerLease,
    mainJobBroker,
    type IJobBrokerRunContext,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import {
    assertScanCleanupPathWithinCanonicalRoot,
    canonicalizeScanCleanupAllowedRoot,
    createScanCleanupPathResolutionCache,
} from '@evb/scan-cleanup/core/assertScanCleanupPathWithinRoot';
import { ScanCleanupContractError, ScanCleanupNativeToolUnavailableError } from '@evb/scan-cleanup/core/errors';
import type { IScanCleanupExecutedEngineModule, IScanCleanupSidecarResult } from '@evb/scan-cleanup/core/types';

const DEFAULT_SCAN_CLEANUP_MANIFEST_TIMEOUT_MS = 6 * 60 * 60 * 1_000;
const MAX_MANIFEST_PAGES_PER_BATCH = 20_000;
const MAX_MANIFEST_PATH_BYTES = 4_096;
const MAX_MANIFEST_BYTES = MAX_MANIFEST_PAGES_PER_BATCH * 8 * 1024;
const MAX_STAGED_INPUT_WINDOW = 16;
const STAGED_INPUT_POLL_INTERVAL_MS = 5;
const STAGED_INPUT_WAIT_TIMEOUT_MS = 15 * 60 * 1_000;
const DEFAULT_MAX_PIXELS = 160_000_000;
const DEFAULT_MAX_DIMENSION_PX = 40_000;
const DEFAULT_LEAF_LEASE_RESIDENT_BYTES = 256 * 1024 * 1024;

export interface IRunScanCleanupEngineManifestOptions {
    priority?: 'background';
    timeoutMs?: number;
    allowedPathRoot?: string;
    /**
     * Explicit opt-in when `disposableScratchRoot` (or `allowedPathRoot`) is a
     * fresh, private, disposable run scratch directory owned as a single
     * disposable unit.
     */
    disposableScratchPublication?: boolean;
    /** Private per-run scratch root containing the manifest and destinations when narrower than `allowedPathRoot`. */
    disposableScratchRoot?: string;
    onRecoveryPending?: (recovery: Promise<boolean>) => void | Promise<void>;
    onResult?: (result: IScanCleanupSidecarResult) => void | Promise<void>;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
    maxThreads?: number;
    /** Resident memory reserved by overlapping raster producers sharing the same conversion lease. */
    reservedProducerResidentBytes?: number;
    /**
     * When `priority === 'background'`, signals that an interactive preview is
     * pending so Detection holds at most half its lease's CPU tokens instead of
     * adjusting OS process priority by PID.
     */
    isPreviewPending?: () => boolean;
}

const ALLOWED_MANIFEST_FIELDS: Readonly<Record<string, ReadonlySet<string>>> = {
    manifest: new Set([
        'version',
        'operation',
        'analysisPurpose',
        'renderMode',
        'canvasScope',
        'documentCanvas',
        'hostMemoryBytes',
        'stagedInputWindow',
        'stagedInputPeakPixels',
        'inkCalibrationPages',
        'documentInkPrior',
        'pages',
    ]),
    inkCalibrationPage: new Set([
        'sourcePageIndex',
        'trustedForegroundMaskPath',
        'trustedMrcBackgroundPath',
        'maxPixels',
        'maxDimensionPx',
    ]),
    documentInkPrior: new Set([
        'status',
        'sampleCount',
        'survivalP10',
        'survivalMedian',
        'survivalP90',
        'referenceWidth',
        'referenceHeight',
    ]),
    canvas: new Set(['widthPoints', 'heightPoints', 'widthPx', 'heightPx']),
    page: new Set([
        'inputPath',
        'analysisInputPath',
        'analysisDpi',
        'trustedForegroundMaskPath',
        'trustedMrcBackgroundPath',
        'sourcePageIndex',
        'pageMetadataPath',
        'options',
        'documentPrior',
        'detailRenderPlan',
        'pdfPage',
        'alternateInputPath',
        'alternateView',
        'outputs',
    ]),
    output: new Set([
        'outputPath',
        'metadataPath',
        'allowPdfPlacement',
        'bilevelOutputPath',
        'backgroundOutputPath',
        'foregroundMaskOutputPath',
        'foregroundAlphaOutputPath',
        'pictureMaskOutputPath',
        'tonePreservationAlphaOutputPath',
    ]),
    detail: new Set([
        'baseMetadataPath',
        'baseRasterPath',
        'baseCleanedRasterPath',
        'sourceCrop',
        'fullSourceWidthPx',
        'fullSourceHeightPx',
        'scale',
        'renderRegion',
        'sampledRegion',
    ]),
    rect: new Set(['xPx', 'yPx', 'widthPx', 'heightPx']),
    prior: new Set([
        'dominantLayout',
        'cutterRatioMedian',
        'clusterDims',
        'agreementStrength',
        'strokeWidthMedianPx',
        'xHeightMedianPx',
        'cutterCorridor',
    ]),
    cluster: new Set(['widthPx', 'heightPx']),
    corridor: new Set(['lowRatio', 'highRatio', 'expectedRatio', 'anchorCount', 'consideredCount']),
    options: new Set([
        'dpi',
        'sourceDpi',
        'sourceHasBilevelLayer',
        'sourceBackgroundDpi',
        'trustedSelectionIncomplete',
        'requestedRenderDpi',
        'renderCrop',
        'binarization',
        'thickness',
        'normalizeIllumination',
        'despeckle',
        'despeckleLevel',
        'outputMode',
        'explicitlyRequestedBw',
        'preferSoftAlphaForeground',
        'resolvedTextToneDiagnostics',
        'ocrMode',
        'ocrPolarityOnly',
        'layout',
        'facingPairGeometry',
        'manualSplit',
        'automaticSplit',
        'manualSkewDegrees',
        'manualContentBoxes',
        'automaticSkewDegrees',
        'automaticContentBoxes',
        'manualZones',
        'cropContent',
        'matchPageSize',
        'pageAlignment',
        'placementOverrides',
        'placementAnchors',
        'sourceCleanupGeometry',
        'margins',
        'dewarp',
        'experimental',
        'rotationDegrees',
        'excluded',
        'skipBlankPages',
        'maxPixels',
        'maxDimensionPx',
    ]),
    normalizedRect: new Set(['xNormalized', 'yNormalized', 'widthNormalized', 'heightNormalized', 'rotationDegrees']),
    normalizedSplit: new Set(['xNormalized', 'rotationDegrees']),
    contentBoxes: new Set(['full', 'left', 'right']),
    automaticSkew: new Set(['full', 'left', 'right']),
    placementOverrides: new Set(['full', 'left', 'right']),
    placementAnchors: new Set(['full', 'left', 'right']),
    manualZones: new Set(['picture', 'fill']),
    pictureZone: new Set(['polygon', 'layer']),
    polygon: new Set(['points', 'rotationDegrees']),
    point: new Set(['x', 'y']),
    normalizedPoint: new Set(['xNormalized', 'yNormalized']),
    anchor: new Set(['yNormalized', 'x']),
    anchorX: new Set(['source', 'targetOffsetPoints', 'landmark']),
    sourceCleanupGeometry: new Set([
        'schemaVersion',
        'rotationDegrees',
        'gridWidthPx',
        'gridHeightPx',
        'leafBoundaries',
        'verticalOwnership',
    ]),
    leafBoundaries: new Set(['leftEndXNormalized', 'rightStartXNormalized', 'certification']),
    ownershipRibbon: new Set(['knots']),
    margins: new Set(['leftMm', 'topMm', 'rightMm', 'bottomMm']),
    dewarp: new Set(['topCurve', 'bottomCurve', 'depth']),
    experimental: new Set(['autoDewarp', 'autoDewarpDepth']),
    textDiagnostics: new Set(['full', 'left', 'right']),
    textDiagnostic: new Set([
        'applied',
        'rule',
        'textLineCount',
        'textInkPixels',
        'pictureFraction',
        'outsideMidtoneFraction',
        'outsideMidtoneLargestComponentFraction',
        'outsideMidtoneLargestComponentWidthFraction',
        'outsideMidtoneLargestComponentHeightFraction',
        'inkAnchor',
        'blackPoint',
        'slope',
    ]),
};

const CHILD_MANIFEST_KINDS: Record<string, Record<string, string>> = {
    manifest: {
        documentCanvas: 'canvas',
        inkCalibrationPages: 'inkCalibrationPage[]',
        documentInkPrior: 'documentInkPrior',
        pages: 'page[]',
    },
    page: {
        options: 'options',
        documentPrior: 'prior',
        detailRenderPlan: 'detail',
        outputs: 'output[]',
    },
    detail: {
        sourceCrop: 'rect',
        renderRegion: 'rect',
        sampledRegion: 'rect',
    },
    prior: {
        clusterDims: 'cluster',
        cutterCorridor: 'corridor',
    },
    options: {
        renderCrop: 'normalizedRect',
        manualSplit: 'normalizedSplit',
        automaticSplit: 'normalizedSplit',
        manualContentBoxes: 'contentBoxes',
        automaticContentBoxes: 'contentBoxes',
        automaticSkewDegrees: 'automaticSkew',
        manualZones: 'manualZones',
        placementOverrides: 'placementOverrides',
        placementAnchors: 'placementAnchors',
        sourceCleanupGeometry: 'sourceCleanupGeometry',
        margins: 'margins',
        dewarp: 'dewarp',
        experimental: 'experimental',
        resolvedTextToneDiagnostics: 'textDiagnostics',
    },
    anchor: {
        x: 'anchorX',
    },
    anchorX: {
        source: 'normalizedPoint',
    },
    sourceCleanupGeometry: {
        leafBoundaries: 'leafBoundaries',
        verticalOwnership: 'ownershipRibbon[]',
    },
    contentBoxes: {
        full: 'normalizedRect',
        left: 'normalizedRect',
        right: 'normalizedRect',
    },
    placementAnchors: {
        full: 'anchor',
        left: 'anchor',
        right: 'anchor',
    },
    manualZones: {
        picture: 'pictureZone[]',
        fill: 'polygon[]',
    },
    pictureZone: {
        polygon: 'polygon',
    },
    polygon: {
        points: 'normalizedPoint[]',
    },
    dewarp: {
        topCurve: 'point[]',
        bottomCurve: 'point[]',
    },
    textDiagnostics: {
        full: 'textDiagnostic',
        left: 'textDiagnostic',
        right: 'textDiagnostic',
    },
};

function childManifestKind(kind: string, key: string): string | null {
    return CHILD_MANIFEST_KINDS[kind]?.[key] ?? null;
}

function sanitizeManifestValue(value: unknown, kind: string): unknown {
    if (!isRecord(value)) {
        return value;
    }
    const allowed = ALLOWED_MANIFEST_FIELDS[kind];
    if (!allowed) {
        return value;
    }
    const result: Record<string, unknown> = {};
    for (const [key, entry] of Object.entries(value)) {
        if (!allowed.has(key)) {
            continue;
        }
        const nextKind = childManifestKind(kind, key);
        if (nextKind === null) {
            result[key] = entry;
        } else if (nextKind.endsWith('[]')) {
            const elementKind = nextKind.slice(0, -2);
            result[key] = Array.isArray(entry) ? entry.map((item) => sanitizeManifestValue(item, elementKind)) : entry;
        } else {
            result[key] = sanitizeManifestValue(entry, nextKind);
        }
    }
    return result;
}

function isNotFound(error: unknown): error is NodeJS.ErrnoException {
    return error instanceof Error && (error as NodeJS.ErrnoException).code === 'ENOENT';
}

function invalidRequest(message: string): NativeScanCleanupError {
    return new NativeScanCleanupError('invalid-request', message);
}

function ioError(message: string): NativeScanCleanupError {
    return new NativeScanCleanupError('io', message);
}

function mapEngineError(error: unknown): Error {
    if (error instanceof NativeScanCleanupError || error instanceof ScanCleanupNativeToolUnavailableError || isAbortError(error)) {
        return error as Error;
    }
    const unprovenDetail = getUnprovenNativeTerminationDetail(error);
    let mapped: Error;
    if (isScanCleanupEngineError(error)) {
        if (error.nativeErrorCode !== undefined) {
            mapped = new NativeScanCleanupError(error.nativeErrorCode, error.message);
        } else if (error.code === 'ENGINE_UNAVAILABLE') {
            mapped = new ScanCleanupNativeToolUnavailableError('evb-scan-cleanup');
        } else if (error.code === 'ENGINE_MEMORY_BOUND') {
            mapped = new NativeScanCleanupError('too-large', error.message);
        } else if (error.code === 'ENGINE_INVALID_REQUEST') {
            mapped = new NativeScanCleanupError('invalid-request', error.message);
        } else {
            mapped = new NativeScanCleanupError('native-failure', error.message);
        }
    } else if (error instanceof ScanCleanupContractError) {
        mapped = new NativeScanCleanupError('invalid-request', error.message);
    } else if (error instanceof InvalidScanCleanupNativeArtifactError) {
        mapped = new NativeScanCleanupError(error.code, error.message);
    } else if (error instanceof Error) {
        mapped = error;
    } else {
        mapped = new NativeScanCleanupError('native-failure', String(error));
    }
    if (unprovenDetail !== undefined && getUnprovenNativeTerminationDetail(mapped) === undefined) {
        markUnprovenNativeTermination(mapped, unprovenDetail);
    }
    return mapped;
}

function isJbig2SelectionPath(filePath: string): boolean {
    return filePath.toLowerCase().endsWith('.jb2e');
}

function backgroundFileOfPath(filePath: string): BackgroundFile {
    const lower = filePath.toLowerCase();
    if (lower.endsWith('.ppm')) {
        return 'ppm';
    }
    if (lower.endsWith('.pgm')) {
        return 'pgm';
    }
    return 'png';
}

function collectManifestInputPaths(manifest: INativeScanCleanupManifestV3): string[] {
    const paths: string[] = [];
    for (const page of manifest.pages) {
        paths.push(page.inputPath);
        if (page.analysisInputPath != null) {
            paths.push(page.analysisInputPath);
        }
        if (page.trustedForegroundMaskPath != null) {
            paths.push(page.trustedForegroundMaskPath);
        }
        if (page.trustedMrcBackgroundPath != null) {
            paths.push(page.trustedMrcBackgroundPath);
        }
        if (page.alternateInputPath != null) {
            paths.push(page.alternateInputPath);
        }
        if (page.detailRenderPlan != null) {
            paths.push(page.detailRenderPlan.baseMetadataPath);
            paths.push(page.detailRenderPlan.baseRasterPath);
            if (page.detailRenderPlan.baseCleanedRasterPath != null) {
                paths.push(page.detailRenderPlan.baseCleanedRasterPath);
            }
        }
    }
    if (manifest.inkCalibrationPages != null) {
        for (const page of manifest.inkCalibrationPages) {
            paths.push(page.trustedForegroundMaskPath);
            paths.push(page.trustedMrcBackgroundPath);
        }
    }
    return paths;
}

function collectManifestDestinationPaths(manifest: INativeScanCleanupManifestV3): string[] {
    const paths: string[] = [];
    for (const page of manifest.pages) {
        paths.push(page.pageMetadataPath);
        if (manifest.operation === 'render') {
            for (const output of page.outputs) {
                paths.push(output.outputPath);
                paths.push(output.metadataPath);
                if (output.bilevelOutputPath != null) {
                    paths.push(output.bilevelOutputPath);
                }
                if (output.backgroundOutputPath != null) {
                    paths.push(output.backgroundOutputPath);
                }
                if (output.foregroundMaskOutputPath != null) {
                    paths.push(output.foregroundMaskOutputPath);
                }
                if (output.foregroundAlphaOutputPath != null) {
                    paths.push(output.foregroundAlphaOutputPath);
                }
                if (output.pictureMaskOutputPath != null) {
                    paths.push(output.pictureMaskOutputPath);
                }
                if (output.tonePreservationAlphaOutputPath != null) {
                    paths.push(output.tonePreservationAlphaOutputPath);
                }
            }
        }
    }
    return paths;
}

async function resolveExistingAncestorPath(candidatePath: string): Promise<string> {
    const absolutePath = isAbsolute(candidatePath) ? candidatePath : resolve(candidatePath);
    const missing: string[] = [];
    let ancestor = absolutePath;
    for (;;) {
        try {
            const canonical = await realpath(ancestor);
            return normalize(missing.length === 0 ? canonical : join(canonical, ...missing));
        } catch {
            const parent = dirname(ancestor);
            if (parent === ancestor) {
                return normalize(absolutePath);
            }
            missing.unshift(basename(ancestor));
            ancestor = parent;
        }
    }
}

async function readExistingFileIdentity(filePath: string): Promise<string | null> {
    try {
        const info = await stat(filePath, { bigint: true });
        if (info.dev === 0n && info.ino === 0n) {
            return null;
        }
        return `${String(info.dev)}:${String(info.ino)}`;
    } catch (error) {
        if (isNotFound(error)) {
            return null;
        }
        throw ioError(`Unable to inspect path ${filePath}: ${getErrorMessage(error)}`);
    }
}

function assertValidManifestPath(candidatePath: unknown, label: string): string {
    if (typeof candidatePath !== 'string' || candidatePath.length === 0) {
        throw invalidRequest(`Manifest ${label} must be a non-empty path`);
    }
    if (Buffer.byteLength(candidatePath, 'utf8') > MAX_MANIFEST_PATH_BYTES) {
        throw invalidRequest(`Manifest ${label} exceeds the ${String(MAX_MANIFEST_PATH_BYTES)}-byte limit`);
    }
    if (!isAbsolute(candidatePath)) {
        throw invalidRequest(`Manifest path must be absolute: ${candidatePath}`);
    }
    return candidatePath;
}

async function assertRequiredRegularFile(filePath: string, pageNumber: number, label: string): Promise<void> {
    let info;
    try {
        info = await stat(filePath);
    } catch (error) {
        throw ioError(`Unable to read page ${String(pageNumber)} ${label} (${filePath}): ${getErrorMessage(error)}`);
    }
    if (!info.isFile()) {
        throw invalidRequest(`Page ${String(pageNumber)} ${label} must be a regular file: ${filePath}`);
    }
}

async function loadAndValidateManifest(
    manifestPath: string,
    allowedPathRoot: string | undefined,
): Promise<{
    manifest: INativeScanCleanupManifestV3;
    inputPaths: string[];
    destinationPaths: string[];
}> {
    let info;
    try {
        info = await stat(manifestPath);
    } catch (error) {
        throw ioError(`Unable to read v3 batch manifest ${manifestPath}: ${getErrorMessage(error)}`);
    }
    if (!info.isFile()) {
        throw invalidRequest(`v3 batch manifest is not a regular file: ${manifestPath}`);
    }
    if (info.size > MAX_MANIFEST_BYTES) {
        throw new NativeScanCleanupError('too-large', `v3 batch manifest exceeds the ${String(MAX_MANIFEST_BYTES)}-byte limit`);
    }
    let rawJson: unknown;
    try {
        rawJson = JSON.parse(await readFile(manifestPath, 'utf8')) as unknown;
    } catch (error) {
        throw invalidRequest(`Invalid v3 batch manifest JSON: ${getErrorMessage(error)}`);
    }
    const sanitized = sanitizeManifestValue(rawJson, 'manifest');
    if (!isRecord(sanitized)) {
        throw invalidRequest('v3 batch manifest must be a JSON object');
    }
    if (sanitized.version !== 3) {
        throw invalidRequest(`Unsupported scan-cleanup manifest version: ${String(sanitized.version)}`);
    }
    if (sanitized.operation !== 'analyze' && sanitized.operation !== 'render') {
        throw invalidRequest(`Unsupported scan-cleanup manifest operation: ${String(sanitized.operation)}`);
    }
    if (sanitized.renderMode !== 'preview' && sanitized.renderMode !== 'final') {
        throw invalidRequest(`Unsupported scan-cleanup manifest renderMode: ${String(sanitized.renderMode)}`);
    }
    if (sanitized.canvasScope !== 'page' && sanitized.canvasScope !== 'document') {
        throw invalidRequest(`Unsupported scan-cleanup manifest canvasScope: ${String(sanitized.canvasScope)}`);
    }
    const analysisPurpose = sanitized.analysisPurpose ?? 'page-plan';
    if (analysisPurpose !== 'classification' && analysisPurpose !== 'page-plan') {
        throw invalidRequest(`Unsupported scan-cleanup manifest analysisPurpose: ${String(analysisPurpose)}`);
    }
    if (!Array.isArray(sanitized.pages) || sanitized.pages.length === 0) {
        throw invalidRequest('Scan-cleanup manifest must contain at least one page');
    }
    if (sanitized.pages.length > MAX_MANIFEST_PAGES_PER_BATCH) {
        throw new NativeScanCleanupError(
            'too-large',
            `Scan-cleanup manifest exceeds the ${String(MAX_MANIFEST_PAGES_PER_BATCH)}-page batch limit`,
        );
    }
    if (sanitized.inkCalibrationPages != null && sanitized.documentInkPrior != null) {
        throw invalidRequest('A scan-cleanup manifest cannot declare both inkCalibrationPages and documentInkPrior');
    }
    let parsedDocumentInkPrior: TNativeScanCleanupDocumentInkPriorV3 | null | undefined;
    if (sanitized.documentInkPrior != null) {
        const parsedPrior = v.safeParse(NATIVE_SCAN_CLEANUP_DOCUMENT_INK_PRIOR_SCHEMA, sanitized.documentInkPrior, { abortEarly: true });
        if (!parsedPrior.success) {
            throw invalidRequest('documentInkPrior values are out of range');
        }
        parsedDocumentInkPrior = parsedPrior.output;
    } else if (sanitized.documentInkPrior === null) {
        parsedDocumentInkPrior = null;
    }
    let validatedInkCalibrationPages: INativeScanCleanupManifestV3['inkCalibrationPages'];
    if (sanitized.inkCalibrationPages != null) {
        if (!Array.isArray(sanitized.inkCalibrationPages) || sanitized.inkCalibrationPages.length > MAX_MANIFEST_PAGES_PER_BATCH) {
            throw invalidRequest('Invalid inkCalibrationPages list in scan-cleanup manifest');
        }
        validatedInkCalibrationPages = sanitized.inkCalibrationPages as NonNullable<INativeScanCleanupManifestV3['inkCalibrationPages']>;
    } else if (sanitized.inkCalibrationPages === null) {
        validatedInkCalibrationPages = null;
    }
    let validatedStagedInputWindow: number | null | undefined;
    if (sanitized.stagedInputWindow != null) {
        if (
            sanitized.operation !== 'analyze' ||
            typeof sanitized.stagedInputWindow !== 'number' ||
            !Number.isSafeInteger(sanitized.stagedInputWindow) ||
            sanitized.stagedInputWindow < 1 ||
            sanitized.stagedInputWindow > MAX_STAGED_INPUT_WINDOW
        ) {
            throw invalidRequest('Invalid stagedInputWindow in scan-cleanup manifest');
        }
        validatedStagedInputWindow = sanitized.stagedInputWindow;
    } else if (sanitized.stagedInputWindow === null) {
        validatedStagedInputWindow = null;
    }

    const manifest: INativeScanCleanupManifestV3 = {
        version: sanitized.version,
        operation: sanitized.operation,
        analysisPurpose,
        renderMode: sanitized.renderMode,
        canvasScope: sanitized.canvasScope,
        pages: sanitized.pages as INativeScanCleanupPageV3[],
        ...(sanitized.documentCanvas !== undefined
            ? { documentCanvas: sanitized.documentCanvas as Exclude<INativeScanCleanupManifestV3['documentCanvas'], undefined> }
            : {}),
        ...(typeof sanitized.hostMemoryBytes === 'number' || sanitized.hostMemoryBytes === null
            ? { hostMemoryBytes: sanitized.hostMemoryBytes }
            : {}),
        ...(validatedStagedInputWindow !== undefined ? { stagedInputWindow: validatedStagedInputWindow } : {}),
        ...(typeof sanitized.stagedInputPeakPixels === 'number' || sanitized.stagedInputPeakPixels === null
            ? { stagedInputPeakPixels: sanitized.stagedInputPeakPixels }
            : {}),
        ...(validatedInkCalibrationPages !== undefined ? { inkCalibrationPages: validatedInkCalibrationPages } : {}),
        ...(parsedDocumentInkPrior !== undefined ? { documentInkPrior: parsedDocumentInkPrior } : {}),
    };

    for (let index = 0; index < manifest.pages.length; index += 1) {
        const page = manifest.pages[index]!;
        if (!isRecord(page) || !isRecord(page.options) || !Array.isArray(page.outputs)) {
            throw invalidRequest(`Manifest page ${String(index + 1)} has an invalid shape`);
        }
        assertValidManifestPath(page.inputPath, `pages[${String(index)}].inputPath`);
        assertValidManifestPath(page.pageMetadataPath, `pages[${String(index)}].pageMetadataPath`);
        if (page.analysisInputPath != null) {
            assertValidManifestPath(page.analysisInputPath, `pages[${String(index)}].analysisInputPath`);
        }
        if (page.trustedForegroundMaskPath != null) {
            assertValidManifestPath(page.trustedForegroundMaskPath, `pages[${String(index)}].trustedForegroundMaskPath`);
        }
        if (page.trustedMrcBackgroundPath != null) {
            assertValidManifestPath(page.trustedMrcBackgroundPath, `pages[${String(index)}].trustedMrcBackgroundPath`);
        }
        if (page.alternateInputPath != null) {
            assertValidManifestPath(page.alternateInputPath, `pages[${String(index)}].alternateInputPath`);
        }
        if (page.detailRenderPlan != null) {
            assertValidManifestPath(page.detailRenderPlan.baseMetadataPath, `pages[${String(index)}].detailRenderPlan.baseMetadataPath`);
            assertValidManifestPath(page.detailRenderPlan.baseRasterPath, `pages[${String(index)}].detailRenderPlan.baseRasterPath`);
            if (page.detailRenderPlan.baseCleanedRasterPath != null) {
                assertValidManifestPath(
                    page.detailRenderPlan.baseCleanedRasterPath,
                    `pages[${String(index)}].detailRenderPlan.baseCleanedRasterPath`,
                );
            }
        }
        if (manifest.operation === 'render') {
            if (page.outputs.length === 0) {
                throw invalidRequest(`Render manifest page ${String(index + 1)} declares no outputs`);
            }
            for (let outputIndex = 0; outputIndex < page.outputs.length; outputIndex += 1) {
                const output = page.outputs[outputIndex]!;
                assertValidManifestPath(output.outputPath, `pages[${String(index)}].outputs[${String(outputIndex)}].outputPath`);
                assertValidManifestPath(output.metadataPath, `pages[${String(index)}].outputs[${String(outputIndex)}].metadataPath`);
                for (const [field, value] of [
                    ['bilevelOutputPath', output.bilevelOutputPath],
                    ['backgroundOutputPath', output.backgroundOutputPath],
                    ['foregroundMaskOutputPath', output.foregroundMaskOutputPath],
                    ['foregroundAlphaOutputPath', output.foregroundAlphaOutputPath],
                    ['pictureMaskOutputPath', output.pictureMaskOutputPath],
                    ['tonePreservationAlphaOutputPath', output.tonePreservationAlphaOutputPath],
                ] as const) {
                    if (value != null) {
                        assertValidManifestPath(value, `pages[${String(index)}].outputs[${String(outputIndex)}].${field}`);
                    }
                }
            }
        }
    }

    if (manifest.inkCalibrationPages != null) {
        for (let index = 0; index < manifest.inkCalibrationPages.length; index += 1) {
            const calPage = manifest.inkCalibrationPages[index]!;
            assertValidManifestPath(calPage.trustedForegroundMaskPath, `inkCalibrationPages[${String(index)}].trustedForegroundMaskPath`);
            assertValidManifestPath(calPage.trustedMrcBackgroundPath, `inkCalibrationPages[${String(index)}].trustedMrcBackgroundPath`);
        }
    }

    const inputPaths = collectManifestInputPaths(manifest);
    const destinationPaths = collectManifestDestinationPaths(manifest);

    if (allowedPathRoot !== undefined) {
        try {
            const canonicalRoot = canonicalizeScanCleanupAllowedRoot(allowedPathRoot);
            const pathCache = createScanCleanupPathResolutionCache(canonicalRoot);
            for (const candidate of inputPaths) {
                assertScanCleanupPathWithinCanonicalRoot(candidate, canonicalRoot, `manifest input path (${candidate})`, pathCache);
            }
            for (const candidate of destinationPaths) {
                assertScanCleanupPathWithinCanonicalRoot(candidate, canonicalRoot, `manifest destination path (${candidate})`, pathCache);
            }
        } catch (error) {
            throw invalidRequest(getErrorMessage(error));
        }
    }

    // Preflight alias & regular-file checks (matching staged_input.rs::preflight_paths).
    const resolvedInputs = new Set<string>();
    const inputIdentities = new Set<string>();
    for (const inputPath of inputPaths) {
        resolvedInputs.add(await resolveExistingAncestorPath(inputPath));
        const identity = await readExistingFileIdentity(inputPath);
        if (identity !== null) {
            inputIdentities.add(identity);
        }
    }

    const resolvedDestinations = new Set<string>();
    const destinationIdentities = new Set<string>();
    for (const destPath of destinationPaths) {
        const resolvedDest = await resolveExistingAncestorPath(destPath);
        const destIdentity = await readExistingFileIdentity(destPath);
        if (resolvedInputs.has(resolvedDest) || (destIdentity !== null && inputIdentities.has(destIdentity))) {
            throw invalidRequest(`Output destination aliases an input file: ${destPath}`);
        }
        try {
            const stats = await lstat(destPath);
            if (!stats.isFile() && !stats.isDirectory()) {
                throw invalidRequest(`Output destination must be a regular file or directory: ${destPath}`);
            }
        } catch (error) {
            if (!isNotFound(error)) {
                if (error instanceof NativeScanCleanupError) {
                    throw error;
                }
                throw ioError(`Unable to inspect output destination ${destPath}: ${getErrorMessage(error)}`);
            }
        }
        if (resolvedDestinations.has(resolvedDest) || (destIdentity !== null && destinationIdentities.has(destIdentity))) {
            throw invalidRequest(`Output destinations must refer to different files: ${destPath}`);
        }
        resolvedDestinations.add(resolvedDest);
        if (destIdentity !== null) {
            destinationIdentities.add(destIdentity);
        }
    }

    if (manifest.operation === 'render' || manifest.stagedInputWindow == null) {
        for (const page of manifest.pages) {
            await assertRequiredRegularFile(page.inputPath, page.sourcePageIndex + 1, 'inputPath');
        }
    }
    if (manifest.operation === 'render' && manifest.inkCalibrationPages != null) {
        for (const calPage of manifest.inkCalibrationPages) {
            await assertRequiredRegularFile(
                calPage.trustedForegroundMaskPath,
                calPage.sourcePageIndex + 1,
                'inkCalibrationPages.trustedForegroundMaskPath',
            );
            await assertRequiredRegularFile(
                calPage.trustedMrcBackgroundPath,
                calPage.sourcePageIndex + 1,
                'inkCalibrationPages.trustedMrcBackgroundPath',
            );
        }
    }

    return { manifest, inputPaths, destinationPaths };
}

function buildPageProgressMetadataFields(metadata: INativeScanCleanupPageArtifactMetadataV3): Partial<TNativeScanCleanupProgressV3> {
    const fields: Partial<TNativeScanCleanupProgressV3> = {
        classification: metadata.layoutClassification,
        confidence: metadata.layoutConfidence,
        tier1Verdict: metadata.tier1Verdict,
        reconciled: metadata.reconciled,
        clusterAgreement: metadata.clusterAgreement,
    };
    if (metadata.layoutClassification === 'two-page-spread' && metadata.cutterXPx !== null) {
        fields.cutterXPx = metadata.cutterXPx;
    }
    if (metadata.documentPrior !== undefined && metadata.documentPrior !== null) {
        fields.documentPrior = {
            dominantLayout: metadata.documentPrior.dominantLayout,
            cutterRatioMedian: metadata.documentPrior.cutterRatioMedian ?? null,
            clusterDims: metadata.documentPrior.clusterDims,
            agreementStrength: metadata.documentPrior.agreementStrength,
            ...(metadata.documentPrior.strokeWidthMedianPx == null
                ? {}
                : { strokeWidthMedianPx: metadata.documentPrior.strokeWidthMedianPx }),
            ...(metadata.documentPrior.xHeightMedianPx == null ? {} : { xHeightMedianPx: metadata.documentPrior.xHeightMedianPx }),
            ...(metadata.documentPrior.cutterCorridor == null ? {} : { cutterCorridor: metadata.documentPrior.cutterCorridor }),
        };
    }
    if (metadata.textAxis !== undefined && metadata.textAxis !== null) {
        fields.textAxis = metadata.textAxis;
    }
    if (
        metadata.recommendedOutputMode !== undefined &&
        metadata.recommendedOutputMode !== null &&
        metadata.recommendedOutputMode !== 'auto'
    ) {
        fields.recommendedOutputMode = metadata.recommendedOutputMode;
    }
    if (metadata.recommendedOutputModeConfidence !== undefined && metadata.recommendedOutputModeConfidence !== null) {
        fields.recommendedOutputModeConfidence = metadata.recommendedOutputModeConfidence;
    }
    if (metadata.recommendedOutputModeReason !== undefined && metadata.recommendedOutputModeReason !== null) {
        fields.recommendedOutputModeReason = metadata.recommendedOutputModeReason;
    }
    if (metadata.softAlphaForegroundRecommendation !== undefined && metadata.softAlphaForegroundRecommendation !== null) {
        fields.softAlphaForegroundRecommendation = metadata.softAlphaForegroundRecommendation;
    }
    if (metadata.outputModeDiagnostics !== undefined && metadata.outputModeDiagnostics !== null) {
        fields.outputModeDiagnostics = metadata.outputModeDiagnostics;
    }
    return fields;
}

class SerializedProgressEmitter {
    private tail: Promise<void> = Promise.resolve();
    private failure: Error | null = null;
    private readonly onProgress: (progress: TNativeScanCleanupProgressV3) => void | Promise<void>;
    private readonly onError: (error: Error) => void;

    constructor(onProgress: (progress: TNativeScanCleanupProgressV3) => void | Promise<void>, onError: (error: Error) => void) {
        this.onProgress = onProgress;
        this.onError = onError;
    }

    enqueue(progress: TNativeScanCleanupProgressV3): Promise<void> {
        if (this.failure !== null) {
            return Promise.reject(this.failure);
        }
        const next = this.tail.then(async () => {
            if (this.failure !== null) {
                throw this.failure;
            }
            try {
                await this.onProgress(progress);
            } catch (error) {
                const err = error instanceof Error ? error : new Error(String(error));
                if (this.failure === null) {
                    this.failure = err;
                    this.onError(err);
                }
                throw err;
            }
        });
        this.tail = next.catch(() => undefined);
        return next;
    }

    async flush(): Promise<void> {
        await this.tail;
        if (this.failure !== null) {
            throw this.failure;
        }
    }

    getFailure(): Error | null {
        return this.failure;
    }
}

async function sleepAbortable(ms: number, signal: AbortSignal): Promise<void> {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    await new Promise<void>((resolveSleep, rejectSleep) => {
        const onAbort = () => {
            clearTimeout(timer);
            rejectSleep(abortErrorFromSignal(signal));
        };
        const timer = setTimeout(() => {
            signal.removeEventListener('abort', onAbort);
            resolveSleep();
        }, ms);
        timer.unref?.();
        signal.addEventListener('abort', onAbort, { once: true });
    });
}

async function waitForStagedPageInput(inputPath: string, pageNumber: number, signal: AbortSignal): Promise<void> {
    const deadline = performance.now() + STAGED_INPUT_WAIT_TIMEOUT_MS;
    for (;;) {
        if (signal.aborted) {
            throw abortErrorFromSignal(signal);
        }
        try {
            const info = await stat(inputPath);
            if (info.isFile()) {
                return;
            }
            throw invalidRequest(`Page ${String(pageNumber)} inputPath must be a regular file`);
        } catch (error) {
            if (!isNotFound(error)) {
                if (error instanceof NativeScanCleanupError) {
                    throw error;
                }
                throw ioError(`Unable to read staged scan-cleanup page ${String(pageNumber)} input: ${getErrorMessage(error)}`);
            }
        }
        if (performance.now() >= deadline) {
            throw ioError(
                `Staged scan-cleanup page ${String(pageNumber)} input was not published within ${String(Math.round(STAGED_INPUT_WAIT_TIMEOUT_MS / 1_000))}s`,
            );
        }
        await sleepAbortable(STAGED_INPUT_POLL_INTERVAL_MS, signal);
    }
}

async function runPoolWithDynamicLimit<TItem, TResult>(
    items: readonly TItem[],
    getLimit: () => number,
    signal: AbortSignal,
    worker: (item: TItem, index: number, workerSignal: AbortSignal) => Promise<TResult>,
): Promise<TResult[]> {
    if (items.length === 0) {
        return [];
    }
    const results = new Array<TResult>(items.length);
    const poolAbort = new AbortController();
    const onCallerAbort = () => {
        poolAbort.abort(signal.reason);
    };
    if (signal.aborted) {
        poolAbort.abort(signal.reason);
    } else {
        signal.addEventListener('abort', onCallerAbort, { once: true });
    }

    let nextIndex = 0;
    let activeCount = 0;
    let firstError: unknown = null;
    let hasError = false;
    let unprovenError: unknown = null;

    const recordError = (error: unknown) => {
        if (getUnprovenNativeTerminationDetail(error) !== undefined && unprovenError === null) {
            unprovenError = error;
        }
        if (!hasError) {
            hasError = true;
            firstError = error;
            poolAbort.abort(error);
        }
    };

    try {
        await new Promise<void>((resolveAll) => {
            const schedule = () => {
                if (activeCount === 0 && (hasError || poolAbort.signal.aborted || nextIndex >= items.length)) {
                    resolveAll();
                    return;
                }
                while (!hasError && !poolAbort.signal.aborted && nextIndex < items.length) {
                    const currentLimit = Math.max(1, Math.min(Math.floor(getLimit()) || 1, items.length));
                    if (activeCount >= currentLimit) {
                        break;
                    }
                    const currentIndex = nextIndex;
                    nextIndex += 1;
                    activeCount += 1;
                    void worker(items[currentIndex]!, currentIndex, poolAbort.signal)
                        .then(
                            (value) => {
                                results[currentIndex] = value;
                            },
                            (error: unknown) => {
                                recordError(error);
                            },
                        )
                        .finally(() => {
                            activeCount -= 1;
                            schedule();
                        });
                }
            };
            schedule();
        });
    } finally {
        signal.removeEventListener('abort', onCallerAbort);
    }

    if (unprovenError !== null) {
        throw unprovenError;
    }
    if (hasError) {
        throw firstError;
    }
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    return results;
}

function pageNeedsInkSample(page: INativeScanCleanupPageV3): boolean {
    if (page.trustedForegroundMaskPath == null || page.trustedMrcBackgroundPath == null) {
        return false;
    }
    return isScanCleanupInkSampleEligible({
        outputMode: page.options.outputMode ?? 'auto',
        sourceHasBilevelLayer: page.options.sourceHasBilevelLayer === true,
        thickness: page.options.thickness ?? 0,
    });
}

function inkSampleCacheKey(sourcePageIndex: number, maskPath: string, bgPath: string): string {
    return JSON.stringify([sourcePageIndex, maskPath, bgPath]);
}

function parseSampleInkDetails(detailsJson: string): DocumentInkSample | null {
    let parsed: unknown;
    try {
        parsed = JSON.parse(detailsJson) as unknown;
    } catch {
        throw new NativeScanCleanupError('native-failure', 'Scan-cleanup WASM ink sample details are not valid JSON');
    }
    if (!isRecord(parsed) || !('sample' in parsed)) {
        throw new NativeScanCleanupError('native-failure', 'Scan-cleanup WASM ink sample details missing sample field');
    }
    return (parsed.sample ?? null) as DocumentInkSample | null;
}

function parseReduceInkPriorDetails(detailsJson: string): TNativeScanCleanupDocumentInkPriorV3 {
    let parsed: unknown;
    try {
        parsed = JSON.parse(detailsJson) as unknown;
    } catch {
        throw new NativeScanCleanupError('native-failure', 'Scan-cleanup WASM ink prior details are not valid JSON');
    }
    if (!isRecord(parsed)) {
        throw new NativeScanCleanupError('native-failure', 'Scan-cleanup WASM ink prior details must be an object');
    }
    const validated = v.safeParse(NATIVE_SCAN_CLEANUP_DOCUMENT_INK_PRIOR_SCHEMA, parsed.documentInkPrior, { abortEarly: true });
    if (!validated.success) {
        throw new NativeScanCleanupError('native-failure', 'Scan-cleanup WASM returned an invalid documentInkPrior');
    }
    return validated.output;
}

async function runSampleInkCall(
    input: {
        sourcePageIndex: number;
        outputMode: CleanupOptions['outputMode'];
        sourceHasBilevelLayer: boolean;
        thickness: number;
        maxPixels: number;
        maxDimensionPx: number;
        trustedForegroundMaskPath: string;
        trustedMrcBackgroundPath: string;
    },
    brokerRun: IJobBrokerRunContext,
    cpuTokens: number,
    signal: AbortSignal,
): Promise<DocumentInkSample | null> {
    const trustedForegroundJbig2 = isJbig2SelectionPath(input.trustedForegroundMaskPath);
    const payload: WasmSampleInkRequestV3 = {
        sourcePageIndex: input.sourcePageIndex,
        outputMode: input.outputMode ?? 'bw',
        sourceHasBilevelLayer: input.sourceHasBilevelLayer,
        thickness: input.thickness,
        maxPixels: input.maxPixels,
        maxDimensionPx: input.maxDimensionPx,
        ...(trustedForegroundJbig2 ? { trustedForegroundJbig2: true } : {}),
    };
    const result = await runScanCleanupEngineCall(
        {
            operation: 'sample-ink',
            planesMode: 'raw',
            requestJson: JSON.stringify(payload),
            attachments: [
                { role: 'trusted-foreground-selection', path: input.trustedForegroundMaskPath },
                { role: 'trusted-mrc-background', path: input.trustedMrcBackgroundPath },
            ],
            memoryHint: { pixelCount: 0, layeredFinalOutput: false },
        },
        {
            brokerRun,
            cpuTokens,
            exclusivePage: false,
            signal,
        },
    );
    return parseSampleInkDetails(result.detailsJson);
}

async function runReduceInkPriorCall(
    samples: Array<DocumentInkSample | null>,
    brokerRun: IJobBrokerRunContext,
    signal: AbortSignal,
): Promise<TNativeScanCleanupDocumentInkPriorV3> {
    const payload: WasmReduceInkPriorRequestV3 = { samples };
    const result = await runScanCleanupEngineCall(
        {
            operation: 'reduce-ink-prior',
            planesMode: 'raw',
            requestJson: JSON.stringify(payload),
        },
        {
            brokerRun,
            cpuTokens: 1,
            exclusivePage: false,
            signal,
        },
    );
    return parseReduceInkPriorDetails(result.detailsJson);
}

function buildInkConsistencies(
    samples: ReadonlyArray<DocumentInkSample | null>,
    prior: TNativeScanCleanupDocumentInkPriorV3,
): Array<WasmRenderInkConsistencyV3 | undefined> {
    if (prior.status !== 'calibrated') {
        return samples.map(() => undefined);
    }
    return samples.map((sample) =>
        sample === null
            ? undefined
            : {
                  documentInkPrior: prior,
                  sourceSample: sample,
              },
    );
}

async function resolveManifestInkCalibration(
    manifest: INativeScanCleanupManifestV3,
    brokerRun: IJobBrokerRunContext,
    getConcurrency: () => number,
    signal: AbortSignal,
): Promise<{
    pageInkConsistencies: Array<WasmRenderInkConsistencyV3 | undefined>;
    resolvedDocumentInkPrior?: TNativeScanCleanupDocumentInkPriorV3;
}> {
    const pages = manifest.pages;
    const anyNeedsSample = pages.some(pageNeedsInkSample);

    // Branch (a): manifest carries a given documentInkPrior from a prior chunk or checkpoint.
    if (manifest.documentInkPrior != null) {
        const givenPrior = manifest.documentInkPrior;
        if (givenPrior.status !== 'calibrated' || !anyNeedsSample) {
            return {
                pageInkConsistencies: pages.map(() => undefined),
                resolvedDocumentInkPrior: givenPrior,
            };
        }
        const samples = await runPoolWithDynamicLimit(pages, getConcurrency, signal, async (page, _index, laneSignal) => {
            if (!pageNeedsInkSample(page)) {
                return null;
            }
            return runSampleInkCall(
                {
                    sourcePageIndex: page.sourcePageIndex,
                    outputMode: page.options.outputMode ?? 'auto',
                    sourceHasBilevelLayer: page.options.sourceHasBilevelLayer === true,
                    thickness: page.options.thickness ?? 0,
                    maxPixels: page.options.maxPixels ?? DEFAULT_MAX_PIXELS,
                    maxDimensionPx: page.options.maxDimensionPx ?? DEFAULT_MAX_DIMENSION_PX,
                    trustedForegroundMaskPath: page.trustedForegroundMaskPath!,
                    trustedMrcBackgroundPath: page.trustedMrcBackgroundPath!,
                },
                brokerRun,
                1,
                laneSignal,
            );
        });
        return {
            pageInkConsistencies: buildInkConsistencies(samples, givenPrior),
            resolvedDocumentInkPrior: givenPrior,
        };
    }

    // Branch (b): manifest supplies inkCalibrationPages covering the full batch.
    if (manifest.inkCalibrationPages != null) {
        const calPages = manifest.inkCalibrationPages;
        const calSamples = await runPoolWithDynamicLimit(calPages, getConcurrency, signal, (calPage, _index, laneSignal) =>
            runSampleInkCall(
                {
                    sourcePageIndex: calPage.sourcePageIndex,
                    outputMode: 'bw',
                    sourceHasBilevelLayer: true,
                    thickness: 0,
                    maxPixels: calPage.maxPixels ?? DEFAULT_MAX_PIXELS,
                    maxDimensionPx: calPage.maxDimensionPx ?? DEFAULT_MAX_DIMENSION_PX,
                    trustedForegroundMaskPath: calPage.trustedForegroundMaskPath,
                    trustedMrcBackgroundPath: calPage.trustedMrcBackgroundPath,
                },
                brokerRun,
                1,
                laneSignal,
            ),
        );
        const reducedPrior = await runReduceInkPriorCall(calSamples, brokerRun, signal);
        if (reducedPrior.status !== 'calibrated' || !anyNeedsSample) {
            return {
                pageInkConsistencies: pages.map(() => undefined),
                resolvedDocumentInkPrior: reducedPrior,
            };
        }
        const cachedSamples = new Map<string, DocumentInkSample | null>();
        for (let index = 0; index < calPages.length; index += 1) {
            const calPage = calPages[index]!;
            cachedSamples.set(
                inkSampleCacheKey(calPage.sourcePageIndex, calPage.trustedForegroundMaskPath, calPage.trustedMrcBackgroundPath),
                calSamples[index] ?? null,
            );
        }
        const samples = await runPoolWithDynamicLimit(pages, getConcurrency, signal, async (page, _index, laneSignal) => {
            if (!pageNeedsInkSample(page)) {
                return null;
            }
            const key = inkSampleCacheKey(page.sourcePageIndex, page.trustedForegroundMaskPath!, page.trustedMrcBackgroundPath!);
            if (cachedSamples.has(key)) {
                return cachedSamples.get(key) ?? null;
            }
            return runSampleInkCall(
                {
                    sourcePageIndex: page.sourcePageIndex,
                    outputMode: page.options.outputMode ?? 'auto',
                    sourceHasBilevelLayer: page.options.sourceHasBilevelLayer === true,
                    thickness: page.options.thickness ?? 0,
                    maxPixels: page.options.maxPixels ?? DEFAULT_MAX_PIXELS,
                    maxDimensionPx: page.options.maxDimensionPx ?? DEFAULT_MAX_DIMENSION_PX,
                    trustedForegroundMaskPath: page.trustedForegroundMaskPath!,
                    trustedMrcBackgroundPath: page.trustedMrcBackgroundPath!,
                },
                brokerRun,
                1,
                laneSignal,
            );
        });
        return {
            pageInkConsistencies: buildInkConsistencies(samples, reducedPrior),
            resolvedDocumentInkPrior: reducedPrior,
        };
    }

    // Branch (c): monolithic batch; derive prior across eligible pages in this manifest.
    if (!anyNeedsSample) {
        return {
            pageInkConsistencies: pages.map(() => undefined),
        };
    }
    const samples = await runPoolWithDynamicLimit(pages, getConcurrency, signal, async (page, _index, laneSignal) => {
        if (!pageNeedsInkSample(page)) {
            return null;
        }
        return runSampleInkCall(
            {
                sourcePageIndex: page.sourcePageIndex,
                outputMode: page.options.outputMode ?? 'auto',
                sourceHasBilevelLayer: page.options.sourceHasBilevelLayer === true,
                thickness: page.options.thickness ?? 0,
                maxPixels: page.options.maxPixels ?? DEFAULT_MAX_PIXELS,
                maxDimensionPx: page.options.maxDimensionPx ?? DEFAULT_MAX_DIMENSION_PX,
                trustedForegroundMaskPath: page.trustedForegroundMaskPath!,
                trustedMrcBackgroundPath: page.trustedMrcBackgroundPath!,
            },
            brokerRun,
            getConcurrency(),
            laneSignal,
        );
    });
    const reducedPrior = await runReduceInkPriorCall(samples, brokerRun, signal);
    return {
        pageInkConsistencies: buildInkConsistencies(samples, reducedPrior),
    };
}

function buildRenderOutputPlanes(page: INativeScanCleanupPageV3): OutputPlanes[] {
    return page.outputs.map((output) => ({
        ...(output.allowPdfPlacement === true ? { allowPdfPlacement: true } : {}),
        bilevel: output.bilevelOutputPath != null,
        ...(output.backgroundOutputPath != null ? { background: backgroundFileOfPath(output.backgroundOutputPath) } : {}),
        foregroundMask: output.foregroundMaskOutputPath != null,
        foregroundAlpha: output.foregroundAlphaOutputPath != null,
        pictureMask: output.pictureMaskOutputPath != null,
        tonePreservationAlpha: output.tonePreservationAlphaOutputPath != null,
    }));
}

function extractDetailGeometry(detailPlan: NonNullable<INativeScanCleanupPageV3['detailRenderPlan']>): DetailRenderGeometry {
    return {
        sourceCrop: detailPlan.sourceCrop,
        fullSourceWidthPx: detailPlan.fullSourceWidthPx,
        fullSourceHeightPx: detailPlan.fullSourceHeightPx,
        scale: detailPlan.scale,
        renderRegion: detailPlan.renderRegion,
        sampledRegion: detailPlan.sampledRegion,
    };
}

function canPageProduceLayeredFinal(manifest: INativeScanCleanupManifestV3, page: INativeScanCleanupPageV3): boolean {
    if (manifest.operation !== 'render' || manifest.renderMode !== 'final') {
        return false;
    }
    const outputPlanes = buildRenderOutputPlanes(page);
    const effectiveOutputMode = page.options.outputMode ?? 'auto';
    return (
        outputPlanes.length > 0 &&
        outputPlanes.every((entry) => entry.background != null && entry.foregroundMask === true) &&
        (effectiveOutputMode === 'mixed' || effectiveOutputMode === 'auto')
    );
}

/**
 * Estimates peak per-page Wasm resident memory for a manifest by probing
 * present raster headers and falling back to declared staged peak pixels or
 * document canvas dimensions (mirroring `native/scan-cleanup/src/engine/resource_planning.rs`).
 */
export async function estimateScanCleanupManifestPerPageResidentBytes(
    manifest: INativeScanCleanupManifestV3,
    signal?: AbortSignal,
): Promise<number> {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
    let peakPageBytes = 0;
    let anyLayeredFinal = false;
    const canvasPixels =
        manifest.documentCanvas != null ? Math.max(0, manifest.documentCanvas.widthPx * manifest.documentCanvas.heightPx) : 0;
    const declaredPeakPixels =
        manifest.stagedInputPeakPixels != null && Number.isFinite(manifest.stagedInputPeakPixels)
            ? Math.max(0, manifest.stagedInputPeakPixels)
            : 0;

    for (const page of manifest.pages) {
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const layeredFinalOutput = canPageProduceLayeredFinal(manifest, page);
        anyLayeredFinal ||= layeredFinalOutput;
        const probedPrimaryPixels = await probeScanCleanupRasterPixelCount(page.inputPath);
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const primaryPixels =
            probedPrimaryPixels !== null ? Math.max(probedPrimaryPixels, declaredPeakPixels) : Math.max(declaredPeakPixels, canvasPixels);
        let auxiliaryPixels = 0;
        if (page.analysisInputPath != null && page.analysisInputPath !== page.inputPath) {
            auxiliaryPixels += (await probeScanCleanupRasterPixelCount(page.analysisInputPath)) ?? 0;
            if (signal?.aborted) {
                throw abortErrorFromSignal(signal);
            }
        }
        const pageBytes = estimateScanCleanupEnginePageResidentBytes({
            pixelCount: primaryPixels,
            auxiliaryPixelCount: auxiliaryPixels,
            layeredFinalOutput,
        });
        if (pageBytes > peakPageBytes) {
            peakPageBytes = pageBytes;
        }
    }

    if (declaredPeakPixels > 0) {
        const declaredBytes = estimateScanCleanupEnginePageResidentBytes({
            pixelCount: declaredPeakPixels,
            layeredFinalOutput: anyLayeredFinal,
        });
        if (declaredBytes > peakPageBytes) {
            peakPageBytes = declaredBytes;
        }
    }
    return peakPageBytes;
}

/**
 * Computes the maximum concurrent in-flight Wasm page calls for a manifest,
 * bounded by BOTH `cpuTokens` AND the enclosing broker lease's memory budget
 * (minus any overlapping producer reservation) divided by the estimated
 * per-page Wasm resident cost (always >= 1).
 */
export async function resolveScanCleanupManifestMaxInFlight(
    manifest: INativeScanCleanupManifestV3,
    input: {
        cpuTokens: number;
        leaseResidentBytes: number;
        perPageResidentBytes?: number;
        reservedProducerResidentBytes?: number;
        signal?: AbortSignal;
    },
): Promise<number> {
    if (manifest.pages.length <= 1) {
        return 1;
    }
    const perPageResidentBytes =
        input.perPageResidentBytes ?? (await estimateScanCleanupManifestPerPageResidentBytes(manifest, input.signal));
    const memoryBounded = resolveScanCleanupEngineMemoryBoundedConcurrency({
        cpuTokens: input.cpuTokens,
        leaseResidentBytes: input.leaseResidentBytes,
        perPageResidentBytes,
        ...(input.reservedProducerResidentBytes === undefined ? {} : { reservedResidentBytes: input.reservedProducerResidentBytes }),
    });
    return Math.max(1, Math.min(manifest.pages.length, memoryBounded));
}

async function executeRenderManifest(
    manifest: INativeScanCleanupManifestV3,
    publication: ScanCleanupEnginePublicationTransaction,
    brokerRun: IJobBrokerRunContext,
    getPageConcurrency: () => number,
    getExclusiveCpuTokens: () => number,
    allowThreadedInSingleFlightBand: boolean,
    stableSingleFlightCpuTokens: number,
    reservedProducerResidentBytes: number,
    emitter: SerializedProgressEmitter,
    signal: AbortSignal,
    onEngineResult: (result: IScanCleanupEngineResult) => void,
): Promise<TNativeScanCleanupDocumentInkPriorV3 | undefined> {
    const totalPages = manifest.pages.length;
    await emitter.enqueue({
        stage: 'started',
        completedPages: 0,
        totalPages,
    });

    const { pageInkConsistencies, resolvedDocumentInkPrior } = await resolveManifestInkCalibration(
        manifest,
        brokerRun,
        getPageConcurrency,
        signal,
    );

    const standaloneSinglePageManifest = totalPages === 1 && reservedProducerResidentBytes === 0;
    const useSingleFlightThreadedBand =
        !standaloneSinglePageManifest && (totalPages === 1 || allowThreadedInSingleFlightBand) && stableSingleFlightCpuTokens >= 2;
    let admittedEnginePages = 0;
    let completedPages = 0;

    await runPoolWithDynamicLimit(manifest.pages, getPageConcurrency, signal, async (page, index, laneSignal) => {
        const pageNumber = requirePageNumber(index + 1);
        await emitter.enqueue({
            stage: 'page-started',
            completedPages,
            totalPages,
            pageNumber,
        });

        const outputPlanes = buildRenderOutputPlanes(page);
        const analysisIsInput = page.analysisInputPath != null && page.analysisInputPath === page.inputPath;
        const trustedForegroundJbig2 = page.trustedForegroundMaskPath != null && isJbig2SelectionPath(page.trustedForegroundMaskPath);

        const attachments: IScanCleanupEngineAttachment[] = [{ role: 'input', path: page.inputPath }];
        if (page.analysisInputPath != null && !analysisIsInput) {
            attachments.push({ role: 'analysis', path: page.analysisInputPath });
        }
        if (page.trustedForegroundMaskPath != null) {
            attachments.push({ role: 'trusted-foreground-selection', path: page.trustedForegroundMaskPath });
        }
        if (page.trustedMrcBackgroundPath != null) {
            attachments.push({ role: 'trusted-mrc-background', path: page.trustedMrcBackgroundPath });
        }
        if (page.detailRenderPlan != null) {
            attachments.push({ role: 'detail-base-metadata', path: page.detailRenderPlan.baseMetadataPath });
            attachments.push({ role: 'detail-base-source', path: page.detailRenderPlan.baseRasterPath });
            if (page.detailRenderPlan.baseCleanedRasterPath != null) {
                attachments.push({ role: 'detail-base-cleaned', path: page.detailRenderPlan.baseCleanedRasterPath });
            }
        }

        const destinations: IScanCleanupEngineOutputDestination[] = [];
        const destinationByStagedPath = new Map<string, string>();
        const allocatedStagedPaths: string[] = [];
        const addDestination = (
            outputIndex: number,
            role: IScanCleanupEngineOutputDestination['role'],
            finalPath: string,
            encoding: IScanCleanupEngineOutputDestination['encoding'],
        ) => {
            const stagedPath = publication.allocateStagedPath(finalPath);
            allocatedStagedPaths.push(stagedPath);
            destinationByStagedPath.set(stagedPath, finalPath);
            destinations.push({
                outputIndex,
                role,
                path: stagedPath,
                encoding,
            });
        };

        for (let outputIndex = 0; outputIndex < page.outputs.length; outputIndex += 1) {
            const output = page.outputs[outputIndex]!;
            addDestination(outputIndex, 'composite', output.outputPath, 'png');
            if (output.bilevelOutputPath != null) {
                addDestination(outputIndex, 'bilevel', output.bilevelOutputPath, 'pbm');
            }
            if (output.backgroundOutputPath != null) {
                addDestination(outputIndex, 'background', output.backgroundOutputPath, backgroundFileOfPath(output.backgroundOutputPath));
            }
            if (output.foregroundMaskOutputPath != null) {
                addDestination(outputIndex, 'foreground-mask', output.foregroundMaskOutputPath, 'pbm');
            }
            if (output.foregroundAlphaOutputPath != null) {
                addDestination(outputIndex, 'foreground-alpha', output.foregroundAlphaOutputPath, 'pgm');
            }
            if (output.pictureMaskOutputPath != null) {
                addDestination(outputIndex, 'picture-mask', output.pictureMaskOutputPath, 'pbm');
            }
            if (output.tonePreservationAlphaOutputPath != null) {
                addDestination(outputIndex, 'tone-preservation-alpha', output.tonePreservationAlphaOutputPath, 'png');
            }
        }

        const pageInkConsistency = pageInkConsistencies[index];
        const renderRequest: WasmRenderPageRequestV2 = {
            options: page.options,
            sourcePageIndex: page.sourcePageIndex,
            canvasScope: manifest.canvasScope,
            renderMode: manifest.renderMode,
            ...(page.analysisInputPath != null && page.analysisDpi != null ? { analysisDpi: page.analysisDpi } : {}),
            ...(analysisIsInput ? { analysisIsInput: true } : {}),
            ...(page.documentPrior != null ? { documentPrior: page.documentPrior } : {}),
            ...(manifest.documentCanvas != null ? { documentCanvas: manifest.documentCanvas } : {}),
            ...(trustedForegroundJbig2 ? { trustedForegroundJbig2: true } : {}),
            ...(page.detailRenderPlan != null ? { detailRenderPlan: extractDetailGeometry(page.detailRenderPlan) } : {}),
            ...(page.pdfPage != null ? { pdfPage: page.pdfPage } : {}),
            outputs: outputPlanes,
            ...(pageInkConsistency !== undefined ? { inkConsistency: pageInkConsistency } : {}),
        };

        const canProduceLayeredFinal = canPageProduceLayeredFinal(manifest, page);

        let engineResult: IScanCleanupEngineResult;
        try {
            engineResult = await runScanCleanupEngineCall(
                {
                    operation: 'render-page',
                    planesMode: 'encoded',
                    requestJson: JSON.stringify(renderRequest),
                    attachments,
                    outputs: destinations,
                    memoryHint: {
                        pixelCount: 0,
                        layeredFinalOutput: canProduceLayeredFinal,
                    },
                },
                {
                    brokerRun,
                    cpuTokens: standaloneSinglePageManifest
                        ? getExclusiveCpuTokens()
                        : useSingleFlightThreadedBand
                          ? stableSingleFlightCpuTokens
                          : getPageConcurrency(),
                    exclusivePage: standaloneSinglePageManifest,
                    ...(useSingleFlightThreadedBand ? { allowThreadedInSingleFlightBand: true } : {}),
                    signal: laneSignal,
                    onSlotAdmitted: () => {
                        admittedEnginePages += 1;
                    },
                    hasMoreWorkInChunk: () => admittedEnginePages < totalPages,
                    reservedProducerResidentBytes,
                    onProgress: (subProgress) => {
                        if (!laneSignal.aborted) {
                            void emitter.enqueue({
                                stage: 'page-stage',
                                completedPages,
                                totalPages,
                                pageNumber,
                                subPageStage: subProgress.stage,
                            });
                        }
                    },
                },
            );
        } catch (error) {
            if (getUnprovenNativeTerminationDetail(error) === undefined) {
                await publication.discardStagedPaths(allocatedStagedPaths);
            }
            throw error;
        }
        onEngineResult(engineResult);

        if (engineResult.outputs.length > page.outputs.length) {
            await publication.discardStagedPaths(allocatedStagedPaths);
            throw new NativeScanCleanupError(
                'native-failure',
                `Cleanup produced ${String(engineResult.outputs.length)} outputs for ${String(page.outputs.length)} declared destinations`,
            );
        }

        const writtenStagedPaths = new Set<string>();
        const filesToCommit: IStagedDestinationFile[] = [];
        const writtenOutputPaths: string[] = [];

        try {
            for (const output of engineResult.outputs) {
                const declaredOutput = page.outputs[output.outputIndex];
                if (!declaredOutput) {
                    throw new NativeScanCleanupError(
                        'native-failure',
                        `Cleanup returned out-of-range output index ${String(output.outputIndex)}`,
                    );
                }
                writtenOutputPaths.push(declaredOutput.outputPath);
                for (const plane of output.planes) {
                    const finalPath = destinationByStagedPath.get(plane.path);
                    if (finalPath === undefined) {
                        throw new NativeScanCleanupError('native-failure', `Unexpected staged plane path: ${plane.path}`);
                    }
                    writtenStagedPaths.add(plane.path);
                    filesToCommit.push({
                        stagedPath: plane.path,
                        destinationPath: finalPath,
                    });
                }
                filesToCommit.push(await publication.stageJsonFile(declaredOutput.metadataPath, output.metadataJson));
            }
            filesToCommit.push(await publication.stageJsonFile(page.pageMetadataPath, engineResult.pageMetadataJson));

            // Remove unused staged path registrations (never created on disk).
            const unusedStagedPaths = allocatedStagedPaths.filter((stagedPath) => !writtenStagedPaths.has(stagedPath));
            if (unusedStagedPaths.length > 0) {
                await publication.discardStagedPaths(unusedStagedPaths);
            }

            if (laneSignal.aborted) {
                await publication.discardStagedPaths(filesToCommit.map((file) => file.stagedPath));
                throw abortErrorFromSignal(laneSignal);
            }

            // Commit the entire page file set BEFORE emitting page-complete.
            await publication.commitPageFiles(filesToCommit);
        } catch (error) {
            await publication.discardStagedPaths(allocatedStagedPaths);
            await publication.discardStagedPaths(filesToCommit.map((file) => file.stagedPath));
            throw error;
        }

        const metadataFields = buildPageProgressMetadataFields(decodeNativeScanCleanupPageMetadataJson(engineResult.pageMetadataJson));
        completedPages += 1;
        await emitter.enqueue({
            stage: 'page-complete',
            completedPages,
            totalPages,
            pageNumber,
            outputPaths: writtenOutputPaths,
            ...metadataFields,
            stageTimings: {
                renderMs: Math.round(engineResult.timings.wasmRunMs),
                writeMs: Math.round(engineResult.timings.ioWriteMs),
            },
        });
    });

    return resolvedDocumentInkPrior;
}

async function executeAnalyzeManifest(
    manifest: INativeScanCleanupManifestV3,
    publication: ScanCleanupEnginePublicationTransaction,
    brokerRun: IJobBrokerRunContext,
    getPageConcurrency: () => number,
    getExclusiveCpuTokens: () => number,
    reservedProducerResidentBytes: number,
    emitter: SerializedProgressEmitter,
    signal: AbortSignal,
    onEngineResult: (result: IScanCleanupEngineResult) => void,
): Promise<void> {
    const totalPages = manifest.pages.length;
    const singlePageManifest = totalPages === 1;
    const analysisPurpose = manifest.analysisPurpose ?? 'page-plan';
    const stagedWindowEnabled = manifest.stagedInputWindow != null;

    await emitter.enqueue({
        stage: 'started',
        completedPages: 0,
        totalPages,
    });

    const planPages: WasmAnalysisPageV3[] = manifest.pages.map((page) => ({
        options: page.options,
        sourcePageIndex: page.sourcePageIndex,
        ...(page.documentPrior != null ? { documentPrior: page.documentPrior } : {}),
        ...(page.pdfPage != null ? { pdfPage: page.pdfPage } : {}),
        ...(page.alternateView != null ? { alternateView: page.alternateView } : {}),
    }));

    const analyses: WasmPageAnalysisV3[] = [];
    const committedMetadataJsonByIndex = new Map<number, string>();
    let isPrimaryPass = true;
    let completedPages = 0;
    const getPrimaryLimit = () => {
        const limit = getPageConcurrency();
        return manifest.stagedInputWindow != null ? Math.min(limit, manifest.stagedInputWindow) : limit;
    };

    const announceLease = async (
        stage: 'page-input-required' | 'page-input-released',
        pageIndex: number,
        alternateView: boolean,
    ): Promise<void> => {
        const pageNumber = requirePageNumber(pageIndex + 1);
        await emitter.enqueue({
            stage,
            completedPages: 0,
            totalPages,
            pageNumber,
            ...(alternateView ? { alternateView: true as const } : {}),
        });
        await emitter.flush();
    };

    const runOneAnalyzeJob = async (
        job: AnalysisJob,
        inputPath: string,
        pageOptions: CleanupOptions,
        leaseEnabled: boolean,
        alternateView: boolean,
        useExclusivePage: boolean,
        hasMoreWorkInChunk: () => boolean,
        laneSignal: AbortSignal,
    ): Promise<{ pageMetadataJson: string; reconciliation: ReconciliationCandidate } | null> => {
        const page = manifest.pages[job.index]!;
        const pageNumber = requirePageNumber(job.index + 1);
        let leaseAcquired = false;
        let unprovenTermination = false;

        try {
            if (leaseEnabled) {
                // Phase boundary: retire any idle grown WASM workers before PDF raster production resumes.
                await releaseScanCleanupEngineLeaseWorkers(brokerRun, { grownOnly: true });
                await announceLease('page-input-required', job.index, alternateView);
                leaseAcquired = true;
                await waitForStagedPageInput(inputPath, job.index + 1, laneSignal);
            }

            if (alternateView) {
                const info = await stat(inputPath).catch((error: unknown) => {
                    throw ioError(`Unable to read the alternate view of page ${String(job.index + 1)}: ${getErrorMessage(error)}`);
                });
                if (info.size === 0) {
                    return null;
                }
            }

            await emitter.enqueue({
                stage: 'page-started',
                completedPages,
                totalPages,
                pageNumber,
            });

            const analyzeRequest: WasmAnalyzePageRequestV2 = {
                options: pageOptions,
                sourcePageIndex: page.sourcePageIndex,
                canvasScope: manifest.canvasScope,
                analysisPurpose,
                ...(job.documentPrior != null ? { documentPrior: job.documentPrior } : {}),
            };

            const engineResult = await runScanCleanupEngineCall(
                {
                    operation: 'analyze-page',
                    planesMode: 'raw',
                    requestJson: JSON.stringify(analyzeRequest),
                    attachments: [{ role: 'input', path: inputPath }],
                    memoryHint: { pixelCount: 0, layeredFinalOutput: false },
                },
                {
                    brokerRun,
                    cpuTokens: useExclusivePage ? getExclusiveCpuTokens() : getPageConcurrency(),
                    exclusivePage: useExclusivePage,
                    signal: laneSignal,
                    hasMoreWorkInChunk,
                    reservedProducerResidentBytes,
                    onProgress: (subProgress) => {
                        if (!laneSignal.aborted) {
                            void emitter.enqueue({
                                stage: 'page-stage',
                                completedPages,
                                totalPages,
                                pageNumber,
                                subPageStage: subProgress.stage,
                            });
                        }
                    },
                },
            );

            onEngineResult(engineResult);
            const { reconciliation } = decodeScanCleanupAnalyzeDetails(engineResult.detailsJson);
            return {
                pageMetadataJson: engineResult.pageMetadataJson,
                reconciliation,
            };
        } catch (error) {
            if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                unprovenTermination = true;
            }
            throw error;
        } finally {
            // K1: never release staged-reader leases if engine worker termination is unproven.
            if (leaseAcquired && !unprovenTermination) {
                try {
                    await announceLease('page-input-released', job.index, alternateView);
                } catch {
                    // Best-effort lease release on abort/error; primary failure still propagates.
                }
            }
        }
    };

    for (;;) {
        if (signal.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const planRequest: WasmPlanAnalysisRequestV3 = {
            renderMode: manifest.renderMode,
            ...(manifest.documentCanvas != null ? { documentCanvas: manifest.documentCanvas } : {}),
            pages: planPages,
            analyses,
        };
        const planCallResult = await runScanCleanupEngineCall(
            {
                operation: 'plan-analysis',
                planesMode: 'raw',
                requestJson: JSON.stringify(planRequest),
            },
            {
                brokerRun,
                cpuTokens: 1,
                exclusivePage: false,
                signal,
            },
        );
        const step = decodeScanCleanupPlanAnalysisDetails(planCallResult.detailsJson);
        if (step.kind === 'finished') {
            if (step.pages.length !== totalPages) {
                throw new NativeScanCleanupError(
                    'native-failure',
                    `Scan-cleanup analysis returned ${String(step.pages.length)} finished pages for ${String(totalPages)} inputs`,
                );
            }
            for (const [index, { pageMetadata, pageMetadataJson }] of step.pages.entries()) {
                if (signal.aborted) {
                    throw abortErrorFromSignal(signal);
                }
                const page = manifest.pages[index]!;
                if (committedMetadataJsonByIndex.get(index) !== pageMetadataJson) {
                    const staged = await publication.stageJsonFile(page.pageMetadataPath, pageMetadataJson);
                    await publication.commitPageFiles([staged]);
                    committedMetadataJsonByIndex.set(index, pageMetadataJson);
                }
                const metadataFields = buildPageProgressMetadataFields(pageMetadata);
                await emitter.enqueue({
                    stage: 'page-complete',
                    completedPages: index + 1,
                    totalPages,
                    pageNumber: requirePageNumber(index + 1),
                    outputPaths: [],
                    ...metadataFields,
                });
            }
            return;
        }

        const jobs = step.jobs;
        validateScanCleanupAnalysisJobs(jobs, {
            pageCount: totalPages,
            hasAlternateForIndex: (index) => {
                const page = manifest.pages[index]!;
                return page.alternateInputPath != null && page.alternateView != null;
            },
        });
        if (isPrimaryPass) {
            if (jobs.some((job) => job.view === 'alternate')) {
                throw new NativeScanCleanupError('native-failure', 'Scan-cleanup analysis plan requested an alternate on the primary pass');
            }
            isPrimaryPass = false;
            let dispatchedPrimary = 0;
            const primaryResults = await runPoolWithDynamicLimit(jobs, getPrimaryLimit, signal, async (job, _jobIdx, laneSignal) => {
                dispatchedPrimary += 1;
                const page = manifest.pages[job.index]!;
                const analyzed = await runOneAnalyzeJob(
                    job,
                    page.inputPath,
                    page.options,
                    stagedWindowEnabled,
                    false,
                    singlePageManifest,
                    () => dispatchedPrimary < jobs.length,
                    laneSignal,
                );
                if (analyzed === null) {
                    throw new NativeScanCleanupError(
                        'native-failure',
                        `Primary analysis returned no result for page ${String(job.index + 1)}`,
                    );
                }
                const staged = await publication.stageJsonFile(page.pageMetadataPath, analyzed.pageMetadataJson);
                await publication.commitPageFiles([staged]);
                committedMetadataJsonByIndex.set(job.index, analyzed.pageMetadataJson);
                const metadataFields = buildPageProgressMetadataFields(decodeNativeScanCleanupPageMetadataJson(analyzed.pageMetadataJson));
                completedPages += 1;
                await emitter.enqueue({
                    stage: 'page-analyzed',
                    completedPages,
                    totalPages,
                    pageNumber: requirePageNumber(job.index + 1),
                    ...metadataFields,
                });
                return {
                    job,
                    pageMetadataJson: analyzed.pageMetadataJson,
                    reconciliation: analyzed.reconciliation,
                } satisfies WasmPageAnalysisV3;
            });
            analyses.push(...primaryResults);
            continue;
        }

        // Secondary pass: pool contiguous runs of distinct primary reruns while
        // keeping alternate views and repeated indices sequential under their own leases.
        const runSecondaryJob = async (
            job: AnalysisJob,
            hasMoreWork: () => boolean,
            laneSignal: AbortSignal,
        ): Promise<WasmPageAnalysisV3> => {
            const page = manifest.pages[job.index]!;
            const isAlternate = job.view === 'alternate';
            const analyzed = await runOneAnalyzeJob(
                job,
                isAlternate ? page.alternateInputPath! : page.inputPath,
                isAlternate ? page.alternateView!.options : page.options,
                isAlternate || stagedWindowEnabled,
                isAlternate,
                singlePageManifest,
                hasMoreWork,
                laneSignal,
            );
            if (analyzed !== null) {
                await emitter.enqueue({
                    stage: 'page-analyzed',
                    completedPages,
                    totalPages,
                    pageNumber: requirePageNumber(job.index + 1),
                });
                return {
                    job,
                    pageMetadataJson: analyzed.pageMetadataJson,
                    reconciliation: analyzed.reconciliation,
                };
            }
            return { job };
        };

        let jobIndex = 0;
        while (jobIndex < jobs.length) {
            if (signal.aborted) {
                throw abortErrorFromSignal(signal);
            }
            const firstJob = jobs[jobIndex]!;
            if (firstJob.view === 'alternate') {
                const currentIndex = jobIndex;
                jobIndex += 1;
                analyses.push(await runSecondaryJob(firstJob, () => currentIndex + 1 < jobs.length, signal));
                continue;
            }
            const runStartIndex = jobIndex;
            const runJobs: AnalysisJob[] = [];
            const seenIndices = new Set<number>();
            while (jobIndex < jobs.length) {
                const candidate = jobs[jobIndex]!;
                if (candidate.view === 'alternate' || seenIndices.has(candidate.index)) {
                    break;
                }
                seenIndices.add(candidate.index);
                runJobs.push(candidate);
                jobIndex += 1;
            }
            if (runJobs.length === 1) {
                analyses.push(await runSecondaryJob(runJobs[0]!, () => runStartIndex + 1 < jobs.length, signal));
                continue;
            }
            let dispatchedInRun = 0;
            const runResults = await runPoolWithDynamicLimit(runJobs, getPrimaryLimit, signal, async (job, _runIdx, laneSignal) => {
                dispatchedInRun += 1;
                return runSecondaryJob(job, () => runStartIndex + dispatchedInRun < jobs.length, laneSignal);
            });
            analyses.push(...runResults);
        }
    }
}

/**
 * Desktop Wasm manifest host implementing `TScanCleanupRunSidecar`.
 * Ignores `_binaryPath` and runs v3 render/analyze manifests over the desktop
 * Wasm engine (`scanCleanupEngineClient.ts`) with journaled atomic publication,
 * P2-02 document ink calibration, K1 termination proof, and K7 lease sharing.
 */
export async function runScanCleanupEngineManifest(
    _binaryPath: string,
    manifestPath: string,
    signal: AbortSignal,
    log: TWorkerLog,
    onProgress: (nativeProgress: TNativeScanCleanupProgressV3) => void | Promise<void>,
    options: IRunScanCleanupEngineManifestOptions = {},
): Promise<void> {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }

    const startedAt = performance.now();
    let peakLinearMemoryBytes = 0;
    const variantsUsed = new Set<string>();
    const executedModules = new Map<TScanCleanupEngineVariant, string>();
    const onEngineResult = (result: IScanCleanupEngineResult) => {
        if (result.linearMemoryBytes > peakLinearMemoryBytes) {
            peakLinearMemoryBytes = result.linearMemoryBytes;
        }
        variantsUsed.add(result.variant);
        if (/^[0-9a-f]{64}$/u.test(result.moduleSha256)) {
            executedModules.set(result.variant, result.moduleSha256);
        }
    };
    const timeoutMs = Math.max(1, options.timeoutMs ?? DEFAULT_SCAN_CLEANUP_MANIFEST_TIMEOUT_MS);
    const manifestAbort = new AbortController();
    let timedOut = false;

    const onCallerAbort = () => {
        manifestAbort.abort(signal.reason);
    };
    signal.addEventListener('abort', onCallerAbort, { once: true });
    if (signal.aborted) {
        manifestAbort.abort(signal.reason);
    }

    const timeoutHandle = setTimeout(() => {
        timedOut = true;
        manifestAbort.abort(new NativeScanCleanupError('native-failure', `evb-scan-cleanup timed out after ${String(timeoutMs)}ms`));
    }, timeoutMs);
    timeoutHandle.unref?.();

    const throwIfPreflightAborted = () => {
        if (timedOut) {
            throw new NativeScanCleanupError('native-failure', `evb-scan-cleanup timed out after ${String(timeoutMs)}ms`);
        }
        if (signal.aborted) {
            throw abortErrorFromSignal(signal);
        }
        if (manifestAbort.signal.aborted) {
            throw abortErrorFromSignal(manifestAbort.signal);
        }
    };

    let manifestPageCount = 0;
    try {
        throwIfPreflightAborted();
        const { manifest, destinationPaths } = await loadAndValidateManifest(manifestPath, options.allowedPathRoot);
        manifestPageCount = manifest.pages.length;
        throwIfPreflightAborted();

        const peakPerPageResidentBytes = await estimateScanCleanupManifestPerPageResidentBytes(manifest, manifestAbort.signal);
        throwIfPreflightAborted();

        const observedProofs: Array<Promise<boolean>> = [];
        const recordProof: TTerminationProofSink = (proof) => {
            observedProofs.push(proof);
        };

        let deferredRecoveryPromise: Promise<boolean> | null = null;
        const scheduleDeferredRecovery = (activePublication?: ScanCleanupEnginePublicationTransaction) => {
            if (deferredRecoveryPromise !== null) {
                return;
            }
            deferredRecoveryPromise = Promise.all(observedProofs)
                .then(async (results) => {
                    if (!results.every(Boolean)) {
                        return false;
                    }
                    try {
                        if (activePublication?.isJournalElided) {
                            await activePublication.rollback();
                            log('warn', `Rolled back journal-free staged scan-cleanup destinations from ${basename(manifestPath)}`);
                        } else if (await replayScanCleanupPublicationJournal(manifestPath)) {
                            log('warn', `Recovered staged scan-cleanup destinations from ${basename(manifestPath)}`);
                        }
                        return true;
                    } catch (error) {
                        log('warn', `Could not recover staged scan-cleanup destinations: ${getErrorMessage(error)}`);
                        return false;
                    }
                })
                .catch(() => false);
            try {
                const callback = options.onRecoveryPending?.(deferredRecoveryPromise);
                if (callback !== undefined) {
                    void callback.catch((error) => {
                        log('warn', `Deferred scan-cleanup recovery owner failed: ${getErrorMessage(error)}`);
                    });
                }
            } catch (error) {
                log('warn', `Deferred scan-cleanup recovery owner failed: ${getErrorMessage(error)}`);
            }
        };

        const emitter = new SerializedProgressEmitter(onProgress, (progressError) => {
            manifestAbort.abort(progressError);
        });

        const executeUnderBrokerRun = async (brokerRun: IJobBrokerRunContext): Promise<void> => {
            throwIfPreflightAborted();
            const activeLease = getActiveJobBrokerLease(brokerRun);
            if (activeLease === undefined) {
                throw invalidRequest('Scan-cleanup engine manifest requires an active broker lease');
            }
            const leaseCpuTokens = Math.max(1, Math.floor(activeLease.resources.cpuTokens));
            const requestedMaxThreads =
                options.maxThreads !== undefined && Number.isFinite(options.maxThreads) && options.maxThreads >= 1
                    ? Math.floor(options.maxThreads)
                    : leaseCpuTokens;
            const baseCpuTokens = Math.max(1, Math.min(leaseCpuTokens, requestedMaxThreads));
            const getCpuConcurrency = () => {
                if (options.priority === 'background' && options.isPreviewPending?.() === true) {
                    return Math.max(1, baseCpuTokens - 1);
                }
                return baseCpuTokens;
            };
            const reservedProducerResidentBytes =
                options.reservedProducerResidentBytes !== undefined && Number.isFinite(options.reservedProducerResidentBytes)
                    ? Math.max(0, options.reservedProducerResidentBytes)
                    : manifest.stagedInputWindow != null && manifest.stagedInputWindow > 0 && activeLease.resources.nativeProcesses > 0
                      ? activeLease.resources.nativeProcesses * Math.max(manifest.stagedInputPeakPixels ?? 0, 0) * 4
                      : 0;
            const memoryBoundedMaxInFlight = resolveScanCleanupEngineMemoryBoundedConcurrency({
                cpuTokens: baseCpuTokens,
                leaseResidentBytes: activeLease.resources.estimatedResidentBytes,
                perPageResidentBytes: peakPerPageResidentBytes,
                reservedResidentBytes: reservedProducerResidentBytes,
            });
            const stableSingleFlightCpuTokens = options.priority === 'background' ? Math.max(1, baseCpuTokens - 1) : baseCpuTokens;
            const allowThreadedInSingleFlightBand =
                baseCpuTokens >= 2 &&
                peakPerPageResidentBytes > 0 &&
                activeLease.resources.estimatedResidentBytes - reservedProducerResidentBytes < 2 * peakPerPageResidentBytes;
            const getPageConcurrency = () => Math.max(1, Math.min(getCpuConcurrency(), memoryBoundedMaxInFlight));

            throwIfPreflightAborted();
            let publication: ScanCleanupEnginePublicationTransaction;
            try {
                const resolvedDisposableScratchRoot = options.disposableScratchRoot ?? options.allowedPathRoot;
                publication = await ScanCleanupEnginePublicationTransaction.begin(
                    manifestPath,
                    destinationPaths,
                    options.disposableScratchPublication === true &&
                        resolvedDisposableScratchRoot !== undefined &&
                        (manifest.operation === 'render' || manifest.operation === 'analyze')
                        ? { disposableScratchRoot: resolvedDisposableScratchRoot }
                        : undefined,
                );
            } catch (error) {
                throw ioError(`Unable to prepare scan-cleanup output transaction: ${getErrorMessage(error)}`);
            }

            let resolvedDocumentInkPrior: TNativeScanCleanupDocumentInkPriorV3 | undefined;
            let runError: unknown;
            let runFailed = false;

            try {
                await withScanCleanupEngineSession(brokerRun, async (sessionBrokerRun) => {
                    if (manifest.operation === 'analyze') {
                        await executeAnalyzeManifest(
                            manifest,
                            publication,
                            sessionBrokerRun,
                            getPageConcurrency,
                            getCpuConcurrency,
                            reservedProducerResidentBytes,
                            emitter,
                            manifestAbort.signal,
                            onEngineResult,
                        );
                    } else {
                        resolvedDocumentInkPrior = await executeRenderManifest(
                            manifest,
                            publication,
                            sessionBrokerRun,
                            getPageConcurrency,
                            getCpuConcurrency,
                            allowThreadedInSingleFlightBand,
                            stableSingleFlightCpuTokens,
                            reservedProducerResidentBytes,
                            emitter,
                            manifestAbort.signal,
                            onEngineResult,
                        );
                    }
                    await emitter.flush();
                    if (manifestAbort.signal.aborted) {
                        throw abortErrorFromSignal(manifestAbort.signal);
                    }
                });
            } catch (error) {
                runFailed = true;
                runError = error;
            }

            if (runFailed) {
                const unprovenDetail = getUnprovenNativeTerminationDetail(runError);
                if (unprovenDetail !== undefined) {
                    // K1: retain staged files and publication rollback/journal until worker exit is confirmed.
                    scheduleDeferredRecovery(publication);
                    log('warn', `Retaining scan-cleanup publication journal until engine worker exit is confirmed: ${unprovenDetail}`);
                    throw mapEngineError(runError);
                }
                try {
                    await publication.rollback();
                } catch (rollbackError) {
                    const mapped = mapEngineError(runError);
                    throw new NativeScanCleanupError(
                        'native-failure',
                        `Scan-cleanup batch failed (${mapped.message}); rollback was incomplete: ${getErrorMessage(rollbackError)}`,
                    );
                }
                if (emitter.getFailure() !== null) {
                    throw emitter.getFailure()!;
                }
                if (timedOut) {
                    throw new NativeScanCleanupError('native-failure', `evb-scan-cleanup timed out after ${String(timeoutMs)}ms`);
                }
                if (signal.aborted) {
                    throw abortErrorFromSignal(signal);
                }
                throw mapEngineError(runError);
            }

            try {
                await publication.commit();
            } catch (error) {
                throw ioError(`Unable to finalize scan-cleanup output transaction: ${getErrorMessage(error)}`);
            }

            await emitter.enqueue({
                stage: 'completed',
                completedPages: manifest.pages.length,
                totalPages: manifest.pages.length,
            });
            await emitter.flush();

            const executedEngineModules: IScanCleanupExecutedEngineModule[] = [...executedModules.entries()].map(
                ([variant, moduleSha256]) => ({
                    variant,
                    moduleSha256,
                }),
            );
            await options.onResult?.({
                ...(resolvedDocumentInkPrior === undefined ? {} : { documentInkPrior: resolvedDocumentInkPrior }),
                ...(executedEngineModules.length === 0 ? {} : { executedEngineModules }),
            });
        };

        const existingLease = getActiveJobBrokerLease(options.brokerRun);
        if (existingLease !== undefined && options.brokerRun !== undefined) {
            const scopedBrokerRun = chainJobBrokerRunContext(
                chainJobBrokerRunContext(options.brokerRun, options.onTerminationProof),
                recordProof,
            );
            await executeUnderBrokerRun(scopedBrokerRun);
        } else {
            const capacity = mainJobBroker.getSnapshot().capacity;
            const requestedTokens =
                options.maxThreads !== undefined && Number.isFinite(options.maxThreads) && options.maxThreads >= 1
                    ? Math.floor(options.maxThreads)
                    : 1;
            const cpuTokens = Math.max(1, Math.min(capacity.cpuTokens, requestedTokens));
            const estimatedResidentBytes = Math.min(
                capacity.estimatedResidentBytes,
                Math.max(DEFAULT_LEAF_LEASE_RESIDENT_BYTES, peakPerPageResidentBytes),
            );
            await mainJobBroker.run(
                {
                    ownerId: `scan-cleanup-engine-manifest:${manifestPath}`,
                    kind: 'scan-cleanup-engine',
                    priority: options.priority === 'background' ? 'background' : 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: {
                        cpuTokens,
                        estimatedResidentBytes,
                        nativeProcesses: 0,
                        ioWeight: Math.min(1, capacity.ioWeight),
                    },
                    signal: manifestAbort.signal,
                },
                (leafBrokerRun) =>
                    executeUnderBrokerRun(
                        chainJobBrokerRunContext(chainJobBrokerRunContext(leafBrokerRun, options.onTerminationProof), recordProof),
                    ),
            );
        }
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (timedOut) {
            throw new NativeScanCleanupError('native-failure', `evb-scan-cleanup timed out after ${String(timeoutMs)}ms`);
        }
        if (signal.aborted && isAbortError(error)) {
            throw abortErrorFromSignal(signal);
        }
        throw error;
    } finally {
        clearTimeout(timeoutHandle);
        signal.removeEventListener('abort', onCallerAbort);
        const wallSeconds = ((performance.now() - startedAt) / 1_000).toFixed(3);
        const variants = variantsUsed.size > 0 ? Array.from(variantsUsed).join(',') : 'none';
        log(
            'debug',
            `evb-scan-cleanup-wasm manifest ${basename(manifestPath)}: wall=${wallSeconds}s pages=${String(manifestPageCount)} variant=${variants} peakLinearMemoryBytes=${String(peakLinearMemoryBytes)}`,
        );
    }
}
