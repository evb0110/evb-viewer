import type { copyFile, mkdir, mkdtemp, open, rename, rm, stat, writeFile } from 'fs/promises';
import type {
    IScanCleanupDetectionRequest,
    IScanCleanupErrorEnvelope,
    IScanCleanupOptions,
    IScanCleanupPreviewRequest,
    TScanCleanupDetectionJobState,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@contracts/scan-cleanup/inputLimits';
import type { ensureWorkingCopyMaterialized } from '@electron/file-access/documentStore';
import type { createScanCleanupHostRasterBatchRenderer } from '@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer';
import type { runScanCleanupEngineManifest } from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import type { IScanCleanupRasterAdmissionPolicy } from '@electron/features/scan-cleanup/scanCleanupRasterAdmission';
import type { TWorkerLog } from '@electron/features/ocr/publicNative';
import type { IMainJobScratch, IMainJobSender, TMainJobSnapshot } from '@electron/operation-lifecycle/createMainJobRegistry';
import type { getPdfPageCount } from '@electron/pdf/pdfPageCount';
import type { createPdfPageSizeStore, IPdfPageSize, IPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import type { IPdfJobDecryptScope } from '@electron/pdf/sourceDpiDetection';
import { chainJobBrokerRunContext, type IJobBrokerRunContext, type TTerminationProofSink } from '@electron/resources/jobBroker';
import type { atomicReplace } from '@electron/utils/atomicReplace';
import type {
    IScanCleanupDocumentCanvasAccumulator,
    resolveScanCleanupDocumentCanvasFromAccumulator,
} from '@evb/scan-cleanup/core/policy/documentCanvas';
import {
    type IScanCleanupPreviewDocumentFacts,
    scanCleanupPageNeedsMatchedResample,
} from '@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy';
import type {
    IDetectedPageRaster,
    IPdfMrcLayers,
    IScanCleanupDetectionResultStore,
    IScanCleanupPageRasterSource,
    TScanCleanupProbePageGeometry,
    TScanCleanupRenderPage,
    TScanCleanupRenderPageStructured,
    TScanCleanupRunQpdf,
} from '@evb/scan-cleanup/core/types';

export type TElectronRenderPdfPage = (...args: [...Parameters<TScanCleanupRenderPage>, brokerRun?: IJobBrokerRunContext]) => Promise<void>;

export const SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE = 'scan-cleanup-raster-v2';
export const RAW_RASTER_RETENTION_PREFIX = 'scan-cleanup-rasters-v2-';
export const RASTER_PAGE_SOURCE_CACHE_LIMIT = 32;
export const RASTER_PAGE_SOURCE_PROBE_BATCH_PAGES = SCAN_CLEANUP_STREAMING_BATCH_PAGES;
export const PAGE_MEASUREMENT_CACHE_MAX_ENTRIES = 256;

export interface IRetainedDocument {
    dir: Promise<string>;
    documentRevision: string;
    lifetime: AbortController;
    sourceStatIdentity: string;
    rasterRecipeDigest?: string;
    pageCount: Promise<number> | null;
    pageSizeStore: Promise<IPdfPageSizeStore> | null;
    sourceDpiByPage: Map<number, Promise<number | null>>;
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
    previewDocumentFacts: Promise<IScanCleanupPreviewDocumentFacts> | null;
    previewCanvasBySignature: Map<string, Promise<IScanCleanupDocumentCanvasAccumulator>>;
    pageGeometryDpi: number | null;
    pageSizeStores: Set<IPdfPageSizeStore>;
    rendererOwners: Set<number>;
    pinned: number;
    claims: Map<string, number>;
    removeWhenIdle: boolean;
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
    view?: 'mediabox';
}

export interface IScanCleanupRasterRetention {
    openDocument(
        request: Pick<IScanCleanupPreviewRequest, 'sourcePdfPath' | 'documentRevision'>,
        claimId?: string,
    ): Promise<IRetainedDocument>;
    pageCount(document: IRetainedDocument, signal: AbortSignal, brokerRun?: IJobBrokerRunContext): Promise<number>;
    pageSizeStore(document: IRetainedDocument, signal: AbortSignal, brokerRun?: IJobBrokerRunContext): Promise<IPdfPageSizeStore>;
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
    retain(rendered: Omit<IRetainedRawRaster, 'path'> & { scratchPath: string }, claimId?: string): Promise<IRetainedRawRaster>;
    remove(path: string): void;
    release(document: IRetainedDocument, claimId?: string): Promise<void>;
    invalidate(sourcePdfPath: string, documentRevision: string, claimId?: string): void;
    invalidateSender(senderId: number): void;
    dispose(): Promise<void>;
}

export interface IBoundedPreviewGeometry {
    accumulator: IScanCleanupDocumentCanvasAccumulator;
    pageSize: IPdfPageSize | undefined;
    previewDpi: number;
    pageSourceDpi: number | undefined;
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
        options: { withFileTypes: true },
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

export interface IScanCleanupNativeDependencies {
    mainJobScratch?: IMainJobScratch;
    nativeAllowedPathRoot?: string;
    readFile?: IScanCleanupReadFile;
    stat?: typeof stat;
    open?: typeof open;
    getAvailableScratchBytes?: (directory: string) => Promise<number | null>;
    resolveRasterAdmissionPolicy: (options?: IScanCleanupOptions) => IScanCleanupRasterAdmissionPolicy;
    getPageCount: typeof getPdfPageCount;
    getPageSizeStore: (
        pdfPath: Parameters<typeof createPdfPageSizeStore>[0],
        options: Parameters<typeof createPdfPageSizeStore>[1],
    ) => IPdfPageSizeStore | Promise<IPdfPageSizeStore>;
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
    runQpdf?: TScanCleanupRunQpdf;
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
        limits?: {
            maxPixels?: number;
            maxDimensionPx?: number;
            maxMemoryBytes?: number;
        },
    ) => Promise<IPdfMrcLayers | null>;
    runWithDetectionLease?: <T>(
        jobId: string,
        signal: AbortSignal,
        rasterPolicy: IScanCleanupRasterAdmissionPolicy,
        options: IScanCleanupOptions | undefined,
        work: (brokerRun?: IJobBrokerRunContext, effectiveRasterPolicy?: IScanCleanupRasterAdmissionPolicy) => Promise<T>,
    ) => Promise<T>;
    getSourceStatIdentity?: (sourcePdfPath: string) => Promise<string>;
    materializeWorkingCopy: typeof ensureWorkingCopyMaterialized;
    materializeRequest: <T extends Pick<IScanCleanupDetectionRequest, 'sourcePdfPath'>>(
        request: T,
        senderId: number,
        signal: AbortSignal,
        dependencies: Pick<IScanCleanupNativeDependencies, 'materializeWorkingCopy'>,
    ) => Promise<T>;
    fileSystem?: IScanCleanupFileSystem;
}

export type IScanCleanupRasterDependencies = Pick<
    IScanCleanupNativeDependencies,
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
            IScanCleanupNativeDependencies,
            'renderPagePpm' | 'renderScanPage' | 'probeScanPageGeometry' | 'getRasterRecipeDigest' | 'getQpdfBinary' | 'runQpdf'
        >
    >;

export type IScanCleanupDetectionOwnerDependencies = Pick<
    IScanCleanupNativeDependencies,
    | 'runWithDetectionLease'
    | 'getPdftoppmBinary'
    | 'getQpdfBinary'
    | 'runQpdf'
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
 * a detection run so nested commands run under that lease rather than
 * competing for the broker's single leaf escape slot.
 */
export function bindScanCleanupTerminationProof<
    TDeps extends Pick<IScanCleanupNativeDependencies, 'getTempDir' | 'renderPage' | 'renderPagePpm' | 'runSidecar'> &
        Partial<
            Pick<
                IScanCleanupNativeDependencies,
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
        const withBrokerRun = (structured as { withBrokerRun?: (run: IJobBrokerRunContext) => TScanCleanupRenderPageStructured })
            .withBrokerRun;
        const bound = withBrokerRun !== undefined ? withBrokerRun(brokerRun) : structured;
        return (request) =>
            bound({
                ...request,
                onTerminationProof: mergeBoundBrokerRun(brokerRun, undefined, request.onTerminationProof).onTerminationProof,
            });
    };
    const wrapRenderPage = (render: IScanCleanupNativeDependencies['renderPage']): IScanCleanupNativeDependencies['renderPage'] => {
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
        return wrapped;
    };
    const boundRenderScanPage = wrapStructuredRender(dependencies.renderScanPage);
    return {
        ...dependencies,
        renderPage: wrapRenderPage(dependencies.renderPage),
        renderPagePpm: wrapRenderPage(dependencies.renderPagePpm),
        ...(boundRenderScanPage === undefined ? {} : { renderScanPage: boundRenderScanPage }),
        ...(dependencies.renderPageBatch === undefined
            ? {}
            : {
                  renderPageBatch: (input) => {
                      const { onTerminationProof: innerProof, brokerRun: innerBrokerRun, ...restInput } = input;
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
                      limits,
                  ) =>
                      dependencies.extractMrcLayers!(
                          sourcePdfPath,
                          pageNumber,
                          selectionMaskOutputPath,
                          backgroundOutputPath,
                          signal,
                          log,
                          mergeBoundBrokerRun(brokerRun, innerBrokerRun),
                          decryptScope,
                          limits,
                      ),
              }),
        runSidecar: (binaryPath, manifestPath, signal, log, onProgress, options) => {
            const { onTerminationProof: innerProof, brokerRun: innerBrokerRun, ...restOptions } = options ?? {};
            return dependencies.runSidecar(binaryPath, manifestPath, signal, log, onProgress, {
                allowedPathRoot: dependencies.nativeAllowedPathRoot ?? dependencies.getTempDir(),
                ...(dependencies.isPreviewPending === undefined ? {} : { isPreviewPending: dependencies.isPreviewPending }),
                ...restOptions,
                brokerRun: mergeBoundBrokerRun(brokerRun, innerBrokerRun, innerProof),
            });
        },
    };
}
