import {isAbortError} from '@contracts/isAbortError';
import {narrowScanCleanupPreviewRequestToPage} from '@contracts/scan-cleanup/narrowScanCleanupPreviewRequestToPage';
import type {copyFile, mkdir, mkdtemp, open, rename, rm, stat, writeFile} from 'fs/promises';

import type {
    IScanCleanupDocumentCanvasPlan,
    IScanCleanupPreviewMetadata,
    IScanCleanupDetectionRequest,
    IScanCleanupPreviewRequest,
    IScanCleanupPreviewResult,
    IScanCleanupOptions,
    TScanCleanupPreviewWireResult,
    TScanCleanupDetectionJobState,
    TScanCleanupOutputMode,
    IScanCleanupErrorEnvelope,
} from '@contracts/scan-cleanup/electronApiScanCleanup';

import type {TNativeScanCleanupPreviewOutputArtifactMetadataV3} from '@contracts/scan-cleanup/nativeArtifactCodecs';

import {scanCleanupLayoutSignature} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import type {getPdfPageCount} from '@electron/pdf/pdfPageCount';
import type {createPdfPageSizeStore, IPdfPageSize, IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import type {IPdfJobDecryptScope} from '@electron/pdf/sourceDpiDetection';
import {SCAN_CLEANUP_STREAMING_BATCH_PAGES} from '@contracts/scan-cleanup/inputLimits';

import type {
    IScanCleanupDocumentCanvasAccumulator,
    resolveScanCleanupDocumentCanvasFromAccumulator,
} from '@evb/scan-cleanup/core/policy/documentCanvas';
import {
    type IScanCleanupPreviewDocumentFacts,
    scanCleanupPageNeedsMatchedResample,
} from '@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy';

import type {atomicReplace} from '@electron/utils/atomicReplace';
import type {TWorkerLog} from '@electron/features/ocr/publicNative';
import type {createScanCleanupHostRasterBatchRenderer} from '@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer';
import type {runScanCleanupEngineManifest} from '@electron/features/scan-cleanup/public/scanCleanupEngine';

import type {IScanCleanupRasterAdmissionPolicy} from '@electron/features/scan-cleanup/scanCleanupPreviewPolicy';

import {
    attachScanCleanupHostRendererExtensions,
    getScanCleanupHostRendererExtensions,
    type IDetectedPageRaster,
    type IPdfMrcLayers,
    type IScanCleanupDetectionResultStore,
    type IScanCleanupPageRasterSource,
    type TScanCleanupProbePageGeometry,
    type TScanCleanupRenderPage,
    type TScanCleanupRenderPageStructured,
    type TScanCleanupRunCommand,
} from '@evb/scan-cleanup/core/types';
import {chainJobBrokerRunContext, type IJobBrokerRunContext, type TTerminationProofSink} from '@electron/resources/jobBroker';

export type TElectronRenderPdfPage = (...args: [...Parameters<TScanCleanupRenderPage>, brokerRun?: IJobBrokerRunContext]) => Promise<void>;

import type {IMainJobScratch, IMainJobSender, TMainJobSnapshot} from '@electron/operation-lifecycle/createMainJobRegistry';
import {type ensureWorkingCopyMaterialized} from '@electron/file-access/documentStore';
export const PREVIEW_MAX_IMAGE_BYTES = 32 * 1024 * 1024;
export const BASE_ANALYSIS_CACHE_PAGE_LIMIT = 32;
// Canonical cleaned previews are retained only so detail tiles can replay the
// exact page-global pixel transform. The budget covers their raster bytes and
// the native metadata (stroke masks included) kept beside them, so browsing a
// long document cannot turn detail parity into an unbounded main-process heap.
export const BASE_ANALYSIS_CACHE_BYTE_LIMIT = 64 * 1024 * 1024;
export const SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE = 'scan-cleanup-raster-v2';
export const RAW_RASTER_RETENTION_PREFIX = 'scan-cleanup-rasters-v2-';
// How long a background prefetch may wait for the machine before it is dropped.
// A prefetch is an optimisation, so it must never be the reason a page the user
// later opens is already committed to a reservation nothing can grant.
export const PREVIEW_PREFETCH_LEASE_TIMEOUT_MS = 10_000;
export const PREVIEW_ADMISSION_REISSUED = new Error('Scan cleanup preview readmitted at visible priority');
export const RASTER_PAGE_SOURCE_CACHE_LIMIT = 32;
// Keep fallback page probes within the same bounded unit as detection and
// source-DPI probing. The raster cache and decoded page window stay bounded
// independently of this page-number batch size.
export const RASTER_PAGE_SOURCE_PROBE_BATCH_PAGES = SCAN_CLEANUP_STREAMING_BATCH_PAGES;
export const PAGE_MEASUREMENT_CACHE_MAX_ENTRIES = 256;

/** Stable identity for two equivalent preview requests. */
export function previewIdentityKey(request: Omit<IScanCleanupPreviewRequest, 'detail'>, rasterRecipeDigest?: string) {
    return JSON.stringify({
        rasterNamespace: SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE,
        rasterRecipeDigest: rasterRecipeDigest ?? null,
        sourcePdfPath: request.sourcePdfPath,
        documentRevision: request.documentRevision,
        pageNumber: request.pageNumber,
        options: narrowScanCleanupPreviewRequestToPage(request).options,
        documentPrior: request.documentPrior ?? null,
        outputModeRecommendation: request.outputModeRecommendation ?? null,
        softAlphaForegroundRecommendation: request.softAlphaForegroundRecommendation ?? null,
        pagePlanEvidence: request.pagePlanEvidence ?? null,
        sourcePageMetadata: request.sourcePageMetadata ?? null,
        placementAnchors: request.placementAnchors ?? null,
        layoutDetectionComplete: request.options.matchPageSize ? request.layoutDetectionComplete === true : false,
        detectionResultStoreId: request.options.matchPageSize && request.options.crop ? (request.detectionResultStoreId ?? null) : null,
        pagePlanEvidenceByPage:
            request.options.matchPageSize && request.options.crop && request.detectionResultStoreId === undefined
                ? (request.pagePlanEvidenceByPage ?? null)
                : null,
        layouts: request.options.matchPageSize ? scanCleanupLayoutSignature(request.layoutByPage ?? {}) : '',
    });
}

export interface IRetainedDocument {
    dir: Promise<string>;
    documentRevision: string;
    // Aborted when the document is discarded. Every measurement of this
    // document runs under it, so closing the session stops the native work
    // nobody is waiting for any more, without any one caller's cancellation
    // reaching work the others share.
    lifetime: AbortController;
    // Byte size and nanosecond mtime of the source file at admission. An
    // equal-millisecond replacement of the file must not serve rasters
    // rendered from the bytes it replaced.
    sourceStatIdentity: string;
    /** Active raster recipe digest (PDF.js assets, protocol, paint policy, page-ops Wasm). */
    rasterRecipeDigest?: string;
    pageCount: Promise<number> | null;
    // Page geometry is document work shared by preview, raster facts, and
    // detection. Keep one in-flight store acquisition on the retained
    // document so those consumers do not start separate native readers.
    pageSizeStore: Promise<IPdfPageSizeStore> | null;
    // Source DPI is a page fact, not a request fact. Keep one native probe per
    // page for this retained document, just like pageCount and preview geometry.
    sourceDpiByPage: Map<number, Promise<number | null>>;
    // Which pages carry a raster of their own, and whether that could be
    // detected at all. A matched lossless run has to re-render a document whose
    // rasters would otherwise sit on the shared sheet at two resolutions, so a
    // preview that promises lossless needs the same answer the run will reach.
    rasterPageSource: Promise<IScanCleanupPageRasterSource> | null;
    rasterPageSourceReader?:
        | ((
              pageNumber: number,
              caller?: {
                  brokerRun?: IJobBrokerRunContext;
                  signal: AbortSignal;
                  decryptScope?: IPdfJobDecryptScope;
              },
          ) => Promise<IDetectedPageRaster | undefined>)
        | null;
    rasterPageSourceStore: IPdfPageSizeStore | null;
    // Every preview needs the document's preview DPI and whether all of its
    // pages carry raster metadata. Both are revision facts: one geometry pass
    // per retained document, not one per preview.
    previewDocumentFacts: Promise<IScanCleanupPreviewDocumentFacts> | null;
    // A matched preview also needs the document canvas summary, which the
    // settings and detected layouts shape. Keep the few most recent ones.
    previewCanvasBySignature: Map<string, Promise<IScanCleanupDocumentCanvasAccumulator>>;
    // Page geometry can carry the only bounded DPI evidence available before
    // I1 raster inventory has visited a page. Keep that evidence as one scalar so the
    // raster source can expose it without retaining a page-indexed map.
    pageGeometryDpi: number | null;
    // Core owns the detection loop, so retention owns every store it asks us
    // to open and closes them when the retained document leaves the cache.
    // Keeping this set small is also what makes repeated direct reads safe.
    pageSizeStores: Set<IPdfPageSizeStore>;
    // Sender ownership survives a released preview claim while the document
    // remains in the bounded retention cache, so renderer death can evict the
    // cache entry even after its last active job settled.
    rendererOwners: Set<number>;
    pinned: number;
    claims: Map<string, number>;
    removeWhenIdle: boolean;
    /** Its views have closed while a claim still held it: removed once the last claim goes. */
    retireWhenIdle?: boolean;
    sourcePdfPath: string;
}

export interface IRetainedRawRaster {
    document: IRetainedDocument;
    dpi: number;
    height: number;
    pageNumber: number;
    path: string;
    sizeBytes: number;
    width: number;
    /** Set when the page was rendered through its MediaBox instead of its CropBox. */
    view?: 'mediabox';
}

export interface IScanCleanupRasterRetention {
    openDocument(
        request: Pick<IScanCleanupPreviewRequest, 'sourcePdfPath' | 'documentRevision'>,
        claimId?: string,
    ): Promise<IRetainedDocument>;
    pageCount(document: IRetainedDocument, signal: AbortSignal): Promise<number>;
    pageSizeStore(document: IRetainedDocument, signal: AbortSignal): Promise<IPdfPageSizeStore>;
    sourceDpi(
        document: IRetainedDocument,
        pageNumber: number,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
        decryptScope?: IPdfJobDecryptScope,
    ): Promise<number | null>;
    rasterPageSource(
        document: IRetainedDocument,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
        decryptScope?: IPdfJobDecryptScope,
    ): Promise<IScanCleanupPageRasterSource>;
    rasterScratchPath(document: IRetainedDocument, pageNumber: number, dpi: number, format?: 'png' | 'ppm'): Promise<string>;
    stagedRasterPath(document: IRetainedDocument, pageNumber: number, dpi: number): Promise<string>;
    releaseRaster(document: IRetainedDocument, pageNumber: number, dpi: number, claimId?: string, view?: 'mediabox'): Promise<void>;
    evictRaster(document: IRetainedDocument, pageNumber: number, dpi: number, claimId?: string): Promise<void>;
    claimRaster(document: IRetainedDocument, pageNumber: number, dpi: number, claimId: string, view?: 'mediabox'): boolean;
    retainedPaths(document: IRetainedDocument, pageNumbers: readonly number[], dpi: number): Promise<Map<number, IRetainedRawRaster>>;
    read(
        document: IRetainedDocument,
        pageNumber: number,
        dpi: number,
        view?: 'mediabox',
    ): Promise<{
        bytes: Uint8Array;
        raster: IRetainedRawRaster;
    } | null>;
    readPath(document: IRetainedDocument, pageNumber: number, dpi: number, view?: 'mediabox'): Promise<IRetainedRawRaster | null>;
    materializeRawRaster(
        document: IRetainedDocument,
        pageNumber: number,
        signal: AbortSignal,
        dependencies: IScanCleanupRasterDependencies,
        knownTotalPages?: number,
        dpi?: number,
        pageSize?: IPdfPageSize,
        claimId?: string,
    ): Promise<IRawPreview>;
    materializeRawRasterPath(
        document: IRetainedDocument,
        pageNumber: number,
        signal: AbortSignal,
        dependencies: IScanCleanupRasterDependencies,
        knownTotalPages?: number,
        dpi?: number,
        pageSize?: IPdfPageSize,
        claimId?: string,
    ): Promise<IRetainedRawRaster>;
    retain(rendered: Omit<IRetainedRawRaster, 'path'> & {scratchPath: string}, claimId?: string): Promise<IRetainedRawRaster>;
    remove(path: string): void;
    release(document: IRetainedDocument, claimId?: string): Promise<void>;
    invalidate(sourcePdfPath: string, documentRevision: string, claimId?: string): void;
    invalidateSender(senderId: number): void;
    dispose(): Promise<void>;
}

export interface IScanCleanupRenderingRetention extends Pick<
    IScanCleanupRasterRetention,
    | 'openDocument'
    | 'pageCount'
    | 'pageSizeStore'
    | 'sourceDpi'
    | 'rasterPageSource'
    | 'materializeRawRaster'
    | 'materializeRawRasterPath'
    | 'claimRaster'
    | 'releaseRaster'
    | 'release'
> {}

export interface IRawPreview extends IRetainedRawRaster {
    bytes: Uint8Array;
    totalPages: number;
}

export type INativePreviewOutputMetadata = TNativeScanCleanupPreviewOutputArtifactMetadataV3;

export interface IBasePreviewAnalysis {
    /** The `basePreviewId` a detail request names this analysis by. */
    id: string;
    /** The enriched, materialized base request a detail refines, frozen when the base completed. */
    request: IScanCleanupPreviewRequest;
    /** Frozen with the request: it also depends on the live raster budget and a fallible geometry read. */
    documentCanvas: IScanCleanupDocumentCanvasPlan | null;
    /** Detail runs reading the artifacts; an evicted analysis is removed when this returns to zero. */
    pins: number;
    sourceStatIdentity: string;
    rasterRecipeDigest?: string;
    outputMode?: TScanCleanupOutputMode;
    pageMetadata: IScanCleanupPreviewResult['pageMetadata'];
    outputs: Partial<Record<IScanCleanupPreviewMetadata['half'], INativePreviewOutputMetadata>>;
    analysisDirectory: string;
    canonicalRasterPaths: Partial<Record<IScanCleanupPreviewMetadata['half'], string>>;
    baseMetadataPaths: Partial<Record<IScanCleanupPreviewMetadata['half'], string>>;
    // Canonical raster bytes plus the serialized `outputs` metadata, measured once when stored.
    retainedBytes: number;
    baseRenderDpi: number;
}

// A run's admission is mutable for as long as it is still waiting for one: a
// prefetch the user navigates onto becomes the visible page and must be
// readmitted as one, because the reservation a background run asks for can be
// ungrantable for as long as detection holds the machine.
export interface IPreviewAdmission {
    granted: boolean;
    reissue: (() => void) | null;
    visibility: TPreviewVisibility;
}

export interface IPreviewEntry {
    admission: IPreviewAdmission;
    canceledAsResult: boolean;
    signal: AbortSignal;
    cancel: (reason?: string) => boolean;
    pageNumber: number;
    claimId: string;
    sourcePdfPath?: string;
    tail: Promise<TScanCleanupPreviewWireResult>;
}

/** Facts about every page of one document revision that each preview needs. */

export interface IBoundedPreviewGeometry {
    accumulator: IScanCleanupDocumentCanvasAccumulator;
    pageSize: IPdfPageSize | undefined;
    previewDpi: number;
    pageSourceDpi: number | undefined;
    /** The previewed page is two of the document's pages side by side. */
    facingPair: boolean;
}
export function isScanCleanupSignalAborted(signal: AbortSignal) {
    return signal.aborted;
}

/** Check matched-canvas resampling without building a page-number collection. */
export async function hasBoundedMatchedRasterResample(input: {
    canvas: NonNullable<ReturnType<typeof resolveScanCleanupDocumentCanvasFromAccumulator>>;
    layoutByPage: IScanCleanupPreviewRequest['layoutByPage'];
    options: IScanCleanupPreviewRequest['options'];
    pageSizeStore: IPdfPageSizeStore;
    rasterSource: IScanCleanupPageRasterSource;
}) {
    let resampleRequired = false;
    await input.pageSizeStore.forEachChunk(async (chunk) => {
        if (resampleRequired) {
            return;
        }
        for (let offset = 0; offset < chunk.pages.length; offset += RASTER_PAGE_SOURCE_PROBE_BATCH_PAGES) {
            const pages = chunk.pages.slice(offset, offset + RASTER_PAGE_SOURCE_PROBE_BATCH_PAGES);
            const rasters = input.rasterSource.detected
                ? await Promise.all(pages.map((page) => Promise.resolve(input.rasterSource.getPageRaster(page.pageNumber))))
                : pages.map(() => undefined);
            for (const [index, page] of pages.entries()) {
                if (
                    scanCleanupPageNeedsMatchedResample({
                        page,
                        carriesRaster: !input.rasterSource.detected || rasters[index] !== undefined,
                        canvas: input.canvas,
                        options: input.options,
                        layoutByPage: input.layoutByPage,
                    })
                ) {
                    resampleRequired = true;
                    return;
                }
            }
        }
    });
    return resampleRequired;
}

export interface IDetectionResult {
    blankPageCount: number;
    reviewEvidence: NonNullable<TScanCleanupDetectionJobState['reviewEvidence']>;
    matchedSizeReview?: TScanCleanupDetectionJobState['matchedSizeReview'];
    results: TScanCleanupDetectionJobState['results'];
    resultStore: IScanCleanupDetectionResultStore;
    resultStoreId?: string;
    placementAnchorSummary?: TScanCleanupDetectionJobState['placementAnchorSummary'];
}

export type TDetectionError = IScanCleanupErrorEnvelope;
export type TDetectionSnapshot = TMainJobSnapshot<TScanCleanupDetectionJobState, IDetectionResult, TDetectionError>;
export interface IScanCleanupDetectionSubscriber extends IMainJobSender {
    id: number;
}

export type TPreviewVisibility = 'visible' | 'detail' | 'prefetch';
export interface IScanCleanupReadFile {
    (path: string): Promise<Uint8Array>;
    (path: string, encoding: 'utf8'): Promise<string>;
}

export interface IScanCleanupFileSystem {
    copyFile: typeof copyFile;
    mkdir: typeof mkdir;
    mkdtemp: typeof mkdtemp;
    open: typeof open;
    readFile: IScanCleanupReadFile;
    readdir: (
        path: string,
        options: {withFileTypes: true},
    ) => Promise<
        ReadonlyArray<{
            isFile: () => boolean;
            name: string;
        }>
    >;
    rename: typeof rename;
    rm: typeof rm;
    stat: typeof stat;
    writeFile: typeof writeFile;
}

export interface IScanCleanupPreviewDependencies {
    mainJobScratch?: IMainJobScratch;
    nativeAllowedPathRoot?: string;
    readFile?: IScanCleanupReadFile;
    stat?: typeof stat;
    open?: typeof open;
    getAvailableScratchBytes?: (directory: string) => Promise<number | null>;
    resolveRasterAdmissionPolicy: (options?: IScanCleanupOptions) => IScanCleanupRasterAdmissionPolicy;
    getPageCount: typeof getPdfPageCount;
    /** Native-backed bounded geometry reader used by production detection. */
    getPageSizeStore: (
        pdfPath: Parameters<typeof createPdfPageSizeStore>[0],
        options: Parameters<typeof createPdfPageSizeStore>[1],
    ) => IPdfPageSizeStore | Promise<IPdfPageSizeStore>;
    prefetchLeaseTimeoutMs?: number;
    publishRaster: typeof atomicReplace;
    renderPage: TElectronRenderPdfPage;
    renderPagePpm: TElectronRenderPdfPage;
    renderScanPage?: TScanCleanupRenderPageStructured;
    probeScanPageGeometry?: TScanCleanupProbePageGeometry;
    getRasterRecipeDigest?: () => Promise<string> | string;
    renderPageBatch?: ReturnType<typeof createScanCleanupHostRasterBatchRenderer>;
    runSidecar: typeof runScanCleanupEngineManifest;
    isPreviewPending?: () => boolean;
    resolveBinary: () => string | null;
    resolvePageOpsBinary: () => string | null;
    getTempDir: () => string;
    getPdftoppmBinary: () => string;
    getQpdfBinary?: () => string;
    runCommand?: TScanCleanupRunCommand;
    detectSourceDpi?: (
        sourcePdfPath: string,
        pageNumber: number,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
        decryptScope?: IPdfJobDecryptScope,
    ) => Promise<number | null>;
    detectRasterPages?: (
        sourcePdfPath: string,
        signal: AbortSignal,
        pageNumbers?: readonly number[],
        brokerRun?: IJobBrokerRunContext,
        decryptScope?: IPdfJobDecryptScope,
    ) => Promise<IScanCleanupPageRasterSource>;
    /** Whether bounded I1/I2/I3 page-ops Wasm probes can distinguish raster from vector pages. */
    isRasterDetectionAvailable?: () => boolean | Promise<boolean>;
    extractMrcLayers?: (
        sourcePdfPath: string,
        pageNumber: number,
        selectionMaskOutputPath: string,
        backgroundOutputPath: string,
        signal: AbortSignal,
        log: TWorkerLog,
        brokerRun?: IJobBrokerRunContext,
        decryptScope?: IPdfJobDecryptScope,
    ) => Promise<IPdfMrcLayers | null>;
    runWithDetectionLease?: <T>(
        jobId: string,
        signal: AbortSignal,
        rasterPolicy: IScanCleanupRasterAdmissionPolicy,
        options: IScanCleanupOptions | undefined,
        work: (brokerRun?: IJobBrokerRunContext) => Promise<T>,
    ) => Promise<T>;
    runWithPreviewLease?: <T>(
        ownerId: string,
        visibility: TPreviewVisibility,
        signal: AbortSignal,
        options: IScanCleanupOptions | undefined,
        rasterMaxPixels: number | undefined,
        work: (brokerRun?: IJobBrokerRunContext) => Promise<T>,
    ) => Promise<T>;
    getSourceStatIdentity?: (sourcePdfPath: string) => Promise<string>;
    materializeWorkingCopy: typeof ensureWorkingCopyMaterialized;
    materializeRequest: <T extends IScanCleanupPreviewRequest | IScanCleanupDetectionRequest>(
        request: T,
        senderId: number,
        signal: AbortSignal,
        dependencies: Pick<IScanCleanupPreviewDependencies, 'materializeWorkingCopy'>,
    ) => Promise<T>;
    fileSystem?: IScanCleanupFileSystem;
}

export type IScanCleanupRasterDependencies = Pick<
    IScanCleanupPreviewDependencies,
    | 'getPageCount'
    | 'getPageSizeStore'
    | 'publishRaster'
    | 'readFile'
    | 'stat'
    | 'open'
    | 'renderPage'
    | 'resolvePageOpsBinary'
    | 'getTempDir'
    | 'getPdftoppmBinary'
    | 'detectSourceDpi'
    | 'getAvailableScratchBytes'
    | 'detectRasterPages'
    | 'isRasterDetectionAvailable'
    | 'getSourceStatIdentity'
    | 'fileSystem'
> &
    Partial<
        Pick<
            IScanCleanupPreviewDependencies,
            'renderPagePpm' | 'renderScanPage' | 'probeScanPageGeometry' | 'getRasterRecipeDigest' | 'getQpdfBinary' | 'runCommand'
        >
    >;

export type IScanCleanupDetectionOwnerDependencies = Pick<
    IScanCleanupPreviewDependencies,
    | 'runWithDetectionLease'
    | 'getPdftoppmBinary'
    | 'getQpdfBinary'
    | 'runCommand'
    | 'fileSystem'
    | 'resolveRasterAdmissionPolicy'
    | 'getTempDir'
    | 'renderPage'
    | 'renderPagePpm'
    | 'renderScanPage'
    | 'probeScanPageGeometry'
    | 'getRasterRecipeDigest'
    | 'renderPageBatch'
    | 'getAvailableScratchBytes'
    | 'resolveBinary'
    | 'runSidecar'
    | 'isPreviewPending'
    | 'materializeWorkingCopy'
    | 'materializeRequest'
>;

export type IScanCleanupDetectionRetentionView = Pick<
    IScanCleanupRasterRetention,
    | 'openDocument'
    | 'pageCount'
    | 'pageSizeStore'
    | 'rasterPageSource'
    | 'retainedPaths'
    | 'claimRaster'
    | 'rasterScratchPath'
    | 'stagedRasterPath'
    | 'retain'
    | 'evictRaster'
    | 'release'
    | 'invalidateSender'
>;

export type IScanCleanupPreviewOwnerRetention = IScanCleanupRenderingRetention &
    Pick<IScanCleanupRasterRetention, 'invalidate' | 'invalidateSender'>;

export type IScanCleanupRenderingDependencies = Pick<
    IScanCleanupPreviewDependencies,
    | 'runWithPreviewLease'
    | 'prefetchLeaseTimeoutMs'
    | 'extractMrcLayers'
    | 'mainJobScratch'
    | 'resolveRasterAdmissionPolicy'
    | 'getPageSizeStore'
    | 'getTempDir'
    | 'resolveBinary'
    | 'runSidecar'
    | 'getPdftoppmBinary'
    | 'getQpdfBinary'
    | 'runCommand'
    | 'renderPage'
    | 'renderPagePpm'
    | 'renderScanPage'
    | 'probeScanPageGeometry'
    | 'getRasterRecipeDigest'
    | 'getPageCount'
    | 'publishRaster'
    | 'resolvePageOpsBinary'
    | 'detectSourceDpi'
    | 'detectRasterPages'
    | 'isRasterDetectionAvailable'
    | 'getSourceStatIdentity'
    | 'materializeWorkingCopy'
    | 'materializeRequest'
    | 'readFile'
    | 'stat'
    | 'getAvailableScratchBytes'
    | 'fileSystem'
> & {nativeAllowedPathRoot?: string};

function mergeBoundBrokerRun(
    outer: IJobBrokerRunContext,
    innerBrokerRun: IJobBrokerRunContext | undefined,
    innerProof?: TTerminationProofSink,
): IJobBrokerRunContext {
    if (innerBrokerRun !== undefined && innerBrokerRun.broker === outer.broker && innerBrokerRun.lease === outer.lease) {
        return chainJobBrokerRunContext(innerBrokerRun, innerProof);
    }
    return chainJobBrokerRunContext(chainJobBrokerRunContext(outer, innerBrokerRun?.onTerminationProof), innerProof);
}

/**
 * Binds an owning broker run context onto every native-spawning dependency of
 * a detection or preview run so nested commands run under that lease rather
 * than competing for the broker's single leaf escape slot.
 */
export function bindScanCleanupTerminationProof<
    TDeps extends Pick<IScanCleanupPreviewDependencies, 'getTempDir' | 'renderPage' | 'renderPagePpm' | 'runSidecar'> &
        Partial<
            Pick<
                IScanCleanupPreviewDependencies,
                | 'extractMrcLayers'
                | 'isPreviewPending'
                | 'nativeAllowedPathRoot'
                | 'renderPageBatch'
                | 'renderScanPage'
                | 'probeScanPageGeometry'
            >
        >,
>(dependencies: TDeps, brokerRun: IJobBrokerRunContext | undefined): TDeps {
    if (brokerRun === undefined) {
        return dependencies;
    }
    const wrapStructuredRender = (
        structured: TScanCleanupRenderPageStructured | undefined,
    ): TScanCleanupRenderPageStructured | undefined => {
        if (structured === undefined) {
            return undefined;
        }
        const withBrokerRun = (structured as {withBrokerRun?: (run: IJobBrokerRunContext) => TScanCleanupRenderPageStructured})
            .withBrokerRun;
        const bound = withBrokerRun !== undefined ? withBrokerRun(brokerRun) : structured;
        return (request) =>
            bound({
                ...request,
                onTerminationProof: mergeBoundBrokerRun(brokerRun, undefined, request.onTerminationProof).onTerminationProof,
            });
    };
    const wrapRenderPage = (render: IScanCleanupPreviewDependencies['renderPage']): IScanCleanupPreviewDependencies['renderPage'] => {
        const wrapped: TElectronRenderPdfPage = (
            paths,
            log,
            pageNumber,
            sourcePdfPath,
            outputPath,
            dpi,
            popplerEnv,
            signal,
            crop,
            limits,
            renderBox,
            annotations,
            innerProof,
            innerBrokerRun,
        ) =>
            render(
                paths,
                log,
                pageNumber,
                sourcePdfPath,
                outputPath,
                dpi,
                popplerEnv,
                signal,
                crop,
                limits,
                renderBox,
                annotations,
                innerProof,
                mergeBoundBrokerRun(brokerRun, innerBrokerRun),
            );
        const extensions = getScanCleanupHostRendererExtensions(render);
        const boundStructured = wrapStructuredRender(extensions?.renderStructured);
        if (boundStructured !== undefined || extensions?.probePageGeometry !== undefined) {
            return attachScanCleanupHostRendererExtensions(wrapped, {
                ...(boundStructured === undefined ? {} : {renderStructured: boundStructured}),
                ...(extensions?.probePageGeometry === undefined ? {} : {probePageGeometry: extensions.probePageGeometry}),
            });
        }
        return wrapped;
    };
    const boundRenderScanPage = wrapStructuredRender(dependencies.renderScanPage);
    return {
        ...dependencies,
        renderPage: wrapRenderPage(dependencies.renderPage),
        renderPagePpm: wrapRenderPage(dependencies.renderPagePpm),
        ...(boundRenderScanPage === undefined ? {} : {renderScanPage: boundRenderScanPage}),
        ...(dependencies.renderPageBatch === undefined
            ? {}
            : {
                  renderPageBatch: (input) => {
                      const {onTerminationProof: innerProof, brokerRun: innerBrokerRun, ...restInput} = input;
                      return dependencies.renderPageBatch!({
                          ...restInput,
                          brokerRun: mergeBoundBrokerRun(brokerRun, innerBrokerRun, innerProof),
                      });
                  },
              }),
        ...(dependencies.extractMrcLayers === undefined
            ? {}
            : {
                  extractMrcLayers: (
                      sourcePdfPath,
                      pageNumber,
                      selectionMaskOutputPath,
                      backgroundOutputPath,
                      signal,
                      log,
                      innerBrokerRun,
                      decryptScope,
                  ) =>
                      dependencies.extractMrcLayers!(
                          sourcePdfPath,
                          pageNumber,
                          selectionMaskOutputPath,
                          backgroundOutputPath,
                          signal,
                          log,
                          mergeBoundBrokerRun(brokerRun, innerBrokerRun),
                          ...(decryptScope === undefined ? [] : [decryptScope]),
                      ),
              }),
        runSidecar: (binaryPath, manifestPath, signal, log, onProgress, options) => {
            const {onTerminationProof: innerProof, brokerRun: innerBrokerRun, ...restOptions} = options ?? {};
            return dependencies.runSidecar(binaryPath, manifestPath, signal, log, onProgress, {
                allowedPathRoot: dependencies.nativeAllowedPathRoot ?? dependencies.getTempDir(),
                ...(dependencies.isPreviewPending === undefined ? {} : {isPreviewPending: dependencies.isPreviewPending}),
                ...restOptions,
                brokerRun: mergeBoundBrokerRun(brokerRun, innerBrokerRun, innerProof),
            });
        },
    };
}

// Turning a page cancels the render of the page being left. That is the normal
// course of a session, not a failure, so it answers the invoke instead of
// rejecting it: a rejected invoke is logged by Electron as a handler error and
// would bury the failures worth reading.
export function isPreviewCancellation(error: unknown) {
    return isAbortError(error) || (error instanceof Error && (error as {code?: unknown}).code === 'WORKING_COPY_MATERIALIZATION_CANCELLED');
}

// Detection and preview render the same page at the same DPI with the same
// arguments, so a rendered raster is kept in a document-scoped directory keyed
// by the source path, the document revision and the source byte-size and
// nanosecond-mtime snapshot, and whoever asks for that page next reads the
// file instead of spawning pdftoppm again.
// The directory holds paths and dimensions only: the bytes are read on demand
// and never held, and the retained footprint is bounded by the same scratch
// budget the final-run pipeline spends through resolveRasterHandoff.
// Exported because this is the object detection's bounded window drives as its
// retention: its ownership rules are a contract between the two and are pinned
// directly rather than through whichever window happens to exercise them.
