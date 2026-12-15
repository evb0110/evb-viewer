import { createHash, randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, readFile, rename, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
    PDF_RASTER_LIMIT_PRESETS,
    PDF_RASTER_PROTOCOL_VERSION,
    type IPdfRasterBox,
    type IPdfRasterRegion,
    type TPdfRasterLimitPresetName,
    type TPdfRasterQuarterRotation,
} from '@contracts/pdfRasterJob';
import { hasNativeErrorCode, type TNativeErrorCode } from '@contracts/nativeErrors';
import { isErrnoException, isRecord } from '@contracts/runtimeGuards';
import { SCAN_CLEANUP_MAX_BILEVEL_PIXELS, SCAN_CLEANUP_MAX_DIMENSION_PX } from '@contracts/scan-cleanup/inputLimits';
import { normalizePdfPageRotation, normalizePdfUserUnit, resolvePdfRasterDimensions } from '@pdf-core/popplerPageGeometry';
import { resolvePdfTileWasmPath } from '@node-runtime/pdfPageOpsHost';
import { readExpectedDesktopWasmSha256, type TDesktopWasmRole } from '@node-runtime/verifiedWasmLoader';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public';
import { runDesktopPageOpsWasm, type TRunDesktopPageOps } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { createPdfDerivedView, PdfDerivedViewError, type IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import {
    openPdfRasterJob,
    PdfRasterHostError,
    type IPdfRasterJob,
    type IPdfRasterPageComplexity,
    type IPdfRasterPageResult,
} from '@electron/pdf/pdfRasterHost';
import {
    chainJobBrokerRunContext,
    getActiveJobBrokerLease,
    mergeTerminationProofSinks,
    type IJobBrokerRunContext,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import { isAbortError } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import { isSameFileIdentity, readFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import {
    composeScanCleanupHostRasterRoi,
    resolveScanCleanupHostPageGeometry,
    type IScanCleanupHostPageGeometryPlan,
} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import { readPpmDimensions, writePngFromPpm } from '@evb/scan-cleanup/core/rasterLayerDimensions';
import { sha256ScanCleanupFile } from '@evb/scan-cleanup/core/sha256ScanCleanupFile';
import {
    SCAN_CLEANUP_RASTER_POLICY_VERSION,
    SCAN_CLEANUP_RASTER_RECIPE_VERSION,
    type IPdfPageSize,
    type IScanCleanupRasterBox,
    type IScanCleanupRasterPaintPolicy,
    type IScanCleanupRasterPageProbeResult,
    type IScanCleanupRasterProducerIdentity,
    type IScanCleanupRasterRenderLimits,
    type IScanCleanupRasterRenderRequest,
    type IScanCleanupRasterRenderResult,
    type IScanCleanupRasterRoi,
    type IScanCleanupSourceWitness,
    type TScanCleanupLog,
    type TScanCleanupProbePageGeometry,
    type TScanCleanupQuarterRotation,
    type TScanCleanupRasterBackend,
    type TScanCleanupRasterLimitPreset,
    type TScanCleanupRenderPage,
    type TScanCleanupRenderPageStructured,
    type TScanCleanupResolveExpectedRasterBackend,
} from '@evb/scan-cleanup/core/types';

export const SCAN_CLEANUP_HOST_RASTER_TIMEOUT_MS = 3 * 60 * 1_000;
const OP47_BASE_RESIDENT_BYTES = 64 * 1024 * 1024;
const OP47_OUTPUT_BYTES_PER_PIXEL = 6;
const OP47_SOURCE_BYTES_PER_PIXEL = 3;
const OP47_BYTES_PER_PIXEL = OP47_OUTPUT_BYTES_PER_PIXEL + OP47_SOURCE_BYTES_PER_PIXEL;
// Covers embedded 400-600 DPI scan/MRC stencils (up to 64 MP) when downscaled to 150 DPI for analysis.
const OP47_DEFAULT_MAX_SOURCE_IMAGE_PIXELS = 64_000_000;
const OP47_SESSION_ID_BASE = 100_000;
const OP47_MAX_CONCURRENT_SESSIONS_PER_SOURCE = 4;
let nextOp47SessionId = OP47_SESSION_ID_BASE;
const I1_COMPLEXITY_TIMEOUT_MS = 60_000;
const I1_COMPLEXITY_MAX_RESPONSE_BYTES = 8 * 1024 * 1024;
const I1_COMPLEXITY_CACHE_MAX_ENTRIES = 64;
const RASTER_HOST_BUNDLE_FILES = ['entry.js', 'rangePdf.worker.js', 'sink.worker.js', 'preload.cjs'] as const;
const DETERMINISTIC_OP47_DECLINE_ERROR_CODES = new Set<TNativeErrorCode>([
    'too-large',
    'unsupported-filter',
    'encrypted',
    'needs-password',
    'corrupt-xref',
    'no-pages',
]);

export const SCAN_CLEANUP_HOST_RASTER_PAINT_POLICY: Readonly<IScanCleanupRasterPaintPolicy> = {
    intent: 'display',
    annotations: 'disable',
    layerPolicy: 'pdf-default',
    channels: 3,
    whiteRgb: [255, 255, 255],
};

export type TScanCleanupHostRasterErrorCode =
    'UNPROVABLE_PAGE_GRID' | 'RASTER_TOO_LARGE' | 'SOURCE_REPLACED' | 'TERMINATION_UNPROVEN' | 'HOST_RASTER_FAILED';

export class ScanCleanupHostRasterError extends Error {
    readonly code: TScanCleanupHostRasterErrorCode;

    constructor(code: TScanCleanupHostRasterErrorCode, message: string, options?: { cause?: unknown }) {
        super(message, options);
        this.name = 'ScanCleanupHostRasterError';
        this.code = code;
    }
}

export interface IScanCleanupOp47SessionLease {
    readonly sessionId: number;
    release: (failed?: boolean) => void;
}

export interface IScanCleanupOp47SessionPool {
    acquire: (pageOpsWasmPath: string, sourcePdfPath: string) => IScanCleanupOp47SessionLease | undefined;
    dispose: (options?: {
        brokerRun?: IJobBrokerRunContext | undefined;
        onTerminationProof?: TTerminationProofSink | undefined;
    }) => Promise<void>;
}

/**
 * Bounded pool of Op 47 `ScanCleanupSourceSession` IDs so multi-page detection
 * and conversion reuse each worker lane's parsed PDF xref/page tree instead of
 * re-parsing the source document on every page.
 */
export function createScanCleanupOp47SessionPool(poolOptions?: {
    runPageOps?: TRunDesktopPageOps | undefined;
    maxConcurrentSessionsPerSource?: number | undefined;
}): IScanCleanupOp47SessionPool {
    const runPageOps = poolOptions?.runPageOps ?? runDesktopPageOpsWasm;
    const maxSessions = Math.max(1, poolOptions?.maxConcurrentSessionsPerSource ?? OP47_MAX_CONCURRENT_SESSIONS_PER_SOURCE);
    const freeByKey = new Map<string, number[]>();
    const countByKey = new Map<string, number>();
    const opened: Array<{ pageOpsWasmPath: string; sessionId: number }> = [];
    let disposed = false;

    return {
        acquire(pageOpsWasmPath, sourcePdfPath) {
            if (disposed) {
                return undefined;
            }
            const key = `${pageOpsWasmPath}\0${sourcePdfPath}`;
            const free = freeByKey.get(key);
            let sessionId: number;
            if (free !== undefined && free.length > 0) {
                sessionId = free.pop()!;
            } else {
                const count = countByKey.get(key) ?? 0;
                if (count >= maxSessions) {
                    return undefined;
                }
                sessionId = nextOp47SessionId;
                nextOp47SessionId += 1;
                countByKey.set(key, count + 1);
                opened.push({ pageOpsWasmPath, sessionId });
            }
            let released = false;
            return {
                sessionId,
                release(failed = false) {
                    if (released) {
                        return;
                    }
                    released = true;
                    if (failed || disposed) {
                        return;
                    }
                    let list = freeByKey.get(key);
                    if (list === undefined) {
                        list = [];
                        freeByKey.set(key, list);
                    }
                    list.push(sessionId);
                },
            };
        },
        async dispose(disposeOptions) {
            if (disposed) {
                return;
            }
            disposed = true;
            freeByKey.clear();
            countByKey.clear();
            const toClose = opened.splice(0);
            if (toClose.length === 0) {
                return;
            }
            await Promise.all(
                toClose.map(({ pageOpsWasmPath, sessionId }) =>
                    runPageOps(
                        pageOpsWasmPath,
                        { kind: 'closeScanCleanupSession', sessionId },
                        {
                            timeoutMs: 10_000,
                            maxResponseBytes: 4 * 1024,
                            commandLabel: `evb-pdf-page-ops(close-scan-cleanup-session,session=${String(sessionId)})`,
                            ...(disposeOptions?.brokerRun === undefined ? {} : { brokerRun: disposeOptions.brokerRun }),
                            ...(disposeOptions?.onTerminationProof === undefined
                                ? {}
                                : { onTerminationProof: disposeOptions.onTerminationProof }),
                        },
                    ).catch(() => undefined),
                ),
            );
        },
    };
}

export interface IScanCleanupHostRasterOptions {
    brokerRun?: IJobBrokerRunContext | undefined;
    onTerminationProof?: TTerminationProofSink | undefined;
    scratchRoot?: string | undefined;
    pageOpsWasmPath?: string | null | undefined;
    paintPolicy?: Partial<IScanCleanupRasterPaintPolicy> | undefined;
    complexity?: IPdfRasterPageComplexity | undefined;
    allowHostFallback?: boolean | undefined;
    runPageOps?: TRunDesktopPageOps | undefined;
    openRasterJob?: typeof openPdfRasterJob | undefined;
    createDerivedView?: typeof createPdfDerivedView | undefined;
    /** Optional existing open `pdfRasterHost` job for sequential batch reuse. */
    sharedHostJob?: IPdfRasterJob | undefined;
    /** Optional Op 47 source-session pool to reuse parsed PDF xref/page trees across pages. */
    op47SessionPool?: IScanCleanupOp47SessionPool | undefined;
}

interface IFileDigestCacheEntry {
    fingerprint: string;
    digest: string;
}

const fileDigestCache = new Map<string, IFileDigestCacheEntry>();
const singleFileSha256Cache = new Map<string, IFileDigestCacheEntry>();

async function hashSingleFileCached(filePath: string): Promise<string | null> {
    try {
        const st = await stat(filePath, { bigint: true });
        if (!st.isFile()) {
            return null;
        }
        const fingerprint = `${filePath}:${st.size}:${st.mtimeNs}:${st.ctimeNs}`;
        const cached = singleFileSha256Cache.get(filePath);
        if (cached?.fingerprint === fingerprint) {
            return cached.digest;
        }
        const digest = await sha256ScanCleanupFile(filePath);
        singleFileSha256Cache.set(filePath, { fingerprint, digest });
        return digest;
    } catch {
        return null;
    }
}

async function resolveDesktopWasmArtifactSha256(input: {
    role: Extract<TDesktopWasmRole, 'page-ops' | 'pdf-tile'>;
    stagedArtifactId: 'pdf-page-ops' | 'pdf-tile';
    resolvedPath: string | null | undefined;
    defaultPath: string | null;
}): Promise<string | null> {
    const { role, stagedArtifactId, resolvedPath, defaultPath } = input;
    if (resolvedPath === null || resolvedPath === undefined || !existsSync(resolvedPath)) {
        return null;
    }
    const isDefaultArtifact = defaultPath !== null && resolve(resolvedPath) === resolve(defaultPath);
    if (isDefaultArtifact) {
        try {
            return readExpectedDesktopWasmSha256(role, { stagedArtifactId });
        } catch {
            // Unstaged test or checkout without .tmp/wasm-build-ids.json: fall back to hashing the resolved file.
        }
    }
    return hashSingleFileCached(resolvedPath);
}

async function hashFilesDeterministically(filePaths: readonly string[]): Promise<string | null> {
    const fingerprints: string[] = [];
    for (const filePath of filePaths) {
        try {
            const st = await stat(filePath, { bigint: true });
            if (!st.isFile()) {
                return null;
            }
            fingerprints.push(`${filePath}:${st.size}:${st.mtimeNs}:${st.ctimeNs}`);
        } catch {
            return null;
        }
    }
    const cacheKey = filePaths.join('\u0000');
    const fingerprint = fingerprints.join('|');
    const cached = fileDigestCache.get(cacheKey);
    if (cached?.fingerprint === fingerprint) {
        return cached.digest;
    }
    const hash = createHash('sha256');
    for (const filePath of filePaths) {
        const bytes = await readFile(filePath);
        hash.update(String(bytes.byteLength));
        hash.update('\0');
        hash.update(bytes);
        hash.update('\0');
    }
    const digest = hash.digest('hex');
    fileDigestCache.set(cacheKey, { fingerprint, digest });
    return digest;
}

export function resolveDefaultRasterHostBundleDir(
    moduleDir: string = dirname(fileURLToPath(import.meta.url)),
    cwd: string = process.cwd(),
): string | null {
    const candidates = [
        // Exact same primary lookup as pdfRasterHost.ts (beside bundled dist-electron main entry).
        join(moduleDir, 'pdf-raster'),
        // Bundled chunk/worker sibling (e.g. dist-electron/chunks/* or dist-electron/workers/*).
        join(moduleDir, '..', 'pdf-raster'),
        join(moduleDir, '..', '..', 'pdf-raster'),
        // Exact same secondary lookup as pdfRasterHost.ts (electron/pdf -> repo dist-electron).
        join(moduleDir, '..', '..', 'dist-electron', 'pdf-raster'),
        // Source-tree lookup from electron/features/scan-cleanup -> repo dist-electron.
        join(moduleDir, '..', '..', '..', 'dist-electron', 'pdf-raster'),
        // CWD fallback (same final fallback as pdfRasterHost.ts).
        join(cwd, 'dist-electron', 'pdf-raster'),
    ];
    for (const candidate of candidates) {
        if (RASTER_HOST_BUNDLE_FILES.every((name) => existsSync(join(candidate, name)))) {
            return candidate;
        }
    }
    return null;
}

/**
 * Resolves real content digests for the active Scan Cleanup host raster
 * producer: isolated renderer bundle digest (`entry.js`, `rangePdf.worker.js`,
 * `sink.worker.js`, `preload.cjs`, optional `index.html`), protocol & policy
 * versions, paint policy, and Rust WASM (`evb-pdf-page-ops.wasm` +
 * `evb-pdf-tile.wasm`) digests.
 * Never hashes randomized scratch paths or Poppler binaries.
 */
export async function resolveScanCleanupHostRasterProducerIdentity(options?: {
    pageOpsWasmPath?: string | null | undefined;
    tileWasmPath?: string | null | undefined;
    paintPolicy?: Partial<IScanCleanupRasterPaintPolicy> | undefined;
    rasterAssetsDir?: string | undefined;
}): Promise<IScanCleanupRasterProducerIdentity> {
    const paintPolicy: IScanCleanupRasterPaintPolicy = {
        ...SCAN_CLEANUP_HOST_RASTER_PAINT_POLICY,
        ...options?.paintPolicy,
        whiteRgb: [255, 255, 255],
    };

    const rasterDir = options?.rasterAssetsDir ?? resolveDefaultRasterHostBundleDir();
    let rasterHostBundleDigest: string | null = null;
    if (rasterDir !== null) {
        const rasterFiles = RASTER_HOST_BUNDLE_FILES.map((name) => join(rasterDir, name));
        const indexHtmlPath = join(rasterDir, 'index.html');
        if (existsSync(indexHtmlPath)) {
            rasterFiles.push(indexHtmlPath);
        }
        rasterHostBundleDigest = await hashFilesDeterministically(rasterFiles);
    }

    const defaultPageOpsPath = resolveNativePageOpsPath();
    const pageOpsPath = options?.pageOpsWasmPath === undefined ? defaultPageOpsPath : options.pageOpsWasmPath;
    const pageOpsWasmSha256 = await resolveDesktopWasmArtifactSha256({
        role: 'page-ops',
        stagedArtifactId: 'pdf-page-ops',
        resolvedPath: pageOpsPath,
        defaultPath: defaultPageOpsPath,
    });

    const defaultTilePath = resolvePdfTileWasmPath({
        ...(defaultPageOpsPath === null ? {} : { pageOpsWasmPath: defaultPageOpsPath }),
    });
    const tilePath =
        options?.tileWasmPath !== undefined
            ? options.tileWasmPath
            : pageOpsPath !== null && pageOpsPath !== undefined
              ? resolvePdfTileWasmPath({ pageOpsWasmPath: pageOpsPath })
              : defaultTilePath;
    const tileWasmSha256 = await resolveDesktopWasmArtifactSha256({
        role: 'pdf-tile',
        stagedArtifactId: 'pdf-tile',
        resolvedPath: tilePath,
        defaultPath: defaultTilePath,
    });

    return {
        recipeVersion: SCAN_CLEANUP_RASTER_RECIPE_VERSION,
        policyVersion: SCAN_CLEANUP_RASTER_POLICY_VERSION,
        rasterProtocolVersion: PDF_RASTER_PROTOCOL_VERSION,
        rasterHostBundleDigest,
        pageOpsWasmSha256,
        tileWasmSha256,
        paintPolicy,
    };
}

function toFileIdentity(witness: IScanCleanupSourceWitness | undefined): IFileIdentity | undefined {
    if (witness === undefined) {
        return undefined;
    }
    return {
        dev: witness.dev,
        ino: witness.ino,
        size: witness.size,
        mtimeNs: witness.mtimeNs,
    };
}

function normalizeUnprovenTerminationError(error: unknown): unknown {
    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
        return error;
    }
    if (error instanceof PdfRasterHostError && error.code === 'TERMINATION_UNPROVEN') {
        return markUnprovenNativeTermination(error, error.message);
    }
    if (error instanceof PdfDerivedViewError && error.code === 'TERMINATION_UNPROVEN') {
        return markUnprovenNativeTermination(error, error.message);
    }
    return error;
}

function resolveLimitPresetName(
    requestedPreset: TScanCleanupRasterLimitPreset | undefined,
    limits: IScanCleanupRasterRenderLimits | undefined,
): TPdfRasterLimitPresetName {
    if (requestedPreset !== undefined) {
        return requestedPreset;
    }
    const maxPixels = limits?.maxPixels;
    if (maxPixels !== undefined && maxPixels <= PDF_RASTER_LIMIT_PRESETS.scanCleanupBasePreview.maxPixels) {
        return 'scanCleanupBasePreview';
    }
    if (maxPixels !== undefined && maxPixels <= PDF_RASTER_LIMIT_PRESETS.scanCleanupConversionTonal.maxPixels) {
        return 'scanCleanupConversionTonal';
    }
    return 'scanCleanupConversionBw';
}

function resolveEffectiveBounds(
    requestedPreset: TScanCleanupRasterLimitPreset | undefined,
    limits: IScanCleanupRasterRenderLimits | undefined,
): { maxPixels: number; maxDimensionPx: number; preset: TPdfRasterLimitPresetName } {
    const preset = resolveLimitPresetName(requestedPreset, limits);
    const presetConfig = PDF_RASTER_LIMIT_PRESETS[preset];
    const maxPixels = Math.min(presetConfig.maxPixels, limits?.maxPixels ?? presetConfig.maxPixels, SCAN_CLEANUP_MAX_BILEVEL_PIXELS);
    const maxDimensionPx = Math.min(
        presetConfig.maxDimensionPx,
        limits?.maxDimensionPx ?? presetConfig.maxDimensionPx,
        SCAN_CLEANUP_MAX_DIMENSION_PX,
    );
    return { maxPixels, maxDimensionPx, preset };
}

function assertExpectedDimensionsWithinBounds(
    widthPx: number,
    heightPx: number,
    maxPixels: number,
    maxDimensionPx: number,
    context: string,
) {
    if (
        !Number.isSafeInteger(widthPx) ||
        !Number.isSafeInteger(heightPx) ||
        widthPx < 1 ||
        heightPx < 1 ||
        widthPx > maxDimensionPx ||
        heightPx > maxDimensionPx ||
        widthPx * heightPx > maxPixels
    ) {
        throw new ScanCleanupHostRasterError(
            'RASTER_TOO_LARGE',
            `Scan cleanup ${context} dimensions ${String(widthPx)}x${String(heightPx)} exceed limits (${String(maxDimensionPx)}px / ${String(maxPixels)} pixels)`,
        );
    }
}

interface IComplexityCacheEntry {
    hasTransparencyGroup: boolean;
    inventoryComplete: boolean;
    largestImagesDecodedBytes: readonly [number, number];
}

const i1ComplexityCache = new Map<string, IComplexityCacheEntry>();

function recordComplexityCache(key: string, entry: IComplexityCacheEntry) {
    i1ComplexityCache.delete(key);
    i1ComplexityCache.set(key, entry);
    while (i1ComplexityCache.size > I1_COMPLEXITY_CACHE_MAX_ENTRIES) {
        const oldest = i1ComplexityCache.keys().next().value;
        if (oldest === undefined) {
            break;
        }
        i1ComplexityCache.delete(oldest);
    }
}

export async function resolveScanCleanupPageComplexityFromI1(input: {
    sourcePdfPath: string;
    sourceWitness: IFileIdentity;
    pageNumber: number;
    pagePixels: number;
    pageOpsWasmPath: string | null;
    runPageOps: TRunDesktopPageOps;
    brokerRun?: IJobBrokerRunContext | undefined;
    onTerminationProof?: TTerminationProofSink | undefined;
    signal?: AbortSignal | undefined;
}): Promise<IPdfRasterPageComplexity> {
    if (input.pageOpsWasmPath === null) {
        return {
            pagePixels: input.pagePixels,
            hasTransparencyGroup: true,
            inventoryComplete: false,
            largestImagesDecodedBytes: [0, 0],
        };
    }
    const cacheKey = `${input.sourcePdfPath}\u0000${input.sourceWitness.dev}:${input.sourceWitness.ino}:${input.sourceWitness.size}:${input.sourceWitness.mtimeNs}\u0000${String(input.pageNumber)}`;
    const cached = i1ComplexityCache.get(cacheKey);
    if (cached !== undefined) {
        i1ComplexityCache.delete(cacheKey);
        i1ComplexityCache.set(cacheKey, cached);
        return {
            pagePixels: input.pagePixels,
            ...cached,
        };
    }
    try {
        const scopedBrokerRun = chainJobBrokerRunContext(input.brokerRun, input.onTerminationProof);
        const parsed = await input.runPageOps(
            input.pageOpsWasmPath,
            { kind: 'inspectScanCleanupPdf', inputPath: input.sourcePdfPath, selector: { kind: 'pages', pages: [input.pageNumber] } },
            {
                timeoutMs: I1_COMPLEXITY_TIMEOUT_MS,
                maxResponseBytes: I1_COMPLEXITY_MAX_RESPONSE_BYTES,
                commandLabel: `evb-pdf-page-ops(scan-cleanup-complexity,page=${String(input.pageNumber)})`,
                ...(input.signal === undefined ? {} : { signal: input.signal }),
                ...(scopedBrokerRun !== undefined
                    ? { brokerRun: scopedBrokerRun }
                    : input.onTerminationProof === undefined
                      ? {}
                      : { onTerminationProof: input.onTerminationProof }),
            },
        );
        if (!Array.isArray(parsed.pages)) {
            throw new Error('Invalid inspect-scan-cleanup-pdf response');
        }
        const page = parsed.pages.find((entry) => isRecord(entry) && entry.pageNumber === input.pageNumber);
        if (!isRecord(page)) {
            throw new Error(`inspect-scan-cleanup-pdf omitted page ${String(input.pageNumber)}`);
        }
        const inventoryComplete = page.rasterInventoryComplete === true;
        const rasterUses = Array.isArray(page.rasterUses) ? page.rasterUses : [];
        let hasTransparencyGroup = !inventoryComplete;
        const imageBytes: number[] = [];
        for (const use of rasterUses) {
            if (!isRecord(use)) {
                continue;
            }
            if (use.inSoftMaskGroup === true || use.kind === 'smask') {
                hasTransparencyGroup = true;
            }
            const w = typeof use.widthPx === 'number' && Number.isFinite(use.widthPx) && use.widthPx > 0 ? Math.trunc(use.widthPx) : 0;
            const h = typeof use.heightPx === 'number' && Number.isFinite(use.heightPx) && use.heightPx > 0 ? Math.trunc(use.heightPx) : 0;
            if (w > 0 && h > 0) {
                imageBytes.push(w * h * 4);
            }
        }
        imageBytes.sort((a, b) => b - a);
        const entry: IComplexityCacheEntry = {
            hasTransparencyGroup,
            inventoryComplete,
            largestImagesDecodedBytes: [imageBytes[0] ?? 0, imageBytes[1] ?? 0],
        };
        recordComplexityCache(cacheKey, entry);
        return {
            pagePixels: input.pagePixels,
            ...entry,
        };
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined || input.signal?.aborted || isAbortError(error)) {
            throw error;
        }
        return {
            pagePixels: input.pagePixels,
            hasTransparencyGroup: true,
            inventoryComplete: false,
            largestImagesDecodedBytes: [0, 0],
        };
    }
}

interface IOp47Report {
    status: 'rendered' | 'unsupported';
    format?: string;
    width?: number;
    height?: number;
    compatibility?: 'exact' | 'near';
    byteLength?: number;
    reason?: string;
}

function parseOp47Report(parsed: Readonly<Record<string, unknown>>): IOp47Report | null {
    if (parsed.status === 'unsupported') {
        return {
            status: 'unsupported',
            ...(typeof parsed.reason === 'string' ? { reason: parsed.reason } : {}),
        };
    }
    if (
        parsed.status !== 'rendered' ||
        parsed.format !== 'ppm' ||
        typeof parsed.width !== 'number' ||
        typeof parsed.height !== 'number' ||
        typeof parsed.byteLength !== 'number' ||
        (parsed.compatibility !== 'exact' && parsed.compatibility !== 'near')
    ) {
        return null;
    }
    return {
        status: 'rendered',
        format: parsed.format,
        width: parsed.width,
        height: parsed.height,
        compatibility: parsed.compatibility,
        byteLength: parsed.byteLength,
    };
}

async function moveOrCopyFile(sourcePath: string, destinationPath: string) {
    try {
        await rename(sourcePath, destinationPath);
    } catch (error) {
        if (!isErrnoException(error) || error.code !== 'EXDEV') {
            throw error;
        }
        await copyFile(sourcePath, destinationPath);
        await rm(sourcePath, { force: true }).catch(() => undefined);
    }
}

async function publishVerifiedP6Output(input: {
    ppmPath: string;
    outputPath: string;
    format: 'ppm' | 'png';
    expectedWidthPx: number;
    expectedHeightPx: number;
    maxPixels: number;
    maxDimensionPx: number;
    signal?: AbortSignal | undefined;
}): Promise<{ width: number; height: number }> {
    const dims = await readPpmDimensions(input.ppmPath);
    if (dims.width !== input.expectedWidthPx || dims.height !== input.expectedHeightPx) {
        throw new ScanCleanupHostRasterError(
            'HOST_RASTER_FAILED',
            `Scan cleanup raster output ${String(dims.width)}x${String(dims.height)} does not match expected ${String(input.expectedWidthPx)}x${String(input.expectedHeightPx)}`,
        );
    }
    assertExpectedDimensionsWithinBounds(dims.width, dims.height, input.maxPixels, input.maxDimensionPx, 'rendered raster');
    input.signal?.throwIfAborted();
    if (input.format === 'ppm') {
        await moveOrCopyFile(input.ppmPath, input.outputPath);
    } else {
        await writePngFromPpm(input.ppmPath, input.outputPath, {
            maxPixels: input.maxPixels,
            maxDimensionPx: input.maxDimensionPx,
            ...(input.signal === undefined ? {} : { signal: input.signal }),
        });
        await rm(input.ppmPath, { force: true }).catch(() => undefined);
    }
    return {
        width: dims.width,
        height: dims.height,
    };
}

/**
 * Probes one PDF page's canonical box, rotation, and UserUnit through
 * `pdfRasterHost`'s bounded `probePage` request. Declines pages without a
 * trustworthy grid with typed `UNPROVABLE_PAGE_GRID`.
 */
export async function probeScanCleanupHostPageGeometry(
    input: Parameters<TScanCleanupProbePageGeometry>[0],
    options?: Pick<IScanCleanupHostRasterOptions, 'brokerRun' | 'onTerminationProof' | 'scratchRoot' | 'openRasterJob' | 'sharedHostJob'>,
): Promise<IScanCleanupRasterPageProbeResult> {
    if (!Number.isSafeInteger(input.pageNumber) || input.pageNumber < 1) {
        throw new ScanCleanupHostRasterError(
            'UNPROVABLE_PAGE_GRID',
            `Scan cleanup page probe requires a positive 1-based page number (got ${String(input.pageNumber)})`,
        );
    }
    input.signal?.throwIfAborted();
    const timeoutMs = input.deadlineMs ?? SCAN_CLEANUP_HOST_RASTER_TIMEOUT_MS;
    const executeProbe = async (job: IPdfRasterJob): Promise<IScanCleanupRasterPageProbeResult> => {
        if (typeof job.probePage !== 'function') {
            throw new ScanCleanupHostRasterError('UNPROVABLE_PAGE_GRID', 'PDF raster host does not support page geometry probing');
        }
        const probed = await job.probePage({
            page: input.pageNumber,
            timeoutMs,
            ...(input.signal === undefined ? {} : { signal: input.signal }),
        });
        const [x0, y0, x1, y1] = probed.view;
        const widthPoints = x1 - x0;
        const heightPoints = y1 - y0;
        if (
            !Number.isFinite(x0) ||
            !Number.isFinite(y0) ||
            !Number.isFinite(widthPoints) ||
            !Number.isFinite(heightPoints) ||
            widthPoints <= 0 ||
            heightPoints <= 0 ||
            !Number.isFinite(probed.userUnit) ||
            probed.userUnit <= 0
        ) {
            throw new ScanCleanupHostRasterError(
                'UNPROVABLE_PAGE_GRID',
                `PDF page ${String(input.pageNumber)} returned an untrustworthy geometry grid`,
            );
        }
        const rotation = normalizePdfPageRotation(probed.rotate);
        return {
            pageNumber: input.pageNumber,
            box: {
                xPoints: x0,
                yPoints: y0,
                widthPoints,
                heightPoints,
            },
            rotation,
            userUnit: normalizePdfUserUnit(probed.userUnit),
        };
    };

    if (options?.sharedHostJob !== undefined) {
        try {
            return await executeProbe(options.sharedHostJob);
        } catch (error) {
            throw normalizeUnprovenTerminationError(error);
        }
    }

    const openJob = options?.openRasterJob ?? openPdfRasterJob;
    const scopedBrokerRun = chainJobBrokerRunContext(options?.brokerRun, options?.onTerminationProof);
    const expectedSourceWitness = toFileIdentity(input.sourceWitness);
    let job: IPdfRasterJob | null = null;
    try {
        job = await openJob({
            sourcePath: input.sourcePdfPath,
            ...(input.sourceRevision === undefined ? {} : { revisionId: input.sourceRevision }),
            ...(expectedSourceWitness === undefined ? {} : { expectedSourceWitness }),
            ...(scopedBrokerRun === undefined ? {} : { brokerRun: scopedBrokerRun }),
            ...(options?.scratchRoot === undefined ? {} : { scratchRoot: options.scratchRoot }),
            limitPreset: 'scanCleanupBasePreview',
            ...(input.signal === undefined ? {} : { signal: input.signal }),
        });
        const result = await executeProbe(job);
        const activeJob = job;
        job = null;
        await activeJob.close({ keepStagedOutputs: false, reason: 'Scan cleanup page geometry probe completed' });
        return result;
    } catch (error) {
        let closeError: unknown;
        if (job !== null) {
            try {
                await job.close({ keepStagedOutputs: false, reason: getErrorMessage(error) });
            } catch (teardownError) {
                closeError = teardownError;
            }
            job = null;
        }
        if (closeError !== undefined) {
            throw normalizeUnprovenTerminationError(closeError);
        }
        if (error instanceof ScanCleanupHostRasterError) {
            throw error;
        }
        const normalized = normalizeUnprovenTerminationError(error);
        if (getUnprovenNativeTerminationDetail(normalized) !== undefined || input.signal?.aborted || isAbortError(normalized)) {
            throw normalized;
        }
        throw new ScanCleanupHostRasterError(
            'UNPROVABLE_PAGE_GRID',
            `Could not prove geometry grid for page ${String(input.pageNumber)}: ${getErrorMessage(normalized)}`,
            { cause: normalized },
        );
    }
}

function buildPlanFromExplicitBox(input: {
    box: IScanCleanupRasterBox;
    rotation: TScanCleanupQuarterRotation;
    userUnit: number;
    physicalDpi: number;
    renderBox: 'cropbox' | 'mediabox';
    grid: 'cropbox' | 'mediabox' | 'mediabox-slice';
    offCropMediaBox: boolean;
}): IScanCleanupHostPageGeometryPlan {
    const dims = resolvePdfRasterDimensions(
        {
            widthPoints: input.box.widthPoints,
            heightPoints: input.box.heightPoints,
            rotation: input.rotation,
            userUnit: input.userUnit,
        },
        input.physicalDpi,
    );
    return {
        grid: input.grid,
        renderBox: input.renderBox,
        box: input.box,
        fullGridWidthPx: dims.widthPx,
        fullGridHeightPx: dims.heightPx,
        expectedWidthPx: dims.widthPx,
        expectedHeightPx: dims.heightPx,
        rotation: input.rotation,
        userUnit: input.userUnit,
        physicalDpi: input.physicalDpi,
        offCropMediaBox: input.offCropMediaBox,
    };
}

function isDefaultOp47PaintPolicy(paintPolicy: IScanCleanupRasterPaintPolicy): boolean {
    return (
        paintPolicy.annotations === 'disable' &&
        paintPolicy.layerPolicy === 'pdf-default' &&
        paintPolicy.intent === 'display' &&
        paintPolicy.channels === 3
    );
}

function doesOp47FitBrokerLease(scopedBrokerRun: IJobBrokerRunContext | undefined, expectedPixels: number): boolean {
    const activeLease = getActiveJobBrokerLease(scopedBrokerRun);
    const op47EstimatedBytes = OP47_BASE_RESIDENT_BYTES + expectedPixels * OP47_BYTES_PER_PIXEL;
    return activeLease === undefined || op47EstimatedBytes <= activeLease.resources.estimatedResidentBytes;
}

function resolveOp47MaxSourceImagePixels(
    scopedBrokerRun: IJobBrokerRunContext | undefined,
    expectedPixels: number,
    boundsMaxPixels: number,
): number {
    const target = Math.min(
        SCAN_CLEANUP_MAX_BILEVEL_PIXELS,
        Math.max(boundsMaxPixels, expectedPixels, OP47_DEFAULT_MAX_SOURCE_IMAGE_PIXELS),
    );
    const activeLease = getActiveJobBrokerLease(scopedBrokerRun);
    if (activeLease === undefined) {
        return target;
    }
    const availableForSource =
        activeLease.resources.estimatedResidentBytes - OP47_BASE_RESIDENT_BYTES - expectedPixels * OP47_OUTPUT_BYTES_PER_PIXEL;
    if (availableForSource <= 0) {
        return expectedPixels;
    }
    const maxSourceFittingLease = Math.floor(availableForSource / OP47_SOURCE_BYTES_PER_PIXEL);
    return Math.max(expectedPixels, Math.min(target, maxSourceFittingLease));
}

/**
 * Probes which raster backend (`'exact-scan'` vs `'host'`) will execute for a
 * single Scan Cleanup plane without full-page rendering.
 *
 * Returns `'host'` immediately when deterministic Op 47 preconditions fail
 * (missing Wasm, non-unit `/UserUnit`, non-default paint policy, or lease
 * memory ceiling). Otherwise probes Op 47 with a 1-pixel slice (`width: 1`,
 * `height: 1`) using the plane's exact DPI, render box, and pixel budget.
 * Propagates K1 unproven termination and caller aborts immediately; returns
 * `null` on recoverable errors/timeouts so checkpoint resume declines reuse.
 */
export async function resolveScanCleanupHostExpectedRasterBackend(
    input: Parameters<TScanCleanupResolveExpectedRasterBackend>[0],
    options?: Pick<
        IScanCleanupHostRasterOptions,
        'brokerRun' | 'onTerminationProof' | 'scratchRoot' | 'pageOpsWasmPath' | 'paintPolicy' | 'runPageOps' | 'op47SessionPool'
    >,
): Promise<TScanCleanupRasterBackend | null> {
    input.signal?.throwIfAborted();
    if (!Number.isSafeInteger(input.pageNumber) || input.pageNumber < 1 || !Number.isFinite(input.physicalDpi) || input.physicalDpi <= 0) {
        return null;
    }

    const paintPolicy: IScanCleanupRasterPaintPolicy = {
        ...SCAN_CLEANUP_HOST_RASTER_PAINT_POLICY,
        ...options?.paintPolicy,
        whiteRgb: [255, 255, 255],
    };
    const pageOpsWasmPath = options?.pageOpsWasmPath === undefined ? resolveNativePageOpsPath() : options.pageOpsWasmPath;
    if (pageOpsWasmPath === null || pageOpsWasmPath === undefined || !isDefaultOp47PaintPolicy(paintPolicy)) {
        return 'host';
    }

    const bounds = resolveEffectiveBounds(input.limitPreset, input.limits);
    let expectedPixels: number;
    let op47RenderBox: 'cropBox' | 'mediaBox';
    let op47Dpi = input.physicalDpi;
    let probeSlice: { x: number; y: number; width: number; height: number } = { x: 0, y: 0, width: 1, height: 1 };

    if (input.pageGeometry !== undefined) {
        let plan: IScanCleanupHostPageGeometryPlan;
        let composed: ReturnType<typeof composeScanCleanupHostRasterRoi>;
        try {
            const renderBox = input.pageGeometry.renderBox === 'mediabox' ? ('mediabox' as const) : ('cropbox' as const);
            plan = resolveScanCleanupHostPageGeometry(input.pageGeometry, input.physicalDpi, renderBox);
            if (plan.userUnit !== 1) {
                return 'host';
            }
            composed = composeScanCleanupHostRasterRoi(plan, undefined);
        } catch {
            return null;
        }
        const expectedWidthPx = composed.expectedWidthPx;
        const expectedHeightPx = composed.expectedHeightPx;
        if (
            !Number.isSafeInteger(expectedWidthPx) ||
            !Number.isSafeInteger(expectedHeightPx) ||
            expectedWidthPx < 1 ||
            expectedHeightPx < 1 ||
            expectedWidthPx > bounds.maxDimensionPx ||
            expectedHeightPx > bounds.maxDimensionPx ||
            expectedWidthPx * expectedHeightPx > bounds.maxPixels
        ) {
            return null;
        }
        expectedPixels = expectedWidthPx * expectedHeightPx;
        op47RenderBox = plan.grid === 'cropbox' ? 'cropBox' : 'mediaBox';
        op47Dpi = plan.physicalDpi;
        if (composed.region !== undefined) {
            probeSlice = { x: composed.region.x, y: composed.region.y, width: 1, height: 1 };
        }
    } else {
        const expectedWidthPx = input.limits.expectedWidthPx;
        const expectedHeightPx = input.limits.expectedHeightPx;
        if (
            !Number.isSafeInteger(expectedWidthPx) ||
            !Number.isSafeInteger(expectedHeightPx) ||
            expectedWidthPx < 1 ||
            expectedHeightPx < 1 ||
            expectedWidthPx > bounds.maxDimensionPx ||
            expectedHeightPx > bounds.maxDimensionPx ||
            expectedWidthPx * expectedHeightPx > bounds.maxPixels
        ) {
            return null;
        }
        expectedPixels = expectedWidthPx * expectedHeightPx;
        op47RenderBox = 'cropBox';
    }

    const scopedBrokerRun = chainJobBrokerRunContext(options?.brokerRun, options?.onTerminationProof);
    if (!doesOp47FitBrokerLease(scopedBrokerRun, expectedPixels)) {
        return 'host';
    }

    const runPageOps = options?.runPageOps ?? runDesktopPageOpsWasm;
    const scratchBase = options?.scratchRoot ?? tmpdir();
    await mkdir(scratchBase, { recursive: true });
    const op47TempPath = join(scratchBase, `.scan-cleanup-op47-probe-${String(input.pageNumber)}-${randomUUID()}.ppm`);
    let op47Unproven = false;
    let op47Proof: Promise<boolean> | undefined;
    const trackOp47Proof: TTerminationProofSink = (proof) => {
        op47Proof = proof;
        options?.onTerminationProof?.(proof);
    };
    const op47BrokerRun = chainJobBrokerRunContext(options?.brokerRun, trackOp47Proof);
    const sessionLease = options?.op47SessionPool?.acquire(pageOpsWasmPath, input.sourcePdfPath);
    let sessionFailed = false;
    try {
        const op47MaxPixels = Math.min(bounds.maxPixels, expectedPixels);
        const op47MaxSourceImagePixels = resolveOp47MaxSourceImagePixels(scopedBrokerRun, expectedPixels, bounds.maxPixels);
        const op47Payload = {
            pageNumber: input.pageNumber,
            dpi: op47Dpi,
            renderBox: op47RenderBox,
            includeAnnotations: false,
            preferNativeSamples: true,
            slice: probeSlice,
            maxPixels: op47MaxPixels,
            ...(op47MaxSourceImagePixels > op47MaxPixels ? { maxSourceImagePixels: op47MaxSourceImagePixels } : {}),
        };
        const op47Result = await runPageOps(
            pageOpsWasmPath,
            {
                kind: 'renderScanCleanupRaster',
                inputPath: input.sourcePdfPath,
                outputPath: op47TempPath,
                instructions: op47Payload,
                ...(sessionLease === undefined ? {} : { sessionId: sessionLease.sessionId }),
            },
            {
                timeoutMs: SCAN_CLEANUP_HOST_RASTER_TIMEOUT_MS,
                maxResponseBytes: 64 * 1024,
                commandLabel: `evb-pdf-page-ops(probe-scan-cleanup-raster,page=${String(input.pageNumber)},dpi=${String(op47Dpi)})`,
                ...(input.signal === undefined ? {} : { signal: input.signal }),
                ...(op47BrokerRun !== undefined ? { brokerRun: op47BrokerRun } : { onTerminationProof: trackOp47Proof }),
            },
        );
        const report = parseOp47Report(op47Result.report);
        if (report === null) {
            return null;
        }
        if (report.status === 'rendered' && report.compatibility === 'exact' && report.width === 1 && report.height === 1) {
            return 'exact-scan';
        }
        return 'host';
    } catch (error) {
        sessionFailed = true;
        const normalized = normalizeUnprovenTerminationError(error);
        if (getUnprovenNativeTerminationDetail(normalized) !== undefined) {
            op47Unproven = true;
            void op47Proof?.then((proven) => (proven ? rm(op47TempPath, { force: true }).catch(() => undefined) : undefined));
            throw normalized;
        }
        if (input.signal?.aborted || isAbortError(normalized)) {
            throw normalized;
        }
        if (hasNativeErrorCode(normalized) && DETERMINISTIC_OP47_DECLINE_ERROR_CODES.has(normalized.code)) {
            return 'host';
        }
        return null;
    } finally {
        sessionLease?.release(sessionFailed);
        if (!op47Unproven) {
            await rm(op47TempPath, { force: true }).catch(() => undefined);
        }
    }
}

export type TScanCleanupExactOp47P6Result =
    | {
          status: 'rendered';
          width: number;
          height: number;
          byteLength: number;
      }
    | {
          status: 'declined';
          reason: string;
      };

/**
 * Shared bounded Op 47 (`render-scan-cleanup-raster`) eligibility check,
 * execution, and exact-P6 verification used by both final conversion and the
 * thin native preview source-plane reader.
 */
export async function tryRenderScanCleanupExactOp47P6(input: {
    sourcePdfPath: string;
    pageNumber: number;
    plan: IScanCleanupHostPageGeometryPlan;
    composed: ReturnType<typeof composeScanCleanupHostRasterRoi>;
    maxPixels: number;
    maxDimensionPx: number;
    annotations?: 'include' | 'exclude' | undefined;
    paintPolicy?: Partial<IScanCleanupRasterPaintPolicy> | undefined;
    outputPath: string;
    timeoutMs?: number | undefined;
    pageOpsWasmPath?: string | null | undefined;
    runPageOps?: TRunDesktopPageOps | undefined;
    brokerRun?: IJobBrokerRunContext | undefined;
    onTerminationProof?: TTerminationProofSink | undefined;
    signal?: AbortSignal | undefined;
    log?: TScanCleanupLog | undefined;
    op47SessionPool?: IScanCleanupOp47SessionPool | undefined;
}): Promise<TScanCleanupExactOp47P6Result> {
    input.signal?.throwIfAborted();
    const paintPolicy: IScanCleanupRasterPaintPolicy = {
        ...SCAN_CLEANUP_HOST_RASTER_PAINT_POLICY,
        ...input.paintPolicy,
        whiteRgb: [255, 255, 255],
    };
    const pageOpsWasmPath = input.pageOpsWasmPath === undefined ? resolveNativePageOpsPath() : input.pageOpsWasmPath;
    if (pageOpsWasmPath === null || pageOpsWasmPath === undefined) {
        return { status: 'declined', reason: 'page-ops-unavailable' };
    }
    if (input.plan.userUnit !== 1) {
        return { status: 'declined', reason: 'non-unit-user-unit' };
    }
    if (input.annotations === 'include') {
        return { status: 'declined', reason: 'annotations-enabled' };
    }
    if (!isDefaultOp47PaintPolicy(paintPolicy)) {
        return { status: 'declined', reason: 'non-default-paint-policy' };
    }
    const expectedWidthPx = input.composed.expectedWidthPx;
    const expectedHeightPx = input.composed.expectedHeightPx;
    assertExpectedDimensionsWithinBounds(expectedWidthPx, expectedHeightPx, input.maxPixels, input.maxDimensionPx, 'planned raster');
    const expectedPixels = expectedWidthPx * expectedHeightPx;
    const scopedBrokerRun = chainJobBrokerRunContext(input.brokerRun, input.onTerminationProof);
    if (!doesOp47FitBrokerLease(scopedBrokerRun, expectedPixels)) {
        return { status: 'declined', reason: 'broker-lease-memory-bound' };
    }

    const runPageOps = input.runPageOps ?? runDesktopPageOpsWasm;
    const timeoutMs = input.timeoutMs ?? SCAN_CLEANUP_HOST_RASTER_TIMEOUT_MS;
    await mkdir(dirname(input.outputPath), { recursive: true });
    let op47Unproven = false;
    let op47KeepOutput = false;
    let op47Proof: Promise<boolean> | undefined;
    const trackOp47Proof: TTerminationProofSink = (proof) => {
        op47Proof = proof;
        input.onTerminationProof?.(proof);
    };
    const op47BrokerRun = chainJobBrokerRunContext(input.brokerRun, trackOp47Proof);
    const sessionLease = input.op47SessionPool?.acquire(pageOpsWasmPath, input.sourcePdfPath);
    let sessionFailed = false;
    try {
        const op47MaxPixels = Math.min(input.maxPixels, expectedPixels);
        const op47MaxSourceImagePixels = resolveOp47MaxSourceImagePixels(scopedBrokerRun, expectedPixels, input.maxPixels);
        const op47Payload = {
            pageNumber: input.pageNumber,
            dpi: input.plan.physicalDpi,
            renderBox: input.plan.grid === 'cropbox' ? ('cropBox' as const) : ('mediaBox' as const),
            includeAnnotations: false,
            preferNativeSamples: true,
            ...(input.composed.region === undefined ? {} : { slice: input.composed.region }),
            maxPixels: op47MaxPixels,
            ...(op47MaxSourceImagePixels > op47MaxPixels ? { maxSourceImagePixels: op47MaxSourceImagePixels } : {}),
        };
        const op47Result = await runPageOps(
            pageOpsWasmPath,
            {
                kind: 'renderScanCleanupRaster',
                inputPath: input.sourcePdfPath,
                outputPath: input.outputPath,
                instructions: op47Payload,
                ...(sessionLease === undefined ? {} : { sessionId: sessionLease.sessionId }),
            },
            {
                timeoutMs,
                maxResponseBytes: 64 * 1024,
                commandLabel: `evb-pdf-page-ops(render-scan-cleanup-raster,page=${String(input.pageNumber)},dpi=${String(input.plan.physicalDpi)})`,
                ...(input.signal === undefined ? {} : { signal: input.signal }),
                ...(op47BrokerRun !== undefined ? { brokerRun: op47BrokerRun } : { onTerminationProof: trackOp47Proof }),
            },
        );
        const report = parseOp47Report(op47Result.report);
        if (report === null) {
            return { status: 'declined', reason: 'invalid-op47-report' };
        }
        if (report.status === 'unsupported') {
            return { status: 'declined', reason: report.reason ?? 'unsupported' };
        }
        if (report.compatibility !== 'exact') {
            return { status: 'declined', reason: `compatibility-${report.compatibility}` };
        }
        if (report.width !== expectedWidthPx || report.height !== expectedHeightPx) {
            return { status: 'declined', reason: 'dimension-mismatch' };
        }
        const fileStat = await stat(input.outputPath);
        if (fileStat.size !== report.byteLength) {
            return { status: 'declined', reason: 'byte-length-mismatch' };
        }
        const dims = await readPpmDimensions(input.outputPath);
        if (dims.width !== expectedWidthPx || dims.height !== expectedHeightPx) {
            return { status: 'declined', reason: 'ppm-header-mismatch' };
        }
        assertExpectedDimensionsWithinBounds(dims.width, dims.height, input.maxPixels, input.maxDimensionPx, 'rendered raster');
        op47KeepOutput = true;
        return {
            status: 'rendered',
            width: dims.width,
            height: dims.height,
            byteLength: fileStat.size,
        };
    } catch (error) {
        sessionFailed = true;
        const normalized = normalizeUnprovenTerminationError(error);
        if (getUnprovenNativeTerminationDetail(normalized) !== undefined) {
            op47Unproven = true;
            void op47Proof?.then((proven) => (proven ? rm(input.outputPath, { force: true }).catch(() => undefined) : undefined));
            throw normalized;
        }
        if (input.signal?.aborted || isAbortError(normalized)) {
            throw normalized;
        }
        const reason = getErrorMessage(normalized);
        input.log?.('debug', `Exact scan raster kernel declined page ${String(input.pageNumber)} (${reason})`);
        return { status: 'declined', reason };
    } finally {
        sessionLease?.release(sessionFailed);
        if (!op47KeepOutput && !op47Unproven) {
            await rm(input.outputPath, { force: true }).catch(() => undefined);
        }
    }
}

/**
 * Renders one Scan Cleanup page (or top-left device pixel ROI) into a verified
 * P6 PPM or streamed PNG using the browser-identical routing rule:
 *   1. Try page-ops Op 47 (`render-scan-cleanup-raster`); use its output ONLY
 *      when `compatibility === 'exact'` and dimensions match.
 *   2. Otherwise render via `pdfRasterHost` (`intent: 'display'`,
 *      `annotations: 'disable'`, `layerPolicy: 'pdf-default'`, `channels: 3`),
 *      using `createPdfDerivedView({kind: 'remove-crop'})` when off-crop
 *      MediaBox pixels are requested.
 */
export async function renderScanCleanupHostPage(
    request: IScanCleanupRasterRenderRequest,
    options?: IScanCleanupHostRasterOptions,
): Promise<IScanCleanupRasterRenderResult> {
    request.signal?.throwIfAborted();
    if (!Number.isSafeInteger(request.pageNumber) || request.pageNumber < 1) {
        throw new ScanCleanupHostRasterError(
            'UNPROVABLE_PAGE_GRID',
            `Scan cleanup render requires a positive 1-based page number (got ${String(request.pageNumber)})`,
        );
    }
    if (!Number.isFinite(request.physicalDpi) || request.physicalDpi <= 0) {
        throw new ScanCleanupHostRasterError(
            'UNPROVABLE_PAGE_GRID',
            `Scan cleanup render requires a positive finite physical DPI (got ${String(request.physicalDpi)})`,
        );
    }

    const paintPolicy: IScanCleanupRasterPaintPolicy = {
        ...SCAN_CLEANUP_HOST_RASTER_PAINT_POLICY,
        ...options?.paintPolicy,
        whiteRgb: [255, 255, 255],
    };
    const runPageOps = options?.runPageOps ?? runDesktopPageOpsWasm;
    const openJob = options?.openRasterJob ?? openPdfRasterJob;
    const createDerived = options?.createDerivedView ?? createPdfDerivedView;
    const pageOpsWasmPath = options?.pageOpsWasmPath === undefined ? resolveNativePageOpsPath() : options.pageOpsWasmPath;
    const combinedProofSink = mergeTerminationProofSinks(options?.onTerminationProof, request.onTerminationProof);
    const scopedBrokerRun = chainJobBrokerRunContext(options?.brokerRun, combinedProofSink);
    const timeoutMs = request.deadlineMs ?? SCAN_CLEANUP_HOST_RASTER_TIMEOUT_MS;
    const bounds = resolveEffectiveBounds(request.limitPreset, request.limits);

    await request.assertRevisionCurrent?.();
    const observedWitness = await readFileIdentity(request.sourcePdfPath);
    if (observedWitness === null) {
        throw new ScanCleanupHostRasterError('SOURCE_REPLACED', `Scan cleanup source PDF does not exist: ${request.sourcePdfPath}`);
    }
    const expectedWitness = toFileIdentity(request.sourceWitness);
    if (expectedWitness !== undefined && !isSameFileIdentity(observedWitness, expectedWitness)) {
        throw new ScanCleanupHostRasterError('SOURCE_REPLACED', 'Scan cleanup source witness does not match pinned revision');
    }
    const pinnedWitness = expectedWitness ?? observedWitness;

    let plan: IScanCleanupHostPageGeometryPlan;
    if (request.box !== undefined) {
        const rotation = normalizePdfPageRotation(request.rotation ?? request.pageGeometry?.rotation ?? 0);
        const userUnit = normalizePdfUserUnit(request.userUnit ?? request.pageGeometry?.userUnit);
        const renderBox = request.renderBox ?? (request.pageGeometry?.renderBox === 'mediabox' ? 'mediabox' : 'cropbox');
        const grid = request.grid ?? (renderBox === 'mediabox' ? 'mediabox' : 'cropbox');
        plan = buildPlanFromExplicitBox({
            box: request.box,
            rotation,
            userUnit,
            physicalDpi: request.physicalDpi,
            renderBox,
            grid,
            offCropMediaBox: renderBox === 'mediabox' && request.pageGeometry?.cropWidthPoints !== undefined,
        });
    } else if (request.pageGeometry !== undefined) {
        plan = resolveScanCleanupHostPageGeometry(request.pageGeometry, request.physicalDpi, request.renderBox);
    } else {
        // Incomplete metadata uses `probePage`; never forward guessed `popplerDpi` or `-scale-to`.
        const probed = await probeScanCleanupHostPageGeometry(
            {
                sourcePdfPath: request.sourcePdfPath,
                sourceRevision: request.sourceRevision,
                sourceWitness: pinnedWitness,
                pageNumber: request.pageNumber,
                deadlineMs: timeoutMs,
                signal: request.signal,
                log: request.log,
            },
            {
                brokerRun: scopedBrokerRun,
                onTerminationProof: combinedProofSink,
                scratchRoot: options?.scratchRoot,
                openRasterJob: openJob,
                sharedHostJob: options?.sharedHostJob,
            },
        );
        let effectiveDpi = request.physicalDpi;
        if (request.limits?.scaleToFitPx !== undefined) {
            const initialDims = resolvePdfRasterDimensions(
                {
                    widthPoints: probed.box.widthPoints,
                    heightPoints: probed.box.heightPoints,
                    rotation: probed.rotation,
                    userUnit: probed.userUnit,
                },
                effectiveDpi,
            );
            const longerSide = Math.max(initialDims.widthPx, initialDims.heightPx);
            if (longerSide > request.limits.scaleToFitPx) {
                effectiveDpi = Math.max(1, (effectiveDpi * request.limits.scaleToFitPx) / longerSide);
            }
        }
        plan = buildPlanFromExplicitBox({
            box: probed.box,
            rotation: probed.rotation,
            userUnit: probed.userUnit,
            physicalDpi: effectiveDpi,
            renderBox: request.renderBox ?? 'cropbox',
            grid: request.renderBox === 'mediabox' ? 'mediabox' : 'cropbox',
            offCropMediaBox: false,
        });
    }

    const composed = composeScanCleanupHostRasterRoi(plan, request.roi);
    const expectedWidthPx = composed.expectedWidthPx;
    const expectedHeightPx = composed.expectedHeightPx;
    assertExpectedDimensionsWithinBounds(expectedWidthPx, expectedHeightPx, bounds.maxPixels, bounds.maxDimensionPx, 'planned raster');

    const expectedPixels = expectedWidthPx * expectedHeightPx;
    await mkdir(dirname(request.outputPath), { recursive: true });

    const scratchBase = options?.scratchRoot ?? dirname(request.outputPath);
    const op47TempPath = join(scratchBase, `.scan-cleanup-op47-${String(request.pageNumber)}-${randomUUID()}.ppm`);
    const op47Outcome = await tryRenderScanCleanupExactOp47P6({
        sourcePdfPath: request.sourcePdfPath,
        pageNumber: request.pageNumber,
        plan,
        composed,
        maxPixels: bounds.maxPixels,
        maxDimensionPx: bounds.maxDimensionPx,
        annotations: request.annotations,
        paintPolicy,
        outputPath: op47TempPath,
        timeoutMs,
        pageOpsWasmPath,
        runPageOps,
        brokerRun: options?.brokerRun,
        onTerminationProof: combinedProofSink,
        signal: request.signal,
        log: request.log,
        ...(options?.op47SessionPool === undefined ? {} : { op47SessionPool: options.op47SessionPool }),
    });
    if (op47Outcome.status === 'rendered') {
        try {
            const published = await publishVerifiedP6Output({
                ppmPath: op47TempPath,
                outputPath: request.outputPath,
                format: request.format,
                expectedWidthPx,
                expectedHeightPx,
                maxPixels: bounds.maxPixels,
                maxDimensionPx: bounds.maxDimensionPx,
                signal: request.signal,
            });
            return {
                width: published.width,
                height: published.height,
                backend: 'exact-scan',
                grid: plan.grid,
                box: plan.box,
                rotation: plan.rotation,
                userUnit: plan.userUnit,
                physicalDpi: plan.physicalDpi,
                ...(composed.region === undefined ? {} : { roi: composed.region }),
            };
        } catch (error) {
            await rm(op47TempPath, { force: true }).catch(() => undefined);
            const normalized = normalizeUnprovenTerminationError(error);
            if (
                options?.allowHostFallback === false ||
                request.signal?.aborted ||
                isAbortError(normalized) ||
                getUnprovenNativeTerminationDetail(normalized) !== undefined
            ) {
                throw normalized;
            }
            request.log?.(
                'debug',
                `Exact scan raster publication failed for page ${String(request.pageNumber)} (${getErrorMessage(normalized)}); falling back to host raster`,
            );
        }
    }

    if (options?.allowHostFallback === false) {
        throw new ScanCleanupHostRasterError(
            'HOST_RASTER_FAILED',
            `Exact scan raster kernel did not produce compatibility=exact for page ${String(request.pageNumber)}`,
        );
    }

    request.signal?.throwIfAborted();

    const complexity =
        options?.complexity ??
        (await resolveScanCleanupPageComplexityFromI1({
            sourcePdfPath: request.sourcePdfPath,
            sourceWitness: pinnedWitness,
            pageNumber: request.pageNumber,
            pagePixels: expectedPixels,
            pageOpsWasmPath: pageOpsWasmPath ?? null,
            runPageOps,
            brokerRun: scopedBrokerRun,
            onTerminationProof: combinedProofSink,
            signal: request.signal,
        }));

    let derivedView: IPdfDerivedView | null = null;
    let ownedJob: IPdfRasterJob | null = null;
    let stagedJobToCleanup: IPdfRasterJob | null = null;
    try {
        if (plan.offCropMediaBox) {
            derivedView = await createDerived({
                kind: 'remove-crop',
                sourcePath: request.sourcePdfPath,
                sourceWitness: pinnedWitness,
                ...(request.assertRevisionCurrent === undefined ? {} : { assertRevisionCurrent: request.assertRevisionCurrent }),
                pages: [request.pageNumber],
                ...(request.signal === undefined ? {} : { signal: request.signal }),
                ...(scopedBrokerRun === undefined ? {} : { brokerRun: scopedBrokerRun }),
                ...(options?.scratchRoot === undefined ? {} : { scratchRoot: options.scratchRoot }),
                ...(pageOpsWasmPath === undefined ? {} : { pageOpsBinaryPath: pageOpsWasmPath }),
                runPageOps,
            });
        }

        const effectiveJob: IPdfRasterJob =
            !plan.offCropMediaBox && options?.sharedHostJob !== undefined
                ? options.sharedHostJob
                : (ownedJob = await openJob({
                      sourcePath: derivedView !== null ? derivedView.path : request.sourcePdfPath,
                      ...(derivedView === null ? {} : { derivedView }),
                      ...(request.sourceRevision === undefined ? {} : { revisionId: request.sourceRevision }),
                      ...(derivedView === null ? { expectedSourceWitness: pinnedWitness } : {}),
                      ...(derivedView === null && request.assertRevisionCurrent !== undefined
                          ? { assertRevisionCurrent: request.assertRevisionCurrent }
                          : {}),
                      ...(scopedBrokerRun === undefined ? {} : { brokerRun: scopedBrokerRun }),
                      ...(options?.scratchRoot === undefined ? {} : { scratchRoot: options.scratchRoot }),
                      limitPreset: bounds.preset,
                      limits: {
                          maxPixels: bounds.maxPixels,
                          maxDimensionPx: bounds.maxDimensionPx,
                      },
                      complexity,
                      ...(request.signal === undefined ? {} : { signal: request.signal }),
                  }));

        const box: IPdfRasterBox = {
            xPoints: plan.box.xPoints,
            yPoints: plan.box.yPoints,
            widthPoints: plan.box.widthPoints,
            heightPoints: plan.box.heightPoints,
        };
        const region: IPdfRasterRegion | undefined = composed.region
            ? {
                  x: composed.region.x,
                  y: composed.region.y,
                  width: composed.region.width,
                  height: composed.region.height,
              }
            : undefined;
        const rendered: IPdfRasterPageResult = await effectiveJob.renderPage({
            page: request.pageNumber,
            box,
            rotation: plan.rotation as TPdfRasterQuarterRotation,
            userUnit: plan.userUnit,
            dpi: plan.physicalDpi,
            ...(region === undefined ? {} : { region }),
            intent: paintPolicy.intent,
            layerPolicy: paintPolicy.layerPolicy,
            annotations: request.annotations === 'include' ? 'enable' : paintPolicy.annotations,
            channels: paintPolicy.channels,
            complexity,
            timeoutMs,
            retainedCallerPagesBytes: 0,
            ...(request.signal === undefined ? {} : { signal: request.signal }),
        });
        if (rendered.width !== expectedWidthPx || rendered.height !== expectedHeightPx) {
            throw new ScanCleanupHostRasterError(
                'HOST_RASTER_FAILED',
                `pdfRasterHost rendered ${String(rendered.width)}x${String(rendered.height)} for page ${String(request.pageNumber)}, expected ${String(expectedWidthPx)}x${String(expectedHeightPx)}`,
            );
        }

        const engineIdentity = effectiveJob.engineIdentity;
        // Prove renderer exit BEFORE publishing from host staging to targetPath:
        // if close() fails with K1 TERMINATION_UNPROVEN, targetPath is never written
        // and host staging stays intact until late exit proof settles.
        if (ownedJob !== null) {
            const jobToClose = ownedJob;
            ownedJob = null;
            const closeResult = await jobToClose.close({
                keepStagedOutputs: true,
                reason: 'Scan cleanup host page render completed',
            });
            if (closeResult.terminationProven !== true) {
                const detail = `Hidden PDF raster renderer exit was not proven for page ${String(request.pageNumber)}`;
                throw markUnprovenNativeTermination(new ScanCleanupHostRasterError('TERMINATION_UNPROVEN', detail), detail);
            }
            stagedJobToCleanup = jobToClose;
        }
        if (derivedView !== null) {
            const viewToDispose = derivedView;
            derivedView = null;
            await viewToDispose.dispose();
        }

        const published = await publishVerifiedP6Output({
            ppmPath: rendered.outputPath,
            outputPath: request.outputPath,
            format: request.format,
            expectedWidthPx,
            expectedHeightPx,
            maxPixels: bounds.maxPixels,
            maxDimensionPx: bounds.maxDimensionPx,
            signal: request.signal,
        });

        if (stagedJobToCleanup !== null) {
            const cleanupJob = stagedJobToCleanup;
            stagedJobToCleanup = null;
            await cleanupJob.cleanupStagedOutputs();
        }

        return {
            width: published.width,
            height: published.height,
            backend: 'host',
            grid: plan.grid,
            box: plan.box,
            rotation: plan.rotation,
            userUnit: plan.userUnit,
            physicalDpi: plan.physicalDpi,
            ...(composed.region === undefined ? {} : { roi: composed.region }),
            engineIdentity,
        };
    } catch (error) {
        let closeError: unknown;
        if (ownedJob !== null) {
            try {
                await ownedJob.close({ keepStagedOutputs: false, reason: getErrorMessage(error) });
            } catch (teardownError) {
                closeError = teardownError;
            }
            ownedJob = null;
        }
        if (stagedJobToCleanup !== null) {
            await stagedJobToCleanup.cleanupStagedOutputs().catch(() => undefined);
            stagedJobToCleanup = null;
        }
        if (derivedView !== null) {
            try {
                await derivedView.dispose();
            } catch (disposeError) {
                closeError ??= disposeError;
            }
            derivedView = null;
        }
        const primaryError =
            closeError !== undefined ? normalizeUnprovenTerminationError(closeError) : normalizeUnprovenTerminationError(error);
        if (getUnprovenNativeTerminationDetail(primaryError) === undefined) {
            await rm(request.outputPath, { force: true }).catch(() => undefined);
        }
        throw primaryError;
    }
}

export interface ICreateScanCleanupHostRenderersOptions {
    getBrokerRun?: () => IJobBrokerRunContext | undefined;
    onTerminationProof?: TTerminationProofSink | undefined;
    pageOpsWasmPath?: string | null | undefined;
    scratchRoot?: string | undefined;
    paintPolicy?: Partial<IScanCleanupRasterPaintPolicy> | undefined;
    resolvePageGeometry?: (sourcePdfPath: string, pageNumber: number, signal?: AbortSignal) => Promise<IPdfPageSize | undefined>;
    /**
     * Set true only for legacy unowned callers (such as `detection.ts`) that
     * still pass `popplerDpi = physicalDpi * userUnit` through positional
     * `TScanCleanupRenderPage` args. Structured callers always pass physical DPI.
     */
    legacyPositionalDpiIncludesUserUnit?: boolean | undefined;
    runPageOps?: TRunDesktopPageOps | undefined;
    openRasterJob?: typeof openPdfRasterJob | undefined;
    createDerivedView?: typeof createPdfDerivedView | undefined;
    op47SessionPool?: IScanCleanupOp47SessionPool | undefined;
}

function unscaleLegacyPopplerDpi(dpi: number, userUnit: number): number {
    if (userUnit === 1) {
        return dpi;
    }
    const physical = dpi / userUnit;
    const rounded = Math.round(physical);
    return Math.abs(physical - rounded) <= 1e-6 ? rounded : physical;
}

/**
 * Builds desktop Scan Cleanup single-page renderers (`renderPage`,
 * `renderPagePpm`, `renderScanPage`, `probePageGeometry`) backed exclusively
 * by `scanCleanupHostRaster` (Op 47 exact kernel -> `pdfRasterHost`) with zero
 * `pdftoppm` invocations.
 */
export type TElectronScanCleanupRenderPageStructured = TScanCleanupRenderPageStructured & {
    readonly withBrokerRun?: (brokerRun: IJobBrokerRunContext) => TElectronScanCleanupRenderPageStructured;
};

export function createScanCleanupHostRenderers(options?: ICreateScanCleanupHostRenderersOptions): {
    renderPage: TScanCleanupRenderPage;
    renderPagePpm: TScanCleanupRenderPage;
    renderScanPage: TElectronScanCleanupRenderPageStructured;
    probePageGeometry: TScanCleanupProbePageGeometry;
    resolveExpectedRasterBackend: TScanCleanupResolveExpectedRasterBackend;
} {
    const buildHostOptions = (innerProof?: TTerminationProofSink, innerBrokerRun?: IJobBrokerRunContext): IScanCleanupHostRasterOptions => {
        const baseBrokerRun = innerBrokerRun ?? options?.getBrokerRun?.();
        const combinedProof = mergeTerminationProofSinks(options?.onTerminationProof, innerProof);
        return {
            ...(baseBrokerRun === undefined ? {} : { brokerRun: baseBrokerRun }),
            ...(combinedProof === undefined ? {} : { onTerminationProof: combinedProof }),
            ...(options?.pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath: options.pageOpsWasmPath }),
            ...(options?.scratchRoot === undefined ? {} : { scratchRoot: options.scratchRoot }),
            ...(options?.paintPolicy === undefined ? {} : { paintPolicy: options.paintPolicy }),
            ...(options?.runPageOps === undefined ? {} : { runPageOps: options.runPageOps }),
            ...(options?.openRasterJob === undefined ? {} : { openRasterJob: options.openRasterJob }),
            ...(options?.createDerivedView === undefined ? {} : { createDerivedView: options.createDerivedView }),
            ...(options?.op47SessionPool === undefined ? {} : { op47SessionPool: options.op47SessionPool }),
        };
    };

    const makeStructured = (boundBrokerRun?: IJobBrokerRunContext): TElectronScanCleanupRenderPageStructured => {
        const fn: TScanCleanupRenderPageStructured = (request) =>
            renderScanCleanupHostPage(request, buildHostOptions(request.onTerminationProof, boundBrokerRun));
        return Object.assign(fn, {
            withBrokerRun: (nextBrokerRun: IJobBrokerRunContext) => makeStructured(nextBrokerRun),
        });
    };

    const renderScanPage = makeStructured();

    const probePageGeometry: TScanCleanupProbePageGeometry = (input) => probeScanCleanupHostPageGeometry(input, buildHostOptions());

    const resolveExpectedRasterBackend: TScanCleanupResolveExpectedRasterBackend = (input) =>
        resolveScanCleanupHostExpectedRasterBackend(input, buildHostOptions());

    const createPositionalAdapter = (format: 'png' | 'ppm'): TScanCleanupRenderPage => {
        const fn = async (
            _paths: Parameters<TScanCleanupRenderPage>[0],
            log: TScanCleanupLog,
            pageNumber: number,
            sourcePdfPath: string,
            outputPath: string,
            dpi: number,
            _popplerEnv?: NodeJS.ProcessEnv,
            signal?: AbortSignal,
            crop?: IScanCleanupRasterRoi,
            limits?: IScanCleanupRasterRenderLimits,
            renderBox?: 'auto' | 'cropbox' | 'mediabox',
            annotations?: 'include' | 'exclude',
            onTerminationProof?: (proof: Promise<boolean>) => void,
            innerBrokerRun?: IJobBrokerRunContext,
        ) => {
            const pageGeometry = await options?.resolvePageGeometry?.(sourcePdfPath, pageNumber, signal);
            const userUnit = normalizePdfUserUnit(pageGeometry?.userUnit);
            const physicalDpi = options?.legacyPositionalDpiIncludesUserUnit === true ? unscaleLegacyPopplerDpi(dpi, userUnit) : dpi;
            const effectiveRenderBox: 'cropbox' | 'mediabox' = renderBox === 'mediabox' && crop === undefined ? 'mediabox' : 'cropbox';
            // If an unowned caller (detection.ts) already sliced CropBox on MediaBox
            // via `resolveScanCleanupPopplerPageRender`, we pass the canonical page
            // geometry (`renderBox: 'cropbox'`, no extra detail ROI) so the media-grid
            // slice is derived once from `pageGeometry` rather than double-applied.
            const isDerivedMediaSliceFromDetection =
                pageGeometry !== undefined &&
                options?.legacyPositionalDpiIncludesUserUnit === true &&
                renderBox === 'mediabox' &&
                crop !== undefined;
            await renderScanCleanupHostPage(
                {
                    sourcePdfPath,
                    pageNumber,
                    outputPath,
                    format,
                    physicalDpi,
                    renderBox: effectiveRenderBox,
                    ...(pageGeometry === undefined ? {} : { pageGeometry }),
                    ...(crop !== undefined && !isDerivedMediaSliceFromDetection ? { roi: crop } : {}),
                    ...(limits === undefined ? {} : { limits }),
                    whiteRgb: [255, 255, 255],
                    annotations: annotations ?? 'exclude',
                    ...(signal === undefined ? {} : { signal }),
                    log,
                    ...(onTerminationProof === undefined ? {} : { onTerminationProof }),
                },
                buildHostOptions(onTerminationProof, innerBrokerRun),
            );
        };
        return fn as TScanCleanupRenderPage;
    };

    return {
        renderPage: createPositionalAdapter('png'),
        renderPagePpm: createPositionalAdapter('ppm'),
        renderScanPage,
        probePageGeometry,
        resolveExpectedRasterBackend,
    };
}
