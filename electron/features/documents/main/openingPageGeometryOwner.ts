import type { BigIntStats } from 'node:fs';
import { stat } from 'node:fs/promises';
import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { requireDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IPdfNativePageGeometry } from '@contracts/electronApiDocuments';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { hasNativeErrorCode, NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import { encodeSerializableErrorEnvelope, findSerializableErrorEnvelope } from '@contracts/serializableError';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';
import { resolveDocumentReadTransport, withContentReadLease } from '@electron/features/documents/main/documentFileReadHandlers';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import {
    assertWorkingCopyRevisionCurrent,
    documentRevisionToken,
    getWorkingCopyBackingEntry,
    runWithWorkingCopyReadBacking,
    WorkingCopyMaterializationError,
    type IOpenDocument,
} from '@electron/file-access/documentStore';
import * as documentStoreLifecycle from '@electron/file-access/documentStore';
import { sampleFilePath } from '@electron/file-access/originalPathSnapshot';
import { normalizePathForLookup } from '@electron/file-access/normalizePathForLookup';
import { openCommandCancellationScope } from '@electron/native-tools/commandCancellationScope';
import { NativeToolBuildMismatchError } from '@electron/native-tools/runNativeToolCommand';
import { registerMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import { readPdfNativePageGeometry } from '@electron/pdf/pdfPageSizes';
import {
    mainJobBroker,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { onSenderLifetimeEnd } from '@electron/utils/onSenderLifetimeEnd';

const logger = createLogger('opening-page-geometry');

export const OPENING_GEOMETRY_BROKER_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: 256 * 1024 * 1024,
    nativeProcesses: 1,
    ioWeight: 2,
};

const PREFLIGHT_GEOMETRY_TTL_MS = 30_000;
const PREFLIGHT_GEOMETRY_MAX_PER_SENDER = 8;
const OPENING_GEOMETRY_ADMISSION_TIMEOUT_MS = 15_000;

export type TExactOpeningPage = IPdfNativePageGeometry['pages'][number];

export interface IReadExactPageGeometryOptions {
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
}

export interface IExactFileIdentity {
    readonly dev: bigint;
    readonly ino: bigint;
    readonly size: bigint;
    readonly mtimeNs: bigint;
    readonly ctimeNs: bigint;
    readonly sampleSha256: string;
}

interface IManagedOpeningGeometryJob {
    readonly entry: IOpenDocument;
    readonly resolvedPath: string;
    readonly preflightSample?: string;
    readonly revisionToken: TDocumentRevisionToken;
    state: 'running' | 'resolved' | 'failed';
    invalidated: boolean;
    consumed: boolean;
    settledGeometry: IPdfNativePageGeometry | null;
    readonly promise: Promise<IPdfNativePageGeometry>;
    readonly settled: Promise<void>;
    readonly cancel: (reason: string) => void;
    readonly attachSender: (sender: Electron.WebContents | undefined) => void;
}

interface IPreflightGeometryRecord {
    readonly identity: IExactFileIdentity;
    readonly pages: TExactOpeningPage[];
    readonly recordedAt: number;
}

interface IInFlightPreflightGeometry {
    readonly identity: IExactFileIdentity;
    readonly promise: Promise<TExactOpeningPage[]>;
}

const activeJobsByEntry = new Map<IOpenDocument, IManagedOpeningGeometryJob>();
const preflightBySender = new Map<string, Map<string, IPreflightGeometryRecord>>();
const preflightCleanupBySender = new Map<string, () => void>();
const inFlightPreflightByKey = new Map<string, IInFlightPreflightGeometry>();
let documentLifecycleSubscribed = false;

function ensureDocumentLifecycleListeners() {
    if (documentLifecycleSubscribed) {
        return;
    }
    documentLifecycleSubscribed = true;
    try {
        if (typeof documentStoreLifecycle.onDocumentRevisionChanged === 'function') {
            documentStoreLifecycle.onDocumentRevisionChanged((event) => {
                const normalizedRef = normalizePathForLookup(event.documentRef);
                for (const [entry, job] of [...activeJobsByEntry]) {
                    if (normalizePathForLookup(entry.ref) === normalizedRef && job.revisionToken !== event.token) {
                        invalidateOpeningPageGeometry(entry, `Document revision changed (${event.reason})`);
                    }
                }
            });
        }
    } catch {
        // Partial test mocks of documentStore may omit lifecycle subscription exports.
    }
    try {
        if (typeof documentStoreLifecycle.onOpenDocumentClosed === 'function') {
            documentStoreLifecycle.onOpenDocumentClosed((entry) => {
                invalidateOpeningPageGeometry(entry, 'Working copy closed');
            });
        }
    } catch {
        // Partial test mocks of documentStore may omit lifecycle subscription exports.
    }
}

function senderBucketKey(senderId: number | undefined): string {
    return senderId === undefined ? 'main' : String(senderId);
}

function sameExactFileIdentity(
    left: Pick<BigIntStats, 'dev' | 'ino' | 'size' | 'mtimeNs' | 'ctimeNs'>,
    right: Pick<BigIntStats, 'dev' | 'ino' | 'size' | 'mtimeNs' | 'ctimeNs'>,
): boolean {
    return (
        left.dev === right.dev &&
        left.ino === right.ino &&
        left.size === right.size &&
        left.mtimeNs === right.mtimeNs &&
        left.ctimeNs === right.ctimeNs
    );
}

export function samePreflightIdentity(left: IExactFileIdentity, right: IExactFileIdentity) {
    return sameExactFileIdentity(left, right) && left.sampleSha256 === right.sampleSha256;
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

export function registerNativePdfSenderCleanup(
    sender: Electron.WebContents | undefined,
    abort: (reason: string) => void,
    navigationReason = 'Renderer navigation canceled native PDF metadata read',
) {
    if (!sender) {
        return () => undefined;
    }
    if (sender.isDestroyed()) {
        abort('Renderer lifecycle ended');
        return () => undefined;
    }

    return onSenderLifetimeEnd(
        sender,
        (end) => {
            abort(end === 'main-frame-navigation' ? navigationReason : 'Renderer lifecycle ended');
        },
        { navigation: true },
    );
}

/** Every page's box, page rotation and UserUnit, from the same native reader. */
export async function readExactPageGeometry(
    physicalPath: string,
    signal: AbortSignal,
    cancelGroup: string,
    options: IReadExactPageGeometryOptions = {},
): Promise<TExactOpeningPage[]> {
    const binaryPath = resolveNativePageOpsPath();
    if (!binaryPath) {
        throw new Error('Native page operations are required for exact PDF geometry');
    }
    const pages = await readPdfNativePageGeometry(physicalPath, {
        pdfPageOpsBinary: binaryPath,
        tempDir: getAppTempDir(),
        signal,
        cancelGroup,
        ...(options.brokerRun === undefined ? {} : { brokerRun: options.brokerRun }),
        ...(options.onTerminationProof === undefined ? {} : { onTerminationProof: options.onTerminationProof }),
        log: (level, message) => {
            if (level === 'debug') {
                logger.debug(message);
            } else {
                logger.warn(message);
            }
        },
    });
    throwIfAborted(signal);
    if (pages.length < 1) {
        throw new Error('Native exact geometry returned no pages');
    }
    return pages.map((page) => {
        if (![0, 90, 180, 270].includes(page.rotation) || page.userUnit === undefined) {
            throw new Error(`Native exact geometry returned invalid page ${String(page.pageNumber)}`);
        }
        return {
            pageNumber: requirePageNumber(page.pageNumber, pages.length),
            xPoints: page.xPoints,
            yPoints: page.yPoints,
            widthPoints: page.widthPoints,
            heightPoints: page.heightPoints,
            rotation: page.rotation as 0 | 90 | 180 | 270,
            userUnit: page.userUnit,
        };
    });
}

/** Runs one native exact-geometry read under a single covering JobBroker lease with a bounded admission deadline. */
export async function runOpeningGeometryUnderBroker(
    ownerWebContentsId: number | undefined,
    signal: AbortSignal,
    work: (brokerRun: IJobBrokerRunContext) => Promise<TExactOpeningPage[]>,
    admissionTimeoutMs = OPENING_GEOMETRY_ADMISSION_TIMEOUT_MS,
): Promise<TExactOpeningPage[]> {
    const admissionController = new AbortController();
    let timer: ReturnType<typeof setTimeout> | null = setTimeout(() => {
        admissionController.abort(new Error(`PDF opening geometry admission timed out after ${admissionTimeoutMs}ms`));
    }, admissionTimeoutMs);
    timer.unref?.();
    const clearAdmissionTimer = () => {
        if (timer !== null) {
            clearTimeout(timer);
            timer = null;
        }
    };
    try {
        return await mainJobBroker.run(
            {
                ownerId: `pdf-opening-geometry:${ownerWebContentsId ?? 'main'}`,
                kind: 'pdf-opening-geometry',
                priority: 'foreground',
                perOwnerLimit: 1,
                memoryAdmissionTimeoutMs: null,
                signal: AbortSignal.any([signal, admissionController.signal]),
                resources: OPENING_GEOMETRY_BROKER_RESOURCES,
            },
            (brokerRun) => {
                clearAdmissionTimer();
                return work(brokerRun);
            },
        );
    } finally {
        clearAdmissionTimer();
    }
}

function clearPreflightForSender(senderKey: string) {
    preflightBySender.delete(senderKey);
    const cleanup = preflightCleanupBySender.get(senderKey);
    if (cleanup) {
        preflightCleanupBySender.delete(senderKey);
        cleanup();
    }
}

function attachPreflightSenderCleanup(senderKey: string, sender: Electron.WebContents | undefined) {
    if (!sender || preflightCleanupBySender.has(senderKey)) {
        return;
    }
    const unregister = registerNativePdfSenderCleanup(
        sender,
        () => clearPreflightForSender(senderKey),
        'Renderer navigation cleared prefetched PDF opening geometry',
    );
    if (preflightBySender.has(senderKey)) {
        preflightCleanupBySender.set(senderKey, unregister);
    } else {
        unregister();
    }
}

export function recordPreflightOpeningGeometry(
    context: IDocumentsSenderIdContext,
    resolvedPath: string,
    identity: IExactFileIdentity,
    pages: TExactOpeningPage[],
) {
    const senderKey = senderBucketKey(context.senderId);
    const pathKey = normalizePathForLookup(resolvedPath) || resolvedPath;
    let senderMap = preflightBySender.get(senderKey);
    if (!senderMap) {
        senderMap = new Map();
        preflightBySender.set(senderKey, senderMap);
    }
    senderMap.delete(pathKey);
    if (senderMap.size >= PREFLIGHT_GEOMETRY_MAX_PER_SENDER) {
        const oldest = senderMap.keys().next().value;
        if (oldest !== undefined) {
            senderMap.delete(oldest);
        }
    }
    senderMap.set(pathKey, {
        identity,
        pages,
        recordedAt: Date.now(),
    });
    attachPreflightSenderCleanup(senderKey, context.sender);
}

/**
 * Deduplicates concurrent preflight reads for the same `(sender, path, exact file identity)`
 * before a working copy exists (e.g., Recent reopen preflight).
 */
export function runSharedPreflightOpeningGeometry(
    context: IDocumentsSenderIdContext,
    resolvedPath: string,
    identity: IExactFileIdentity,
    read: () => Promise<TExactOpeningPage[]>,
): Promise<TExactOpeningPage[]> {
    const pathKey = normalizePathForLookup(resolvedPath) || resolvedPath;
    const key = `${senderBucketKey(context.senderId)}\0${pathKey}`;
    const existing = inFlightPreflightByKey.get(key);
    if (existing && samePreflightIdentity(existing.identity, identity)) {
        return existing.promise;
    }
    const promise = read();
    const record: IInFlightPreflightGeometry = { identity, promise };
    inFlightPreflightByKey.set(key, record);
    const cleanup = () => {
        if (inFlightPreflightByKey.get(key) === record) {
            inFlightPreflightByKey.delete(key);
        }
    };
    // Handle both fulfillment and rejection on the cleanup chain so a failed preflight
    // never emits an unhandled rejection from a discarded derived promise.
    void promise.then(cleanup, cleanup);
    return promise;
}

/**
 * Adopts verified pre-open Recent geometry onto `entry` when the opened working copy still
 * reads the exact unrewritten original bytes verified by `entry.admission`.
 */
export async function adoptPreflightOpeningGeometry(
    entry: IOpenDocument,
    originalPath: string,
    senderId: number | undefined,
): Promise<boolean> {
    const senderKey = senderBucketKey(senderId ?? entry.ownerWebContentsId);
    const senderMap = preflightBySender.get(senderKey);
    if (!senderMap) {
        return false;
    }
    const pathKey = normalizePathForLookup(originalPath) || originalPath;
    const record = senderMap.get(pathKey);
    if (!record) {
        return false;
    }
    senderMap.delete(pathKey);
    if (senderMap.size === 0) {
        clearPreflightForSender(senderKey);
    }
    if (Date.now() - record.recordedAt > PREFLIGHT_GEOMETRY_TTL_MS) {
        return false;
    }
    // Never adopt pre-open geometry after decryption or append-base repair created a new revision,
    // or when the filesystem lacks a reliable ctimeNs to detect in-place edits with restored mtime.
    if (
        entry.doc?.state().current !== null ||
        !entry.admission ||
        record.identity.ctimeNs === 0n ||
        !sameExactFileIdentity(record.identity, entry.admission)
    ) {
        return false;
    }
    const revisionToken = documentRevisionToken(entry);
    // A restored mtime and a shared ctime tick can hide an in-place rewrite.
    const sample = await sampleFilePath(originalPath, record.identity.size).catch(() => null);
    if (
        sample !== record.identity.sampleSha256 ||
        getWorkingCopyBackingEntry(entry.ref, senderId) !== entry ||
        documentRevisionToken(entry) !== revisionToken ||
        activeJobsByEntry.has(entry)
    ) {
        return false;
    }
    const geometry: IPdfNativePageGeometry = {
        kind: 'exact',
        documentRef: requireDocumentRef(entry.ref),
        documentRevisionToken: revisionToken,
        pageCount: record.pages.length,
        pages: record.pages,
    };
    const job: IManagedOpeningGeometryJob = {
        entry,
        resolvedPath: entry.ref,
        revisionToken,
        preflightSample: sample,
        state: 'resolved',
        invalidated: false,
        consumed: false,
        settledGeometry: geometry,
        promise: Promise.resolve(geometry),
        settled: Promise.resolve(),
        cancel: () => undefined,
        attachSender: () => undefined,
    };
    ensureDocumentLifecycleListeners();
    activeJobsByEntry.set(entry, job);
    entry.openingPageGeometry = geometry;
    return true;
}

function readExternalPreparedGeometry(
    entry: IOpenDocument,
    resolvedPath: string,
    expectedRevisionToken: TDocumentRevisionToken,
): IPdfNativePageGeometry | null {
    const geometry = entry.openingPageGeometry;
    if (!geometry) {
        return null;
    }
    if (
        normalizePathForLookup(geometry.documentRef) === normalizePathForLookup(resolvedPath) &&
        geometry.documentRevisionToken === expectedRevisionToken &&
        geometry.pageCount > 0 &&
        geometry.pages.length === geometry.pageCount
    ) {
        return geometry;
    }
    delete entry.openingPageGeometry;
    return null;
}

async function verifyOriginalBackingUnchanged(
    entry: IOpenDocument,
    senderId: number | undefined,
    originalBackedRead?: ReturnType<typeof resolveDocumentReadTransport> | null,
    preflightSample?: string,
) {
    if (entry.doc?.state().current !== null) {
        return;
    }
    if (originalBackedRead) {
        await originalBackedRead.read(() => Promise.resolve());
    } else {
        await runWithWorkingCopyReadBacking(
            entry.ref,
            () => Promise.resolve(),
            senderId === undefined ? {} : { ownerWebContentsId: senderId },
        );
    }
    if (entry.admission && entry.originalPath && typeof entry.admission.ctimeNs === 'bigint') {
        let currentStat: BigIntStats;
        let currentSample: string | undefined;
        try {
            if (preflightSample !== undefined) {
                currentSample = await sampleFilePath(entry.originalPath, entry.admission.size);
            }
            currentStat = await stat(entry.originalPath, { bigint: true });
        } catch (error) {
            throw new WorkingCopyMaterializationError('SOURCE_BACKING_UNAVAILABLE', 'The original document is no longer available', {
                cause: error,
            });
        }
        if (!sameExactFileIdentity(entry.admission, currentStat) || currentSample !== preflightSample) {
            throw new WorkingCopyMaterializationError('SOURCE_BACKING_CHANGED', 'The original document changed after it was opened');
        }
    }
}

function clearResolvedOpeningGeometry(entry: IOpenDocument, job: IManagedOpeningGeometryJob) {
    job.consumed = true;
    if (activeJobsByEntry.get(entry) === job) {
        activeJobsByEntry.delete(entry);
    }
    if (entry.openingPageGeometry?.documentRevisionToken === job.revisionToken) {
        delete entry.openingPageGeometry;
    }
}

function invalidateOpeningPageGeometryJob(entry: IOpenDocument, job: IManagedOpeningGeometryJob, reason: string) {
    if (entry.openingPageGeometry?.documentRevisionToken === job.revisionToken) {
        delete entry.openingPageGeometry;
    }
    if (activeJobsByEntry.get(entry) !== job) {
        return;
    }
    activeJobsByEntry.delete(entry);
    job.invalidated = true;
    job.cancel(reason);
}

export function invalidateOpeningPageGeometry(entry: IOpenDocument, reason: string) {
    const job = activeJobsByEntry.get(entry);
    delete entry.openingPageGeometry;
    if (!job) {
        return;
    }
    activeJobsByEntry.delete(entry);
    job.invalidated = true;
    job.cancel(reason);
}

export async function cancelOpeningPageGeometry(entry: IOpenDocument, reason: string) {
    const job = activeJobsByEntry.get(entry);
    invalidateOpeningPageGeometry(entry, reason);
    if (job) {
        await job.settled;
    }
}

export interface IOpeningPageGeometryRequest {
    resolvedPath: string;
    expectedRevisionToken: TDocumentRevisionToken;
    sender?: Electron.WebContents | undefined;
    senderId?: number | undefined;
    /** True when the final renderer geometry consumer (`handlePdfNativePageSizes`) claims and releases the cached table. */
    consume: boolean;
    originalBackedRead?: ReturnType<typeof resolveDocumentReadTransport> | null | undefined;
}

function createManagedOpeningGeometryJob(
    entry: IOpenDocument,
    options: Omit<IOpeningPageGeometryRequest, 'consume'>,
): IManagedOpeningGeometryJob {
    const ownerWebContentsId = options.senderId ?? entry.ownerWebContentsId;
    const cancellation = openCommandCancellationScope({ prefix: 'pdf-opening-geometry' });
    const mainOperation = registerMainOperation({
        kind: 'abortable-work',
        ownerWebContentsId,
        workingCopyPath: options.resolvedPath,
        cancel: () => {
            cancellation.cancel();
        },
    });
    const attachedSenders = new Set<Electron.WebContents>();
    const unregisterSenders: Array<() => void> = [];
    const cleanupSenders = () => {
        for (const unregister of unregisterSenders) {
            unregister();
        }
        unregisterSenders.length = 0;
        attachedSenders.clear();
    };
    const cancel = (reason: string) => {
        job.invalidated = true;
        if (activeJobsByEntry.get(entry) === job) {
            activeJobsByEntry.delete(entry);
        }
        if (entry.openingPageGeometry?.documentRevisionToken === options.expectedRevisionToken) {
            delete entry.openingPageGeometry;
        }
        mainOperation.abort(reason);
    };
    const attachSender = (sender: Electron.WebContents | undefined) => {
        if (!sender || attachedSenders.has(sender) || job.state !== 'running' || job.invalidated) {
            return;
        }
        attachedSenders.add(sender);
        unregisterSenders.push(
            registerNativePdfSenderCleanup(sender, (reason) => cancel(reason), 'Renderer navigation canceled PDF opening geometry read'),
        );
    };

    const run = async (): Promise<IPdfNativePageGeometry> => {
        try {
            throwIfAborted(mainOperation.signal);
            const pages = await runOpeningGeometryUnderBroker(ownerWebContentsId, mainOperation.signal, async (brokerRun) => {
                throwIfAborted(mainOperation.signal);
                const readFromPhysical = (physicalPath: string) =>
                    readExactPageGeometry(physicalPath, mainOperation.signal, cancellation.name, { brokerRun });
                if (options.originalBackedRead) {
                    return options.originalBackedRead.read(readFromPhysical);
                }
                return withContentReadLease(entry.ref, () =>
                    runWithWorkingCopyReadBacking(
                        entry.ref,
                        readFromPhysical,
                        ownerWebContentsId === undefined ? {} : { ownerWebContentsId },
                    ),
                );
            });
            throwIfAborted(mainOperation.signal);
            const currentEntry = getWorkingCopyBackingEntry(entry.ref, ownerWebContentsId);
            const currentToken = documentRevisionToken(entry);
            if (job.invalidated || currentEntry !== entry || currentToken !== options.expectedRevisionToken) {
                throw createStaleRevisionError({
                    documentRef: requireDocumentRef(entry.ref),
                    expectedRevision: options.expectedRevisionToken,
                    actualRevision: currentToken,
                });
            }
            const geometry: IPdfNativePageGeometry = {
                kind: 'exact',
                documentRef: requireDocumentRef(entry.ref),
                documentRevisionToken: options.expectedRevisionToken,
                pageCount: pages.length,
                pages,
            };
            job.state = 'resolved';
            job.settledGeometry = geometry;
            if (!job.consumed) {
                entry.openingPageGeometry = geometry;
            }
            return geometry;
        } catch (error) {
            job.state = 'failed';
            if (activeJobsByEntry.get(entry) === job) {
                activeJobsByEntry.delete(entry);
            }
            if (entry.openingPageGeometry?.documentRevisionToken === options.expectedRevisionToken) {
                delete entry.openingPageGeometry;
            }
            throw mainOperation.signal.aborted && getUnprovenNativeTerminationDetail(error) === undefined
                ? abortErrorFromSignal(mainOperation.signal)
                : error;
        } finally {
            cleanupSenders();
            cancellation.close();
            mainOperation.complete();
        }
    };

    const job: IManagedOpeningGeometryJob = {
        entry,
        resolvedPath: options.resolvedPath,
        revisionToken: options.expectedRevisionToken,
        state: 'running',
        invalidated: false,
        consumed: false,
        settledGeometry: null,
        promise: Promise.resolve() as unknown as Promise<IPdfNativePageGeometry>,
        settled: Promise.resolve(),
        cancel,
        attachSender,
    };
    ensureDocumentLifecycleListeners();
    activeJobsByEntry.set(entry, job);
    attachSender(options.sender);
    const promise = run();
    const settled = promise.then(
        () => undefined,
        () => undefined,
    );
    Object.assign(job, { promise, settled });
    return job;
}

/**
 * Starts (or reuses) the revision-bound opening geometry job owned by `entry` without
 * blocking the caller. Used by `openSinglePdfInputPath` for >512 MiB PDFs so the logical
 * document ref returns immediately while geometry runs concurrently under one broker lease.
 */
export function startOpeningPageGeometry(
    entry: IOpenDocument,
    options: {
        sender?: Electron.WebContents | undefined;
        senderId?: number | undefined;
    } = {},
): void {
    const expectedRevisionToken = documentRevisionToken(entry);
    const existing = activeJobsByEntry.get(entry);
    if (existing) {
        if (!existing.invalidated && existing.revisionToken === expectedRevisionToken && existing.state !== 'failed') {
            existing.attachSender(options.sender);
            return;
        }
        invalidateOpeningPageGeometryJob(entry, existing, 'Superseded opening geometry prefetch');
    }
    if (readExternalPreparedGeometry(entry, entry.ref, expectedRevisionToken) !== null) {
        return;
    }
    const job = createManagedOpeningGeometryJob(entry, {
        resolvedPath: entry.ref,
        expectedRevisionToken,
        sender: options.sender,
        senderId: options.senderId,
    });
    // Background prefetch never causes unhandled rejections; active awaiters receive the exact outcome.
    void job.promise.catch((error: unknown) => {
        if (!job.invalidated && !isAbortError(error)) {
            logger.warn('Opening geometry unavailable', { error: getErrorMessage(error) });
        }
    });
}

/**
 * Returns or awaits the single revision-bound exact opening geometry for `entry`.
 * Concurrent callers share the exact same in-flight native read and single broker lease.
 */
export async function getOrStartOpeningPageGeometry(
    entry: IOpenDocument,
    options: IOpeningPageGeometryRequest,
): Promise<IPdfNativePageGeometry> {
    const existing = activeJobsByEntry.get(entry);
    if (existing) {
        if (existing.invalidated || existing.revisionToken !== options.expectedRevisionToken || existing.state === 'failed') {
            invalidateOpeningPageGeometryJob(entry, existing, 'Superseded opening geometry revision');
        } else if (existing.state === 'resolved' && existing.settledGeometry !== null) {
            try {
                await verifyOriginalBackingUnchanged(
                    entry,
                    options.senderId ?? entry.ownerWebContentsId,
                    options.originalBackedRead,
                    existing.preflightSample,
                );
            } catch (error) {
                invalidateOpeningPageGeometryJob(entry, existing, 'Original backing changed');
                throw error;
            }
            const currentToken = documentRevisionToken(entry);
            if (currentToken !== options.expectedRevisionToken) {
                invalidateOpeningPageGeometryJob(entry, existing, 'Document revision changed');
                throw createStaleRevisionError({
                    documentRef: requireDocumentRef(entry.ref),
                    expectedRevision: options.expectedRevisionToken,
                    actualRevision: currentToken,
                });
            }
            const geometry = existing.settledGeometry;
            if (options.consume) {
                clearResolvedOpeningGeometry(entry, existing);
            }
            return geometry;
        } else {
            existing.attachSender(options.sender);
            const geometry = await existing.promise;
            if (options.consume) {
                clearResolvedOpeningGeometry(entry, existing);
            }
            return geometry;
        }
    }

    const prepared = readExternalPreparedGeometry(entry, options.resolvedPath, options.expectedRevisionToken);
    if (prepared !== null) {
        try {
            await verifyOriginalBackingUnchanged(entry, options.senderId ?? entry.ownerWebContentsId, options.originalBackedRead);
        } catch (error) {
            delete entry.openingPageGeometry;
            throw error;
        }
        if (options.consume) {
            delete entry.openingPageGeometry;
        }
        return prepared;
    }

    const job = createManagedOpeningGeometryJob(entry, {
        resolvedPath: options.resolvedPath,
        expectedRevisionToken: options.expectedRevisionToken,
        sender: options.sender,
        senderId: options.senderId,
        originalBackedRead: options.originalBackedRead,
    });
    const geometry = await job.promise;
    if (options.consume) {
        clearResolvedOpeningGeometry(entry, job);
    }
    return geometry;
}

function isNoPagesError(error: unknown): boolean {
    return (
        (hasNativeErrorCode(error) && error.code === 'no-pages') ||
        findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA)?.code === 'no-pages'
    );
}

/**
 * Satisfies opening validation (`purpose: 'opening'`) from the single revision-bound
 * exact opening geometry owner instead of running a separate qpdf `page-count` walk.
 * Returns `null` when native geometry cannot judge the file so the caller falls back to qpdf.
 */
export async function validateOpeningPdfWithGeometry(
    context: IDocumentsSenderIdContext,
    entry: IOpenDocument,
    resolvedPath: string,
): Promise<IPdfValidationResult | null> {
    const expectedRevisionToken = documentRevisionToken(entry);
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    try {
        const geometry = await getOrStartOpeningPageGeometry(entry, {
            resolvedPath,
            expectedRevisionToken,
            sender: context.sender,
            senderId: context.senderId,
            consume: false,
            originalBackedRead,
        });
        await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken, context.senderId);
        if (geometry.pageCount < 1) {
            throw new DocumentOpenRefusalError(
                'no-pages',
                encodeSerializableErrorEnvelope({
                    code: 'no-pages',
                    message: 'This PDF has no pages',
                }),
            );
        }
        return {
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: [],
        };
    } catch (error) {
        if (isNoPagesError(error)) {
            throw new DocumentOpenRefusalError(
                'no-pages',
                encodeSerializableErrorEnvelope({
                    code: 'no-pages',
                    message: 'This PDF has no pages',
                }),
            );
        }
        if (
            isWasmIntegrityError(error) ||
            error instanceof NativeToolBuildMismatchError ||
            error instanceof DocumentOpenRefusalError ||
            error instanceof WorkingCopyMaterializationError ||
            getUnprovenNativeTerminationDetail(error) !== undefined ||
            isAbortError(error) ||
            (error instanceof Error && Reflect.get(error, 'code') === 'STALE_REVISION')
        ) {
            throw error;
        }
        logger.debug('Opening validation falling back to qpdf after native geometry error', {
            error: getErrorMessage(error),
        });
        return null;
    }
}

/** Waits for any in-flight opening geometry job on `entry` to settle (used by tests). */
export function waitForOpeningPageGeometrySettledForTests(entry: IOpenDocument): Promise<void> {
    return activeJobsByEntry.get(entry)?.settled ?? Promise.resolve();
}

/** Resets all in-memory opening geometry state (used by tests). */
export async function resetOpeningPageGeometryOwnerForTests(): Promise<void> {
    const pending: Promise<void>[] = [];
    for (const [entry, job] of [...activeJobsByEntry]) {
        invalidateOpeningPageGeometry(entry, 'Test reset');
        pending.push(job.settled);
    }
    for (const senderKey of [...preflightBySender.keys()]) {
        clearPreflightForSender(senderKey);
    }
    inFlightPreflightByKey.clear();
    await Promise.allSettled(pending);
}
