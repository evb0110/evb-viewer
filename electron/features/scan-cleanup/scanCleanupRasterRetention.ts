import { randomUUID } from 'crypto';
import { link } from 'node:fs/promises';
import { join } from 'path';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import { isErrnoException } from '@contracts/runtimeGuards';
import type { IScanCleanupPreviewRequest } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import type { IPdfJobDecryptScope } from '@electron/pdf/sourceDpiDetection';
import { resolveRasterHandoff } from '@evb/scan-cleanup/core/resolveRasterHandoff';
import {
    composeScanCleanupHostRasterRoi,
    resolveScanCleanupHostPageGeometry,
    type IScanCleanupClaimedRetainedAnalysisRaster,
    type IScanCleanupClaimRetainedAnalysisRasterInput,
} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { isSameFileIdentity, readFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import type {
    IDetectedPageRaster,
    IScanCleanupPageRasterSource,
    IScanCleanupRasterBox,
    IScanCleanupRasterRoi,
    IScanCleanupSourceWitness,
    TScanCleanupQuarterRotation,
    TScanCleanupRasterBackend,
    TScanCleanupRasterGrid,
} from '@evb/scan-cleanup/core/types';
import {
    detectPageRasterFromPageSize,
    normalizeScanCleanupUserUnit,
    scaleDetectedPageRasterForUserUnit,
} from '@evb/scan-cleanup/core/types';
import {
    RAW_RASTER_RETENTION_PREFIX,
    RASTER_PAGE_SOURCE_CACHE_LIMIT,
    RASTER_PAGE_SOURCE_PROBE_BATCH_PAGES,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import type {
    IRetainedDocument,
    IRetainedRawRaster,
    IScanCleanupRasterRetention,
    IScanCleanupRasterDependencies,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import {
    createScanCleanupPathOperationQueue,
    closeScanCleanupPageSizeStores,
    createScanCleanupRasterKey,
    createScanCleanupRasterRemovalCoordinator,
    stableScanCleanupRasterPath,
    requireScanCleanupRasterDependencies,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionIo';
import { getActiveJobBrokerLease, type IJobBrokerRunContext } from '@electron/resources/jobBroker';
import {
    createScanCleanupOwnerBoundProbeLifecycle,
    createScanCleanupRasterMeasurements,
    resolveScanCleanupDocumentMeasurement,
    resolveScanCleanupDocumentPageMeasurement,
    runWithScanCleanupPageSizeCallerContext,
    ScanCleanupOwnerAbandonedProbeError,
    unwrapScanCleanupOwnerAbandonedError,
    wrapScanCleanupOwnerAbandonedError,
} from '@electron/features/scan-cleanup/scanCleanupRasterMeasurement';
const logger = createLogger('scan-cleanup-raster-retention');
// Enough for switching between a few open documents without reopening them.
const SCAN_CLEANUP_IDLE_DOCUMENT_LIMIT = 4;
const RECEIPT_BOX_EPSILON = 1e-4;
const RECEIPT_SCALAR_EPSILON = 1e-6;

export interface IRetainedRasterProducerReceipt {
    readonly sourcePdfPath: string;
    readonly sourceRevision: string;
    readonly sourceWitness: IScanCleanupSourceWitness;
    readonly rasterRecipeDigest: string;
    readonly backend: TScanCleanupRasterBackend;
    readonly pageNumber: number;
    readonly grid: TScanCleanupRasterGrid;
    readonly box: IScanCleanupRasterBox;
    readonly roi?: IScanCleanupRasterRoi | undefined;
    readonly rotation: TScanCleanupQuarterRotation;
    readonly userUnit: number;
    readonly physicalDpi: number;
    readonly format: 'ppm' | 'png';
    readonly width: number;
    readonly height: number;
    readonly annotations: 'exclude' | 'include';
    readonly maxPixels: number;
    readonly maxDimensionPx: number;
}

export type TRetainedRasterProducerReceiptInput = Omit<IRetainedRasterProducerReceipt, 'format'>;

export interface IClaimRetainedAnalysisRasterOptions {
    link?: ((existingPath: string, newPath: string) => Promise<void>) | undefined;
    readSourceWitness?: ((filePath: string) => Promise<IFileIdentity | null>) | undefined;
}

interface IScanCleanupRetentionReceiptController {
    retainWithReceipt: (
        rendered: Omit<IRetainedRawRaster, 'path'> & { scratchPath: string },
        receipt: TRetainedRasterProducerReceiptInput,
        claimId?: string,
    ) => Promise<IRetainedRawRaster>;
    claimRetainedAnalysisRaster: (
        input: IScanCleanupClaimRetainedAnalysisRasterInput,
        options?: IClaimRetainedAnalysisRasterOptions,
    ) => Promise<IScanCleanupClaimedRetainedAnalysisRaster | null>;
    getReceipt: (
        document: IRetainedDocument,
        pageNumber: number,
        dpi: number,
        view?: 'mediabox',
    ) => IRetainedRasterProducerReceipt | undefined;
}

const retentionReceiptControllers = new WeakMap<object, IScanCleanupRetentionReceiptController>();

function isNonEmptyString(value: unknown): value is string {
    return typeof value === 'string' && value.length > 0;
}

function isValidSourceWitness(witness: IScanCleanupSourceWitness | undefined): witness is IScanCleanupSourceWitness {
    return (
        witness !== undefined &&
        isNonEmptyString(witness.dev) &&
        isNonEmptyString(witness.ino) &&
        isNonEmptyString(witness.size) &&
        isNonEmptyString(witness.mtimeNs)
    );
}

function isValidRasterBox(box: IScanCleanupRasterBox | undefined): box is IScanCleanupRasterBox {
    return (
        box !== undefined &&
        Number.isFinite(box.xPoints) &&
        Number.isFinite(box.yPoints) &&
        Number.isFinite(box.widthPoints) &&
        Number.isFinite(box.heightPoints) &&
        box.widthPoints > 0 &&
        box.heightPoints > 0
    );
}

function isValidRasterRoi(roi: IScanCleanupRasterRoi | undefined): boolean {
    if (roi === undefined) {
        return true;
    }
    return (
        Number.isSafeInteger(roi.x) &&
        roi.x >= 0 &&
        Number.isSafeInteger(roi.y) &&
        roi.y >= 0 &&
        Number.isSafeInteger(roi.width) &&
        roi.width >= 1 &&
        Number.isSafeInteger(roi.height) &&
        roi.height >= 1
    );
}

function isValidReceiptForRaster(receipt: IRetainedRasterProducerReceipt, raster: IRetainedRawRaster): boolean {
    return (
        isNonEmptyString(receipt.sourcePdfPath) &&
        receipt.sourcePdfPath === raster.document.sourcePdfPath &&
        isNonEmptyString(receipt.sourceRevision) &&
        receipt.sourceRevision === raster.document.documentRevision &&
        isValidSourceWitness(receipt.sourceWitness) &&
        isNonEmptyString(receipt.rasterRecipeDigest) &&
        receipt.rasterRecipeDigest === raster.document.rasterRecipeDigest &&
        (receipt.backend === 'exact-scan' || receipt.backend === 'host') &&
        Number.isSafeInteger(receipt.pageNumber) &&
        receipt.pageNumber === raster.pageNumber &&
        receipt.pageNumber >= 1 &&
        (receipt.grid === 'cropbox' || receipt.grid === 'mediabox' || receipt.grid === 'mediabox-slice') &&
        isValidRasterBox(receipt.box) &&
        isValidRasterRoi(receipt.roi) &&
        (receipt.rotation === 0 || receipt.rotation === 90 || receipt.rotation === 180 || receipt.rotation === 270) &&
        Number.isFinite(receipt.userUnit) &&
        receipt.userUnit > 0 &&
        Number.isFinite(receipt.physicalDpi) &&
        receipt.physicalDpi > 0 &&
        (receipt.format === 'ppm' || receipt.format === 'png') &&
        Number.isSafeInteger(receipt.width) &&
        receipt.width === raster.width &&
        receipt.width >= 1 &&
        Number.isSafeInteger(receipt.height) &&
        receipt.height === raster.height &&
        receipt.height >= 1 &&
        (receipt.annotations === 'exclude' || receipt.annotations === 'include') &&
        Number.isFinite(receipt.maxPixels) &&
        receipt.maxPixels > 0 &&
        Number.isFinite(receipt.maxDimensionPx) &&
        receipt.maxDimensionPx > 0
    );
}

function boxesEqual(first: IScanCleanupRasterBox, second: IScanCleanupRasterBox): boolean {
    return (
        Math.abs(first.xPoints - second.xPoints) <= RECEIPT_BOX_EPSILON &&
        Math.abs(first.yPoints - second.yPoints) <= RECEIPT_BOX_EPSILON &&
        Math.abs(first.widthPoints - second.widthPoints) <= RECEIPT_BOX_EPSILON &&
        Math.abs(first.heightPoints - second.heightPoints) <= RECEIPT_BOX_EPSILON
    );
}

function roisEqual(first: IScanCleanupRasterRoi | undefined, second: IScanCleanupRasterRoi | undefined): boolean {
    if (first === undefined || second === undefined) {
        return first === undefined && second === undefined;
    }
    return first.x === second.x && first.y === second.y && first.width === second.width && first.height === second.height;
}

async function detectRasterFormatByMagicBytes(
    openFile: (
        path: string,
        flags: 'r',
    ) => Promise<{
        read: (buffer: Uint8Array, offset: number, length: number, position: number) => Promise<{ bytesRead: number }>;
        close: () => Promise<void>;
    }>,
    filePath: string,
): Promise<'png' | 'ppm' | null> {
    let handle:
        | {
              read: (buffer: Uint8Array, offset: number, length: number, position: number) => Promise<{ bytesRead: number }>;
              close: () => Promise<void>;
          }
        | undefined;
    try {
        handle = await openFile(filePath, 'r');
        const header = Buffer.alloc(8);
        const { bytesRead } = await handle.read(header, 0, header.byteLength, 0);
        if (
            bytesRead >= 8 &&
            header[0] === 0x89 &&
            header[1] === 0x50 &&
            header[2] === 0x4e &&
            header[3] === 0x47 &&
            header[4] === 0x0d &&
            header[5] === 0x0a &&
            header[6] === 0x1a &&
            header[7] === 0x0a
        ) {
            return 'png';
        }
        if (
            bytesRead >= 3 &&
            header[0] === 0x50 &&
            header[1] === 0x36 &&
            (header[2] === 0x09 ||
                header[2] === 0x0a ||
                header[2] === 0x0b ||
                header[2] === 0x0c ||
                header[2] === 0x0d ||
                header[2] === 0x20 ||
                header[2] === 0x23)
        ) {
            return 'ppm';
        }
        return null;
    } catch {
        return null;
    } finally {
        await handle?.close().catch(() => undefined);
    }
}

export function retainScanCleanupRasterWithReceipt(
    retention: Pick<IScanCleanupRasterRetention, 'retain'>,
    rendered: Omit<IRetainedRawRaster, 'path'> & { scratchPath: string },
    receipt: TRetainedRasterProducerReceiptInput,
    claimId?: string,
): Promise<IRetainedRawRaster> {
    const controller = retentionReceiptControllers.get(retention);
    if (controller === undefined) {
        return retention.retain(rendered, claimId);
    }
    return controller.retainWithReceipt(rendered, receipt, claimId);
}

export function claimRetainedAnalysisRasterFromRetention(
    retention: IScanCleanupRasterRetention,
    input: IScanCleanupClaimRetainedAnalysisRasterInput,
    options?: IClaimRetainedAnalysisRasterOptions,
): Promise<IScanCleanupClaimedRetainedAnalysisRaster | null> {
    const controller = retentionReceiptControllers.get(retention);
    if (controller === undefined) {
        return Promise.resolve(null);
    }
    return controller.claimRetainedAnalysisRaster(input, options);
}

export function getRetainedRasterProducerReceipt(
    retention: IScanCleanupRasterRetention,
    document: IRetainedDocument,
    pageNumber: number,
    dpi: number,
    view?: 'mediabox',
): IRetainedRasterProducerReceipt | undefined {
    return retentionReceiptControllers.get(retention)?.getReceipt(document, pageNumber, dpi, view);
}

export function scanCleanupRasterRetention(dependencies: IScanCleanupRasterDependencies): IScanCleanupRasterRetention {
    const requiredDependencies = requireScanCleanupRasterDependencies(dependencies);
    const { fileSystem, getAvailableScratchBytes, getSourceStatIdentity } = requiredDependencies;
    const documents = new Map<string, IRetainedDocument>();
    const opening = new Map<string, Promise<IRetainedDocument>>();
    const rasters = new Map<string, IRetainedRawRaster>();
    const rasterReceipts = new Map<string, IRetainedRasterProducerReceipt>();
    const adoptedRasters = new Set<string>();
    let retainedBytes = 0;
    let root: Promise<string> | null = null;
    let budget: Promise<number> | null = null;
    const pendingStoreClosures = new Set<Promise<void>>();
    const documentGenerations = new WeakMap<IRetainedDocument, number>();
    const rasterClaims = new Map<string, Set<string>>();
    const canceledClaims = new Set<string>();
    const activeClaimOperations = new Map<string, number>();
    const claimFenceKey = (document: IRetainedDocument, claimId: string) =>
        [claimId, document.sourcePdfPath, document.documentRevision, document.sourceStatIdentity].join('\u0000');
    const senderIdFromClaim = (claimId: string) => {
        const match = /^scan-cleanup:(\d+):/u.exec(claimId);
        if (match === null) {
            return undefined;
        }
        return Number(match[1]);
    };
    const rememberClaimOwner = (document: IRetainedDocument, claimId: string | undefined) => {
        if (claimId === undefined) {
            return;
        }
        const senderId = senderIdFromClaim(claimId);
        if (senderId !== undefined) {
            document.rendererOwners.add(senderId);
        }
    };
    const beginClaimOperation = (document: IRetainedDocument, claimId: string) => {
        const key = claimFenceKey(document, claimId);
        activeClaimOperations.set(key, (activeClaimOperations.get(key) ?? 0) + 1);
        return key;
    };
    const finishClaimOperation = (key: string) => {
        const active = activeClaimOperations.get(key) ?? 0;
        if (active <= 1) {
            activeClaimOperations.delete(key);
        } else {
            activeClaimOperations.set(key, active - 1);
        }
        if (!activeClaimOperations.has(key)) {
            canceledClaims.delete(key);
        }
    };
    const enqueuePathOperation = createScanCleanupPathOperationQueue();
    const removal = createScanCleanupRasterRemovalCoordinator({
        enqueue: enqueuePathOperation,
        rasters,
        removePath: fileSystem.rm,
    });
    const { pendingCleanups: pendingPathCleanups, remove, removeQuietly, removeRaster } = removal;
    let disposed = false;
    const documentKey = (sourcePdfPath: string, documentRevision: string, sourceStatIdentity: string, rasterRecipeDigest?: string) =>
        JSON.stringify([sourcePdfPath, documentRevision, sourceStatIdentity, rasterRecipeDigest ?? null]);
    const forget = (key: string, raster: IRetainedRawRaster) => {
        rasters.delete(key);
        rasterReceipts.delete(key);
        adoptedRasters.delete(key);
        retainedBytes = Math.max(0, retainedBytes - raster.sizeBytes);
    };
    const ensureRoot = () => {
        root ??= (async () => {
            const path = join(dependencies.getTempDir(), `${RAW_RASTER_RETENTION_PREFIX}${randomUUID()}-${process.pid}`);
            await fileSystem.rm(path, {
                force: true,
                recursive: true,
            });
            await fileSystem.mkdir(path, { recursive: true });
            return path;
        })();
        return root;
    };
    const resolveBudgetBytes = () => {
        budget ??= ensureRoot()
            .then((path) => resolveRasterHandoff([], path, getAvailableScratchBytes))
            .then((handoff) => handoff.budgetBytes ?? 0);
        return budget;
    };
    const removeDocumentWhenIdle = (document: IRetainedDocument) => {
        const key = documentKey(
            document.sourcePdfPath,
            document.documentRevision,
            document.sourceStatIdentity,
            document.rasterRecipeDigest,
        );
        if (documents.get(key) === document) {
            documents.delete(key);
        }
        for (const [key, raster] of rasters) {
            if (raster.document === document) {
                forget(key, raster);
                rasterClaims.delete(key);
                removeRaster(raster);
            }
        }
        document.lifetime.abort(new DOMException('Scan cleanup document was closed', 'AbortError'));
        const storesClosed = closeScanCleanupPageSizeStores(document, pendingStoreClosures);
        void Promise.all([document.dir, storesClosed]).then(
            ([directory]) => remove(directory),
            () => undefined,
        );
    };
    const discard = (document: IRetainedDocument) => {
        documentGenerations.set(document, (documentGenerations.get(document) ?? 0) + 1);
        document.removeWhenIdle = true;
        if (document.pinned > 0) {
            return;
        }
        removeDocumentWhenIdle(document);
    };
    const prune = async () => {
        const budgetBytes = await resolveBudgetBytes();
        for (const [key, raster] of rasters) {
            if (retainedBytes <= budgetBytes) {
                return;
            }
            if (raster.document.pinned > 0) {
                continue;
            }
            forget(key, raster);
            rasterClaims.delete(key);
            removeRaster(raster);
        }
    };
    // Raster bytes have a budget; the documents holding them need one too, or
    // each closed document keeps its geometry store and directory until the
    // service ends. Only the most recently used idle documents stay reusable.
    const pruneIdleDocuments = () => {
        const idle = [...documents.values()].filter((document) => document.pinned === 0 && document.claims.size === 0);
        idle.slice(0, Math.max(0, idle.length - SCAN_CLEANUP_IDLE_DOCUMENT_LIMIT)).forEach(removeDocumentWhenIdle);
    };
    const resolveDocument = async (request: Pick<IScanCleanupPreviewRequest, 'sourcePdfPath' | 'documentRevision'>, claimId?: string) => {
        if (disposed) {
            throw new DOMException('Scan cleanup raster retention is disposed', 'AbortError');
        }
        const sourceStatIdentity = await getSourceStatIdentity(request.sourcePdfPath);
        const rasterRecipeDigest =
            dependencies.getRasterRecipeDigest === undefined ? undefined : await dependencies.getRasterRecipeDigest();
        if (disposed) {
            throw new DOMException('Scan cleanup raster retention is disposed', 'AbortError');
        }
        const key = documentKey(request.sourcePdfPath, request.documentRevision, sourceStatIdentity, rasterRecipeDigest);
        const current = documents.get(key);
        const retireSupersededDocuments = () => {
            for (const [existingKey, existing] of documents) {
                if (existingKey !== key && existing.sourcePdfPath === request.sourcePdfPath) {
                    // A pinned superseded document remains usable until its
                    // last owner releases it; discard() marks it for removal
                    // and the final release closes its stores and scratch.
                    discard(existing);
                }
            }
        };
        if (
            current &&
            current.documentRevision === request.documentRevision &&
            current.sourceStatIdentity === sourceStatIdentity &&
            current.rasterRecipeDigest === rasterRecipeDigest &&
            !current.removeWhenIdle
        ) {
            retireSupersededDocuments();
            documents.delete(key);
            documents.set(key, current);
            current.retireWhenIdle = false;
            current.pinned += 1;
            if (claimId !== undefined) {
                current.claims.set(claimId, (current.claims.get(claimId) ?? 0) + 1);
                rememberClaimOwner(current, claimId);
            }
            return current;
        }
        if (current) {
            discard(current);
        }
        retireSupersededDocuments();
        if (disposed) {
            throw new DOMException('Scan cleanup raster retention is disposed', 'AbortError');
        }
        const claims = new Map<string, number>();
        if (claimId !== undefined) {
            claims.set(claimId, 1);
        }
        const document: IRetainedDocument = {
            dir: ensureRoot().then(async (path) => {
                if (disposed) {
                    throw new DOMException('Scan cleanup raster retention is disposed', 'AbortError');
                }
                const dir = join(path, randomUUID());
                await fileSystem.mkdir(dir, { recursive: true });
                if (disposed) {
                    await fileSystem.rm(dir, {
                        force: true,
                        recursive: true,
                    });
                    throw new DOMException('Scan cleanup raster retention is disposed', 'AbortError');
                }
                return dir;
            }),
            documentRevision: request.documentRevision,
            lifetime: new AbortController(),
            sourceStatIdentity,
            ...(rasterRecipeDigest === undefined ? {} : { rasterRecipeDigest }),
            pageCount: null,
            pageSizeStore: null,
            sourceDpiByPage: new Map(),
            rasterPageSource: null,
            rasterPageSourceStore: null,
            previewDocumentFacts: null,
            previewCanvasBySignature: new Map(),
            pageGeometryDpi: null,
            pageSizeStores: new Set(),
            rendererOwners: new Set(),
            pinned: 1,
            claims,
            removeWhenIdle: false,
            sourcePdfPath: request.sourcePdfPath,
        };
        rememberClaimOwner(document, claimId);
        documents.set(key, document);
        return document;
    };
    const measurements = createScanCleanupRasterMeasurements({
        dependencies,
        documentGenerations,
        disposed: () => disposed,
    });
    const { resolveBasePageSizeStore, resolvePageCount, resolvePageSizeStore } = measurements;
    interface ISharedProbeCaller {
        brokerRun?: IJobBrokerRunContext;
        signal: AbortSignal;
        decryptScope?: IPdfJobDecryptScope;
    }
    const resolveRasterPageSource = async (
        document: IRetainedDocument,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
        decryptScope?: IPdfJobDecryptScope,
    ): Promise<IScanCleanupPageRasterSource> => {
        const baseSource = await resolveScanCleanupDocumentMeasurement(
            {
                read: () => document.rasterPageSource,
                write: (value) => {
                    document.rasterPageSource = value;
                },
            },
            signal,
            async () => {
                const detected = (await dependencies.isRasterDetectionAvailable?.()) ?? dependencies.detectRasterPages !== undefined;
                document.lifetime.signal.throwIfAborted();
                let pageSizeStore: IPdfPageSizeStore | null = null;
                try {
                    pageSizeStore = await resolveBasePageSizeStore(document, signal, brokerRun);
                    document.lifetime.signal.throwIfAborted();
                    document.rasterPageSourceStore = pageSizeStore;
                } catch (error) {
                    logger.warn('Scan cleanup could not open page geometry for raster facts', { error: getErrorMessage(error) });
                }
                const rasterPageSizeStore = pageSizeStore?.fork?.() ?? pageSizeStore;
                if (rasterPageSizeStore !== null && rasterPageSizeStore !== pageSizeStore) {
                    document.pageSizeStores.add(rasterPageSizeStore);
                }
                const serializePageReads = rasterPageSizeStore === pageSizeStore;
                let pageReadTail = Promise.resolve();
                const readPageSize = async (pageNumber: number) => {
                    if (rasterPageSizeStore === null) {
                        return undefined;
                    }
                    if (!serializePageReads) {
                        return rasterPageSizeStore.getPage(pageNumber);
                    }
                    const read = pageReadTail.then(() => rasterPageSizeStore.getPage(pageNumber));
                    pageReadTail = read.then(
                        () => undefined,
                        () => undefined,
                    );
                    return read;
                };
                interface IPendingRasterRead {
                    waiter: PromiseWithResolvers<IDetectedPageRaster | undefined>;
                    callers: ISharedProbeCaller[];
                }
                const pageRasterCache = new Map<number, Promise<IDetectedPageRaster | undefined>>();
                // One read per page until it settles: the LRU below may evict a
                // pending promise, and a second request must join it, not replace it.
                const pendingRasterReads = new Map<number, IPendingRasterRead>();
                let rasterReadFlushScheduled = false;
                let documentDpi: number | null = null;
                const observeRaster = (raster: IDetectedPageRaster | undefined) => {
                    if (raster !== undefined && Number.isFinite(raster.dpi) && raster.dpi > 0) {
                        documentDpi = Math.max(documentDpi ?? 0, raster.dpi);
                    }
                    return raster;
                };
                const flushRasterReads = () => {
                    rasterReadFlushScheduled = false;
                    if (pendingRasterReads.size === 0) {
                        return;
                    }
                    const entries = [...pendingRasterReads.entries()].slice(0, RASTER_PAGE_SOURCE_PROBE_BATCH_PAGES);
                    for (const [pageNumber] of entries) {
                        pendingRasterReads.delete(pageNumber);
                    }
                    const pageNumbers = entries.map(([pageNumber]) => pageNumber);
                    const ownerCaller = entries
                        .flatMap(([, entry]) => entry.callers)
                        .find((caller) => !caller.signal.aborted && getActiveJobBrokerLease(caller.brokerRun) !== undefined);
                    const ownerDecryptScope =
                        ownerCaller?.decryptScope ??
                        entries
                            .flatMap(([, entry]) => entry.callers)
                            .find((caller) => !caller.signal.aborted && caller.decryptScope !== undefined)?.decryptScope;
                    const batchLifecycle = createScanCleanupOwnerBoundProbeLifecycle(document.lifetime.signal, ownerCaller, () => {
                        for (const [pageNumber, { waiter }] of entries) {
                            if (pageRasterCache.get(pageNumber) === waiter.promise) {
                                pageRasterCache.delete(pageNumber);
                            }
                        }
                    });
                    void runWithScanCleanupPageSizeCallerContext(
                        {
                            documentSignal: document.lifetime.signal,
                            callerSignal: batchLifecycle.probeSignal,
                            ...(batchLifecycle.probeBrokerRun === undefined ? {} : { brokerRun: batchLifecycle.probeBrokerRun }),
                        },
                        () =>
                            Promise.all(
                                pageNumbers.map(async (pageNumber) => {
                                    try {
                                        return await readPageSize(pageNumber);
                                    } catch (error) {
                                        if (
                                            document.lifetime.signal.aborted ||
                                            batchLifecycle.probeSignal.aborted ||
                                            getUnprovenNativeTerminationDetail(error) !== undefined
                                        ) {
                                            throw error;
                                        }
                                        logger.warn('Scan cleanup could not read page geometry for raster facts', {
                                            pageNumber,
                                            error: getErrorMessage(error),
                                        });
                                        return undefined;
                                    }
                                }),
                            ),
                    )
                        .then(async (pageSizes) => {
                            const rasters = pageSizes.map((pageSize) =>
                                pageSize === undefined ? undefined : detectPageRasterFromPageSize(pageSize),
                            );
                            // Geometry measures the dominant image but cannot say whether
                            // the page carries a compact bilevel layer. That structural
                            // fact comes from the probe, as it does for conversion, so a
                            // page's preview and its output agree on its representation.
                            // Without it a measured page keeps its geometry and is not
                            // proven bilevel; a page with neither fails its read.
                            let probeError: unknown = null;
                            const probed =
                                dependencies.detectRasterPages === undefined
                                    ? undefined
                                    : await dependencies
                                          .detectRasterPages(
                                              document.sourcePdfPath,
                                              batchLifecycle.probeSignal,
                                              pageNumbers,
                                              batchLifecycle.probeBrokerRun,
                                              ...(ownerDecryptScope === undefined ? [] : [ownerDecryptScope]),
                                          )
                                          .catch((error: unknown) => {
                                              if (batchLifecycle.abandonedByOwner()) {
                                                  throw wrapScanCleanupOwnerAbandonedError(error);
                                              }
                                              if (
                                                  document.lifetime.signal.aborted ||
                                                  batchLifecycle.probeSignal.aborted ||
                                                  getUnprovenNativeTerminationDetail(error) !== undefined ||
                                                  (error as { code?: unknown })?.code === 'SOURCE_REPLACED' ||
                                                  rasters.every((raster) => raster === undefined)
                                              ) {
                                                  throw error;
                                              }
                                              logger.warn('Scan cleanup could not probe page structure for raster facts', {
                                                  error: getErrorMessage(error),
                                              });
                                              probeError = error;
                                              return undefined;
                                          });
                            const probedRasters =
                                probed === undefined
                                    ? []
                                    : await Promise.all(
                                          pageNumbers.map(async (pageNumber, index) =>
                                              scaleDetectedPageRasterForUserUnit(
                                                  await Promise.resolve(probed.getPageRaster(pageNumber)),
                                                  pageSizes[index]?.userUnit,
                                              ),
                                          ),
                                      );
                            const hasNonUnitPage = pageSizes.some((pageSize) => normalizeScanCleanupUserUnit(pageSize?.userUnit) !== 1);
                            if (!hasNonUnitPage && probed?.documentDpi !== undefined && probed.documentDpi !== null) {
                                documentDpi = Math.max(documentDpi ?? 0, probed.documentDpi);
                            }
                            for (const [index, [, { waiter }]] of entries.entries()) {
                                const measured = rasters[index];
                                const structure = probedRasters[index];
                                if (measured === undefined && probeError !== null) {
                                    waiter.reject(probeError);
                                    continue;
                                }
                                const preserveDominantBilevelGrid =
                                    measured !== undefined &&
                                    structure !== undefined &&
                                    structure.hasDominantBilevelLayer === true &&
                                    Number.isFinite(structure.dpi) &&
                                    structure.dpi > measured.dpi;
                                waiter.resolve(
                                    observeRaster(
                                        measured === undefined || structure === undefined
                                            ? (measured ?? structure)
                                            : {
                                                  ...measured,
                                                  ...(preserveDominantBilevelGrid
                                                      ? {
                                                            dpi: structure.dpi,
                                                            width: structure.width,
                                                            height: structure.height,
                                                        }
                                                      : {}),
                                                  ...(structure.hasBilevelLayer === undefined
                                                      ? {}
                                                      : { hasBilevelLayer: structure.hasBilevelLayer }),
                                                  ...(structure.hasDominantBilevelLayer === undefined
                                                      ? {}
                                                      : { hasDominantBilevelLayer: structure.hasDominantBilevelLayer }),
                                                  ...(structure.backgroundDpi === undefined
                                                      ? {}
                                                      : { backgroundDpi: structure.backgroundDpi }),
                                              },
                                    ),
                                );
                            }
                        })
                        .catch((error: unknown) => {
                            const rejection = batchLifecycle.abandonedByOwner() ? wrapScanCleanupOwnerAbandonedError(error) : error;
                            // These waiters already left the pending map, so whatever
                            // fails, the geometry read or the probe after it, must
                            // settle them here; resolved waiters ignore the rejection.
                            for (const [, { waiter }] of entries) {
                                waiter.reject(rejection);
                            }
                        })
                        .finally(() => {
                            batchLifecycle.cleanup();
                            if (pendingRasterReads.size > 0) {
                                rasterReadFlushScheduled = true;
                                void Promise.resolve().then(flushRasterReads);
                            }
                        });
                };
                const readRasterPage = (pageNumber: number, caller?: ISharedProbeCaller) => {
                    const pending = pendingRasterReads.get(pageNumber);
                    if (pending !== undefined) {
                        if (caller !== undefined) {
                            pending.callers.push(caller);
                        }
                        return pending.waiter.promise;
                    }
                    const waiter = Promise.withResolvers<IDetectedPageRaster | undefined>();
                    pendingRasterReads.set(pageNumber, {
                        waiter,
                        callers: caller === undefined ? [] : [caller],
                    });
                    if (!rasterReadFlushScheduled) {
                        rasterReadFlushScheduled = true;
                        void Promise.resolve().then(flushRasterReads);
                    }
                    return waiter.promise;
                };
                const getPageRasterWithCaller = async (
                    pageNumber: number,
                    caller?: ISharedProbeCaller,
                ): Promise<IDetectedPageRaster | undefined> => {
                    for (;;) {
                        const cached = pageRasterCache.get(pageNumber);
                        let pending: Promise<IDetectedPageRaster | undefined>;
                        if (cached !== undefined) {
                            if (caller !== undefined) {
                                pendingRasterReads.get(pageNumber)?.callers.push(caller);
                            }
                            pageRasterCache.delete(pageNumber);
                            pageRasterCache.set(pageNumber, cached);
                            pending = cached;
                        } else {
                            pending = readRasterPage(pageNumber, caller);
                            pageRasterCache.set(pageNumber, pending);
                            if (pageRasterCache.size > RASTER_PAGE_SOURCE_CACHE_LIMIT) {
                                const oldest = pageRasterCache.keys().next().value;
                                if (oldest !== undefined && oldest !== pageNumber) {
                                    pageRasterCache.delete(oldest);
                                }
                            }
                            const started = pending;
                            void started.catch(() => {
                                if (pageRasterCache.get(pageNumber) === started) {
                                    pageRasterCache.delete(pageNumber);
                                }
                            });
                        }
                        try {
                            return await pending;
                        } catch (error) {
                            if (
                                error instanceof ScanCleanupOwnerAbandonedProbeError &&
                                !document.lifetime.signal.aborted &&
                                !caller?.signal.aborted
                            ) {
                                continue;
                            }
                            throw unwrapScanCleanupOwnerAbandonedError(error);
                        }
                    }
                };
                document.rasterPageSourceReader = getPageRasterWithCaller;
                const source: IScanCleanupPageRasterSource = {
                    detected,
                    get documentDpi() {
                        return Math.max(documentDpi ?? 0, document.pageGeometryDpi ?? 0) || null;
                    },
                    getPageRaster: (pageNumber) => getPageRasterWithCaller(pageNumber),
                };
                return source;
            },
        );
        if (brokerRun === undefined && decryptScope === undefined) {
            return baseSource;
        }
        return {
            detected: baseSource.detected,
            get documentDpi() {
                return baseSource.documentDpi ?? null;
            },
            getPageRaster: (pageNumber) =>
                document.rasterPageSourceReader !== undefined && document.rasterPageSourceReader !== null
                    ? document.rasterPageSourceReader(pageNumber, {
                          ...(brokerRun === undefined ? {} : { brokerRun }),
                          signal,
                          ...(decryptScope === undefined ? {} : { decryptScope }),
                      })
                    : baseSource.getPageRaster(pageNumber),
        };
    };
    const resolveSourceDpi = async (
        document: IRetainedDocument,
        pageNumber: number,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
        decryptScope?: IPdfJobDecryptScope,
    ): Promise<number | null> => {
        for (;;) {
            try {
                return await resolveScanCleanupDocumentPageMeasurement(document.sourceDpiByPage, pageNumber, signal, () => {
                    if (dependencies.detectSourceDpi === undefined) {
                        return Promise.resolve(null);
                    }
                    let startedPromise: Promise<number | null> | null = null;
                    const probeLifecycle = createScanCleanupOwnerBoundProbeLifecycle(
                        document.lifetime.signal,
                        {
                            ...(brokerRun === undefined ? {} : { brokerRun }),
                            signal,
                            ...(decryptScope === undefined ? {} : { decryptScope }),
                        },
                        () => {
                            if (startedPromise !== null && document.sourceDpiByPage.get(pageNumber) === startedPromise) {
                                document.sourceDpiByPage.delete(pageNumber);
                            }
                        },
                    );
                    startedPromise = (async () => {
                        try {
                            return await dependencies.detectSourceDpi!(
                                document.sourcePdfPath,
                                pageNumber,
                                probeLifecycle.probeSignal,
                                probeLifecycle.probeBrokerRun,
                                ...(decryptScope === undefined ? [] : [decryptScope]),
                            );
                        } catch (error) {
                            if (probeLifecycle.abandonedByOwner()) {
                                throw wrapScanCleanupOwnerAbandonedError(error);
                            }
                            throw error;
                        } finally {
                            probeLifecycle.cleanup();
                        }
                    })();
                    return startedPromise;
                });
            } catch (error) {
                if (error instanceof ScanCleanupOwnerAbandonedProbeError && !signal.aborted && !document.lifetime.signal.aborted) {
                    continue;
                }
                throw unwrapScanCleanupOwnerAbandonedError(error);
            }
        }
    };
    const documentsFor = (sourcePdfPath: string, documentRevision: string) =>
        [...documents.values()].filter(
            (document) => document.sourcePdfPath === sourcePdfPath && document.documentRevision === documentRevision,
        );
    const invalidateDocumentClaim = (document: IRetainedDocument, claimId: string) => {
        const claimed = document.claims.get(claimId) ?? 0;
        const fenceKey = claimFenceKey(document, claimId);
        if (claimed === 0 && !activeClaimOperations.has(fenceKey)) {
            return false;
        }
        canceledClaims.add(fenceKey);
        document.claims.delete(claimId);
        document.pinned = Math.max(0, document.pinned - claimed);
        for (const [key, claims] of rasterClaims) {
            if (!claims.delete(claimId)) {
                continue;
            }
            if (claims.size === 0) {
                rasterClaims.delete(key);
            }
        }
        return true;
    };
    // One owner decides whether a released raster is dropped. A page lease
    // (releaseRaster) keeps it while the document has any pin left. An
    // eviction (evictRaster) is the owner giving up its own slot, so only
    // pins held by other owners keep it.
    const releasePageLease = async (
        document: IRetainedDocument,
        pageNumber: number,
        dpi: number,
        claimId: string | undefined,
        evicting: boolean,
        view?: 'mediabox',
    ) => {
        const key = createScanCleanupRasterKey(document, pageNumber, dpi, view);
        if (claimId !== undefined) {
            const claims = rasterClaims.get(key);
            if (!claims?.delete(claimId)) {
                return;
            }
            if (claims.size > 0) {
                return;
            }
            rasterClaims.delete(key);
        }
        if (adoptedRasters.has(key)) {
            return;
        }
        const raster = rasters.get(key);
        if (raster === undefined) {
            if (
                claimId === undefined &&
                documents.get(
                    documentKey(
                        document.sourcePdfPath,
                        document.documentRevision,
                        document.sourceStatIdentity,
                        document.rasterRecipeDigest,
                    ),
                ) === document &&
                !document.removeWhenIdle
            ) {
                const path = stableScanCleanupRasterPath(await document.dir, pageNumber, dpi, view);
                await enqueuePathOperation(path, async () => {
                    if (![...rasters.values()].some((current) => current.path === path)) {
                        await removeQuietly(path);
                    }
                });
            }
            return;
        }
        if (raster.document !== document) {
            return;
        }
        // A page claim is a read/use lease, not a cache eviction request.
        // Keep the retained raster available while its document is still
        // owned by another active operation.
        const ownPins = evicting && claimId !== undefined ? (document.claims.get(claimId) ?? 0) : 0;
        if (claimId !== undefined && document.pinned - ownPins > 0 && !document.removeWhenIdle) {
            return;
        }
        forget(key, raster);
        await enqueuePathOperation(raster.path, async () => {
            if (![...rasters.values()].some((current) => current.path === raster.path)) {
                await removeQuietly(raster.path);
            }
        });
    };
    const retainInternal = async (
        rendered: Omit<IRetainedRawRaster, 'path'> & { scratchPath: string },
        claimId?: string,
        receiptInput?: TRetainedRasterProducerReceiptInput,
    ) => {
        if (disposed) {
            throw new DOMException('Scan cleanup raster retention is disposed', 'AbortError');
        }
        const generation = documentGenerations.get(rendered.document) ?? 0;
        const path = stableScanCleanupRasterPath(await rendered.document.dir, rendered.pageNumber, rendered.dpi, rendered.view);
        const claimOperationKey = claimId === undefined ? undefined : beginClaimOperation(rendered.document, claimId);
        try {
            const raster = await enqueuePathOperation(path, async () => {
                if (
                    (documentGenerations.get(rendered.document) ?? 0) !== generation ||
                    (claimId !== undefined && canceledClaims.has(claimFenceKey(rendered.document, claimId)))
                ) {
                    throw new DOMException('Scan cleanup raster publication was invalidated', 'AbortError');
                }
                await dependencies.publishRaster(rendered.scratchPath, path, {
                    durable: false,
                    markMutationCommitStarted: false,
                });
                const detectedFormat = receiptInput === undefined ? null : await detectRasterFormatByMagicBytes(fileSystem.open, path);
                if (
                    (documentGenerations.get(rendered.document) ?? 0) !== generation ||
                    (claimId !== undefined && canceledClaims.has(claimFenceKey(rendered.document, claimId)))
                ) {
                    // The publication may have replaced a stable path that a
                    // different owner still has indexed and pinned. Only
                    // remove it when no current raster represents that path.
                    if (![...rasters.values()].some((current) => current.path === path)) {
                        await removeQuietly(path);
                    }
                    throw new DOMException('Scan cleanup raster publication was invalidated', 'AbortError');
                }
                const key = createScanCleanupRasterKey(rendered.document, rendered.pageNumber, rendered.dpi, rendered.view);
                const previous = rasters.get(key);
                if (previous) {
                    forget(key, previous);
                }
                adoptedRasters.delete(key);
                const nextRaster: IRetainedRawRaster = {
                    document: rendered.document,
                    dpi: rendered.dpi,
                    height: rendered.height,
                    pageNumber: rendered.pageNumber,
                    path,
                    sizeBytes: rendered.sizeBytes,
                    width: rendered.width,
                    ...(rendered.view === undefined ? {} : { view: rendered.view }),
                };
                rasters.set(key, nextRaster);
                if (receiptInput !== undefined && detectedFormat !== null) {
                    const candidateReceipt: IRetainedRasterProducerReceipt = {
                        ...receiptInput,
                        format: detectedFormat,
                    };
                    if (isValidReceiptForRaster(candidateReceipt, nextRaster)) {
                        rasterReceipts.set(key, candidateReceipt);
                    } else {
                        rasterReceipts.delete(key);
                    }
                } else {
                    rasterReceipts.delete(key);
                }
                if (claimId !== undefined) {
                    const claims = rasterClaims.get(key) ?? new Set<string>();
                    claims.add(claimId);
                    rasterClaims.set(key, claims);
                }
                retainedBytes += nextRaster.sizeBytes;
                return nextRaster;
            });
            await prune();
            return raster;
        } finally {
            if (claimOperationKey !== undefined) {
                finishClaimOperation(claimOperationKey);
            }
        }
    };
    const releaseDocument = async (document: IRetainedDocument, claimId?: string) => {
        if (claimId !== undefined) {
            for (const [key, claims] of rasterClaims) {
                claims.delete(claimId);
                if (claims.size === 0) {
                    rasterClaims.delete(key);
                }
            }
            const claimed = document.claims.get(claimId) ?? 0;
            if (claimed === 0) {
                const key = claimFenceKey(document, claimId);
                if (!activeClaimOperations.has(key)) {
                    canceledClaims.delete(key);
                }
                return;
            }
            if (claimed === 1) {
                document.claims.delete(claimId);
            } else {
                document.claims.set(claimId, claimed - 1);
            }
            const key = claimFenceKey(document, claimId);
            if (!activeClaimOperations.has(key)) {
                canceledClaims.delete(key);
            }
        }
        document.pinned = Math.max(0, document.pinned - 1);
        if (document.pinned > 0) {
            return;
        }
        if (document.removeWhenIdle || document.retireWhenIdle) {
            removeDocumentWhenIdle(document);
            return;
        }
        await prune();
        pruneIdleDocuments();
    };
    const claimRetainedAnalysisRaster = async (
        input: IScanCleanupClaimRetainedAnalysisRasterInput,
        options?: IClaimRetainedAnalysisRasterOptions,
    ): Promise<IScanCleanupClaimedRetainedAnalysisRaster | null> => {
        input.signal.throwIfAborted();
        if (
            disposed ||
            !isNonEmptyString(input.sourcePdfPath) ||
            !isNonEmptyString(input.sourceRevision) ||
            !isValidSourceWitness(input.sourceWitness) ||
            !isNonEmptyString(input.rasterRecipeDigest) ||
            !Number.isSafeInteger(input.pageNumber) ||
            input.pageNumber < 1 ||
            !Number.isFinite(input.physicalDpi) ||
            input.physicalDpi <= 0 ||
            input.pageGeometry === undefined ||
            input.limits.scaleToFitPx !== undefined ||
            !Number.isFinite(input.limits.maxPixels) ||
            input.limits.maxPixels <= 0 ||
            !Number.isFinite(input.limits.maxDimensionPx) ||
            input.limits.maxDimensionPx <= 0 ||
            (input.format !== 'ppm' && input.format !== 'png') ||
            !isNonEmptyString(input.targetPath) ||
            input.resolveExpectedBackend === undefined
        ) {
            return null;
        }
        const renderBox = input.pageGeometry.renderBox === 'mediabox' ? ('mediabox' as const) : ('cropbox' as const);
        let expectedPlan: ReturnType<typeof resolveScanCleanupHostPageGeometry>;
        let composed: ReturnType<typeof composeScanCleanupHostRasterRoi>;
        try {
            expectedPlan = resolveScanCleanupHostPageGeometry(input.pageGeometry, input.physicalDpi, renderBox);
            composed = composeScanCleanupHostRasterRoi(expectedPlan, undefined);
        } catch {
            return null;
        }
        if (
            composed.expectedWidthPx > input.limits.maxDimensionPx ||
            composed.expectedHeightPx > input.limits.maxDimensionPx ||
            composed.expectedWidthPx * composed.expectedHeightPx > input.limits.maxPixels
        ) {
            return null;
        }
        const expectedAnnotations = input.annotations ?? 'exclude';
        const candidateViews: ReadonlyArray<'mediabox' | undefined> = renderBox === 'mediabox' ? [undefined, 'mediabox'] : [undefined];
        let matched:
            | {
                  document: IRetainedDocument;
                  generation: number;
                  key: string;
                  raster: IRetainedRawRaster;
                  receipt: IRetainedRasterProducerReceipt;
              }
            | undefined;
        for (const document of documents.values()) {
            if (
                document.removeWhenIdle ||
                document.sourcePdfPath !== input.sourcePdfPath ||
                document.documentRevision !== input.sourceRevision ||
                document.rasterRecipeDigest !== input.rasterRecipeDigest
            ) {
                continue;
            }
            const generation = documentGenerations.get(document) ?? 0;
            for (const view of candidateViews) {
                const key = createScanCleanupRasterKey(document, input.pageNumber, input.physicalDpi, view);
                const raster = rasters.get(key);
                const receipt = rasterReceipts.get(key);
                if (raster === undefined || receipt === undefined || !isValidReceiptForRaster(receipt, raster)) {
                    continue;
                }
                if (
                    !isSameFileIdentity(receipt.sourceWitness, input.sourceWitness) ||
                    receipt.format !== input.format ||
                    receipt.annotations !== expectedAnnotations ||
                    receipt.grid !== expectedPlan.grid ||
                    !boxesEqual(receipt.box, expectedPlan.box) ||
                    !roisEqual(receipt.roi, composed.region) ||
                    receipt.rotation !== expectedPlan.rotation ||
                    Math.abs(receipt.userUnit - expectedPlan.userUnit) > RECEIPT_SCALAR_EPSILON ||
                    Math.abs(receipt.physicalDpi - expectedPlan.physicalDpi) > RECEIPT_SCALAR_EPSILON ||
                    receipt.width !== composed.expectedWidthPx ||
                    receipt.height !== composed.expectedHeightPx ||
                    receipt.width > input.limits.maxDimensionPx ||
                    receipt.height > input.limits.maxDimensionPx ||
                    receipt.width * receipt.height > input.limits.maxPixels
                ) {
                    continue;
                }
                matched = { document, generation, key, raster, receipt };
                break;
            }
            if (matched !== undefined) {
                break;
            }
        }
        if (matched === undefined) {
            return null;
        }
        const readWitness = options?.readSourceWitness ?? readFileIdentity;
        const liveWitness = await readWitness(input.sourcePdfPath).catch(() => null);
        input.signal.throwIfAborted();
        if (liveWitness === null || !isSameFileIdentity(liveWitness, input.sourceWitness)) {
            return null;
        }
        let expectedBackend: TScanCleanupRasterBackend | null;
        try {
            expectedBackend = await input.resolveExpectedBackend();
        } catch (error) {
            if (input.signal.aborted || getUnprovenNativeTerminationDetail(error) !== undefined) {
                throw error;
            }
            return null;
        }
        input.signal.throwIfAborted();
        if (expectedBackend === null || expectedBackend !== matched.receipt.backend) {
            return null;
        }
        const linkFile = options?.link ?? link;
        const { document, generation, key, raster, receipt } = matched;
        const isEntryCurrent = () =>
            !disposed &&
            !document.removeWhenIdle &&
            (documentGenerations.get(document) ?? 0) === generation &&
            rasters.get(key) === raster &&
            rasterReceipts.get(key) === receipt;
        const expectedSourceWitness = input.sourceWitness;
        return enqueuePathOperation(raster.path, async () => {
            if (!isEntryCurrent() || input.signal.aborted) {
                if (input.signal.aborted) {
                    input.signal.throwIfAborted();
                }
                return null;
            }
            try {
                await linkFile(raster.path, input.targetPath);
            } catch (error) {
                if (isErrnoException(error) && error.code === 'ENOENT' && rasters.get(key) === raster) {
                    forget(key, raster);
                    rasterClaims.delete(key);
                }
                return null;
            }
            const recheckedWitness = await readWitness(input.sourcePdfPath).catch(() => null);
            const witnessStillCurrent = recheckedWitness !== null && isSameFileIdentity(recheckedWitness, expectedSourceWitness);
            if (!witnessStillCurrent || !isEntryCurrent() || input.signal.aborted) {
                await fileSystem.rm(input.targetPath, { force: true }).catch(() => undefined);
                if (input.signal.aborted) {
                    input.signal.throwIfAborted();
                }
                return null;
            }
            const claimId = `scan-cleanup-conversion-analysis:${randomUUID()}`;
            document.pinned += 1;
            document.claims.set(claimId, (document.claims.get(claimId) ?? 0) + 1);
            const claims = rasterClaims.get(key) ?? new Set<string>();
            claims.add(claimId);
            rasterClaims.set(key, claims);
            rasters.delete(key);
            rasters.set(key, raster);
            let released = false;
            return {
                result: {
                    width: receipt.width,
                    height: receipt.height,
                    backend: receipt.backend,
                    grid: receipt.grid,
                    box: receipt.box,
                    rotation: receipt.rotation,
                    userUnit: receipt.userUnit,
                    physicalDpi: receipt.physicalDpi,
                    ...(receipt.roi === undefined ? {} : { roi: receipt.roi }),
                },
                release: async () => {
                    if (released) {
                        return;
                    }
                    released = true;
                    await releaseDocument(document, claimId);
                },
            };
        });
    };
    const api: IScanCleanupRasterRetention = {
        openDocument(request: Pick<IScanCleanupPreviewRequest, 'sourcePdfPath' | 'documentRevision'>, claimId?: string) {
            if (disposed) {
                return Promise.reject(new DOMException('Scan cleanup raster retention is disposed', 'AbortError'));
            }
            const pending = (opening.get(request.sourcePdfPath) ?? Promise.resolve()).then(
                () => resolveDocument(request, claimId),
                () => resolveDocument(request, claimId),
            );
            opening.set(request.sourcePdfPath, pending);
            void pending
                .finally(() => {
                    if (opening.get(request.sourcePdfPath) === pending) {
                        opening.delete(request.sourcePdfPath);
                    }
                })
                .catch(() => undefined);
            return pending;
        },
        pageCount: resolvePageCount,
        pageSizeStore: resolvePageSizeStore,
        sourceDpi: resolveSourceDpi,
        rasterPageSource: resolveRasterPageSource,
        async rasterScratchPath(document: IRetainedDocument, pageNumber: number, dpi: number, format: 'png' | 'ppm' = 'png') {
            return join(await document.dir, `page-${pageNumber}-${dpi}.${randomUUID()}.part.${format}`);
        },
        async stagedRasterPath(document: IRetainedDocument, pageNumber: number, dpi: number) {
            return stableScanCleanupRasterPath(await document.dir, pageNumber, dpi);
        },
        releaseRaster(document: IRetainedDocument, pageNumber: number, dpi: number, claimId?: string, view?: 'mediabox') {
            return releasePageLease(document, pageNumber, dpi, claimId, false, view);
        },
        evictRaster(document: IRetainedDocument, pageNumber: number, dpi: number, claimId?: string) {
            return releasePageLease(document, pageNumber, dpi, claimId, true);
        },
        claimRaster(document, pageNumber, dpi, claimId, view) {
            if (
                (document.claims.get(claimId) ?? 0) === 0 ||
                document.removeWhenIdle ||
                canceledClaims.has(claimFenceKey(document, claimId))
            ) {
                return false;
            }
            const key = createScanCleanupRasterKey(document, pageNumber, dpi, view);
            if (!rasters.has(key)) {
                return false;
            }
            const claims = rasterClaims.get(key) ?? new Set<string>();
            claims.add(claimId);
            rasterClaims.set(key, claims);
            return true;
        },
        async retainedPaths(document: IRetainedDocument, pageNumbers: readonly number[], dpi: number) {
            const retained = new Map<number, IRetainedRawRaster>();
            if (document.removeWhenIdle) {
                return retained;
            }
            const generation = documentGenerations.get(document) ?? 0;
            for (const pageNumber of pageNumbers) {
                const key = createScanCleanupRasterKey(document, pageNumber, dpi);
                const raster = rasters.get(key);
                if (!raster) {
                    continue;
                }
                try {
                    if (!dependencies.stat) {
                        throw new Error('Scan cleanup retained path checks require injected stat');
                    }
                    await dependencies.stat(raster.path);
                } catch {
                    if (rasters.get(key) === raster) {
                        forget(key, raster);
                        rasterClaims.delete(key);
                    }
                    continue;
                }
                if (document.removeWhenIdle || (documentGenerations.get(document) ?? 0) !== generation || rasters.get(key) !== raster) {
                    continue;
                }
                rasters.delete(key);
                rasters.set(key, raster);
                retained.set(pageNumber, raster);
            }
            return retained;
        },
        retain(rendered: Omit<IRetainedRawRaster, 'path'> & { scratchPath: string }, claimId?: string) {
            return retainInternal(rendered, claimId);
        },
        remove,
        release: releaseDocument,
        invalidate(sourcePdfPath: string, documentRevision: string, claimId?: string) {
            const matchingDocuments = documentsFor(sourcePdfPath, documentRevision);
            const documentsToDiscard: IRetainedDocument[] = [];
            if (claimId !== undefined) {
                const matchingDocument = matchingDocuments.find((document) => {
                    const fenceKey = claimFenceKey(document, claimId);
                    return document.claims.has(claimId) || activeClaimOperations.has(fenceKey);
                });
                if (matchingDocument) {
                    invalidateDocumentClaim(matchingDocument, claimId);
                    if (matchingDocument.pinned > 0) {
                        return;
                    }
                    matchingDocument.removeWhenIdle = true;
                    documentGenerations.set(matchingDocument, (documentGenerations.get(matchingDocument) ?? 0) + 1);
                    documentsToDiscard.push(matchingDocument);
                }
            } else {
                for (const document of matchingDocuments) {
                    // Another owner's claim keeps the document readable; the
                    // close is recorded so its last release removes it.
                    if (document.claims.size > 0) {
                        document.retireWhenIdle = true;
                        continue;
                    }
                    document.removeWhenIdle = true;
                    documentGenerations.set(document, (documentGenerations.get(document) ?? 0) + 1);
                    if (document.pinned === 0) {
                        documentsToDiscard.push(document);
                    }
                }
            }
            for (const [key, raster] of rasters) {
                if (raster.document.sourcePdfPath === sourcePdfPath && raster.document.documentRevision === documentRevision) {
                    if (raster.document.pinned === 0) {
                        forget(key, raster);
                        rasterClaims.delete(key);
                        removeRaster(raster);
                    }
                }
            }
            documentsToDiscard.forEach((document) => discard(document));
        },
        invalidateSender(senderId: number) {
            for (const document of [...documents.values()]) {
                if (!document.rendererOwners.delete(senderId)) {
                    continue;
                }
                // Native leases outlive their renderer until the job settles.
                if (document.rendererOwners.size === 0) {
                    document.retireWhenIdle = true;
                    if (document.pinned === 0) {
                        discard(document);
                    }
                }
            }
        },
        async dispose() {
            disposed = true;
            const hasNativeReaders = [...documents.values()].some((document) => document.pinned > 0);
            for (const document of [...documents.values()]) {
                discard(document);
            }
            documents.clear();
            const pendingOpenings = [...opening.values()];
            opening.clear();
            await Promise.all(pendingOpenings).catch(() => undefined);
            await enqueuePathOperation.drain();
            await Promise.all([...pendingPathCleanups]);
            await enqueuePathOperation.drain();
            rasterClaims.clear();
            activeClaimOperations.clear();
            canceledClaims.clear();
            await Promise.all([...pendingStoreClosures]);
            rasters.clear();
            rasterReceipts.clear();
            adoptedRasters.clear();
            retainedBytes = 0;
            const rootPath = await root?.catch(() => null);
            if (!hasNativeReaders && rootPath !== null && rootPath !== undefined) {
                await fileSystem.rm(rootPath, {
                    recursive: true,
                    force: true,
                });
            }
            root = null;
            budget = null;
        },
    };
    retentionReceiptControllers.set(api, {
        retainWithReceipt: (rendered, receipt, claimId) => retainInternal(rendered, claimId, receipt),
        claimRetainedAnalysisRaster,
        getReceipt: (document, pageNumber, dpi, view) => rasterReceipts.get(createScanCleanupRasterKey(document, pageNumber, dpi, view)),
    });
    return api;
}
