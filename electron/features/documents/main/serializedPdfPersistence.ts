import { createHash, type Hash } from 'node:crypto';
import { open, rm } from 'fs/promises';
import type { FileHandle } from 'fs/promises';
import { isDeepStrictEqual } from 'node:util';
import type { IpcMainEvent, MessagePortMain, WebContents } from 'electron';
import { createAbortError } from '@contracts/isAbortError';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import type { ITypedStagedArtifact } from '@contracts/stagedArtifacts';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { createSessionId, parseSessionId, type TSessionId } from '@contracts/shared';
import type { IPdfSerializedSaveOptions } from '@contracts/electronApiDocuments';
import { parseDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { createMissingRevisionError, getDocumentMutationErrorPayload, isStaleRevisionError } from '@contracts/documentMutationErrors';
import { getErrorMessage } from '@contracts/getErrorMessage';
import type {
    IBeginSerializedPdfPersistenceResult,
    IPdfPersistenceErrorFrame,
    ISerializedPdfPersistenceLimits,
    TPdfPersistenceErrorPhase,
} from '@contracts/documentPersistenceFrames';
import {
    PDF_PERSISTENCE_DEFAULT_ACK_TIMEOUT_MS,
    PDF_PERSISTENCE_DEFAULT_CHUNK_BYTES,
    PDF_PERSISTENCE_DEFAULT_MAX_IN_FLIGHT_CHUNKS,
    PDF_PERSISTENCE_DEFAULT_PROGRESS_TIMEOUT_MS,
    PDF_PERSISTENCE_DEFAULT_RESULT_TIMEOUT_MS,
    SERIALIZED_PDF_PERSISTENCE_PROTOCOL_VERSION,
    createPdfPersistenceAckFrame,
    createPdfPersistenceReadyFrame,
    createPdfPersistenceResultFrame,
    createPdfPersistenceStagedFrame,
    describePdfPersistenceMessage,
    getPdfPersistenceChunkBytes,
    isPdfPersistencePreloadToMainPayload,
    normalizePdfPersistencePreloadToMainPayload,
} from '@contracts/documentPersistenceFrames';
import { makeSiblingTempPath } from '@electron/utils/atomicReplace';
import { onSenderLifetimeEnd } from '@electron/utils/onSenderLifetimeEnd';
import { syncFileHandleForDurability } from '@electron/utils/syncFileHandleForDurability';
import { validatePdfFile } from '@electron/features/documents/main/pdfConformance';
import { allowOpenPath, removeAllowedOpenPath } from '@electron/file-access/openPathCapabilities';
import { enqueueWorkingCopyMutation } from '@electron/file-access/workingCopyMutationQueue';
import {
    assertQueuedWorkingCopyMutationPreconditions,
    commitDocumentMutation,
    requireOpenDocument,
} from '@electron/file-access/documentStore';
import { verifyPdfTempFile } from '@electron/features/documents/main/verifyPdfTempFile';
import type { IDocumentsSenderIdContext, IDocumentsWebContentsContext } from '@electron/features/documents/documentsContexts';
import { registerMainOperation, type IRegisteredMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import { createTypedStagedArtifact, releaseManagedTempFileHandle } from '@electron/features/documents/main/managedTempFileHandles';
import { writeFileHandleFully } from '@electron/file-access/writeFileHandleFully';

function createPdfPersistenceErrorFrame(
    error: unknown,
    options: {
        phase: TPdfPersistenceErrorPhase;
        expected?: boolean;
        seq?: number;
    },
): IPdfPersistenceErrorFrame {
    const message = getErrorMessage(error);
    const code =
        options.phase === 'cancel'
            ? 'CANCELED'
            : isStaleRevisionError(error)
              ? 'STALE_REVISION'
              : options.phase === 'commit' || options.phase === 'complete'
                ? 'COMMIT_FAILED'
                : 'PROTOCOL_ERROR';
    return {
        type: 'error',
        code,
        phase: options.phase,
        retryable: code === 'STALE_REVISION',
        expected: options.expected ?? code === 'STALE_REVISION',
        // Unwrapped in main so preload shows the frame text without a validator.
        error: getDocumentMutationErrorPayload(message)?.message ?? message,
        ...(options.seq === undefined ? {} : { seq: options.seq }),
    };
}

const SERIALIZED_PDF_MAX_CHUNK_BYTES = PDF_PERSISTENCE_DEFAULT_CHUNK_BYTES;
const SERIALIZED_PDF_MAX_IN_FLIGHT_CHUNKS = PDF_PERSISTENCE_DEFAULT_MAX_IN_FLIGHT_CHUNKS;
const SERIALIZED_PDF_ACK_TIMEOUT_MS = PDF_PERSISTENCE_DEFAULT_ACK_TIMEOUT_MS;
const SERIALIZED_PDF_PROGRESS_TIMEOUT_MS = PDF_PERSISTENCE_DEFAULT_PROGRESS_TIMEOUT_MS;
const SERIALIZED_PDF_RESULT_TIMEOUT_MS = PDF_PERSISTENCE_DEFAULT_RESULT_TIMEOUT_MS;
const MAX_SERIALIZED_PDF_SESSIONS_PER_SENDER = 4;
const PDF_EOF_TAIL_BYTES = 64 * 1024;

interface ISerializedPdfPersistenceSession {
    id: TSessionId;
    senderId: number;
    sender: WebContents;
    workingPath: string;
    targetPath: string;
    expectedDocumentRevisionToken: TDocumentRevisionToken;
    changedObjectRefs: string[];
    tempPath: string;
    totalBytes: number;
    receivedBytes: number;
    nextSeq: number;
    maxChunkBytes: number;
    portAttached: boolean;
    isCommitting: boolean;
    isStaged: boolean;
    pendingPortMessages: number;
    portQueueOverflowed: boolean;
    handle: FileHandle;
    hash: Hash;
    streamedTail: Buffer;
    stagedOutput: ITypedStagedArtifact | null;
    stagedValidation: IPdfValidationResult | null;
    progressTimeoutMs: number;
    resultTimeoutMs: number;
    timeoutPhase: 'progress' | 'result';
    timeout: NodeJS.Timeout | null;
    queue: Promise<void>;
    unregisterSenderCleanup: () => void;
    releaseSenderReservation: () => void;
    lifecycleOperation: IRegisteredMainOperation;
    cleanupPromise?: Promise<void>;
}

interface ISerializedPdfPersistenceCommitResult {
    validation: IPdfValidationResult;
    targetWriteCommitted: boolean;
}

interface ISerializedPdfPersistenceStageResult {
    validation: IPdfValidationResult;
    stagedOutput: ITypedStagedArtifact | null;
}

const sessions = new Map<TSessionId, ISerializedPdfPersistenceSession>();
const senderReservations = new Map<number, number>();
const pendingCleanupPromises = new Set<Promise<void>>();

function createEmptyPdfValidationResult(message: string): IPdfValidationResult {
    return {
        isValid: false,
        tool: 'qpdf',
        errors: [message],
        warnings: [],
    };
}

function requireDocumentRef(value: unknown): TDocumentRef {
    const documentRef = parseDocumentRef(value);
    if (documentRef === null) {
        throw new Error('Expected an absolute document ref');
    }
    return documentRef;
}

function normalizeExpectedDocumentRevisionToken(workingPath: string, options?: IPdfSerializedSaveOptions | null) {
    const token = options?.expectedDocumentRevisionToken;
    if (token === undefined) {
        throw createMissingRevisionError({ documentRef: requireDocumentRef(workingPath) });
    }
    const parsedToken = parseDocumentRevisionToken(token);
    if (parsedToken === null) {
        throw new TypeError('expectedDocumentRevisionToken must be a non-empty string');
    }
    return parsedToken;
}

function getSerializedPdfPersistenceLimits(): ISerializedPdfPersistenceLimits {
    return {
        protocolVersion: SERIALIZED_PDF_PERSISTENCE_PROTOCOL_VERSION,
        maxChunkBytes: SERIALIZED_PDF_MAX_CHUNK_BYTES,
        maxInFlightChunks: SERIALIZED_PDF_MAX_IN_FLIGHT_CHUNKS,
        // The stream stays bounded by maxChunkBytes and maxInFlightChunks.
        // This field describes the protocol's integer range, not a product cap.
        maxTotalBytes: Number.MAX_SAFE_INTEGER,
        ackTimeoutMs: SERIALIZED_PDF_ACK_TIMEOUT_MS,
        progressTimeoutMs: SERIALIZED_PDF_PROGRESS_TIMEOUT_MS,
        resultTimeoutMs: SERIALIZED_PDF_RESULT_TIMEOUT_MS,
    };
}

function normalizeWorkingPath(workingPath: unknown) {
    const normalizedWorkingPath = typeof workingPath === 'string' ? workingPath.trim() : '';
    if (!normalizedWorkingPath) {
        throw new Error('Invalid file path');
    }

    return normalizedWorkingPath;
}

function normalizeTotalBytes(totalBytes: unknown) {
    if (typeof totalBytes !== 'number' || !Number.isSafeInteger(totalBytes) || totalBytes <= 0) {
        throw new Error('Invalid total byte count');
    }

    return totalBytes;
}

function clearSessionTimeout(session: ISerializedPdfPersistenceSession) {
    if (session.timeout) {
        clearTimeout(session.timeout);
        session.timeout = null;
    }
}

function reserveSenderPersistenceCapacity(senderId: number) {
    const existingSessionCount = senderReservations.get(senderId) ?? 0;
    if (existingSessionCount >= MAX_SERIALIZED_PDF_SESSIONS_PER_SENDER) {
        throw new Error(`Too many active PDF persistence streams (${MAX_SERIALIZED_PDF_SESSIONS_PER_SENDER})`);
    }
    senderReservations.set(senderId, existingSessionCount + 1);

    let released = false;
    return () => {
        if (released) {
            return;
        }
        released = true;

        const currentReservation = senderReservations.get(senderId);
        if (!currentReservation) {
            return;
        }
        const sessionCount = Math.max(0, currentReservation - 1);
        if (sessionCount === 0) {
            senderReservations.delete(senderId);
            return;
        }
        senderReservations.set(senderId, sessionCount);
    };
}

function refreshSessionTimeout(
    session: ISerializedPdfPersistenceSession,
    phase: ISerializedPdfPersistenceSession['timeoutPhase'] = session.timeoutPhase,
) {
    clearSessionTimeout(session);
    session.timeoutPhase = phase;
    const timeoutMs = phase === 'progress' ? session.progressTimeoutMs : session.resultTimeoutMs;
    session.timeout = setTimeout(() => {
        if (sessions.get(session.id) === session) {
            void cleanupSession(session);
        }
    }, timeoutMs);
    session.timeout.unref();
}

function cleanupSession(session: ISerializedPdfPersistenceSession) {
    if (session.cleanupPromise) {
        return session.cleanupPromise;
    }

    const cleanupPromise = (async () => {
        // Stops staging validation before its file goes; a commit keeps its own protection.
        session.lifecycleOperation.abort('PDF persistence session ended before commit');
        clearSessionTimeout(session);
        session.unregisterSenderCleanup();
        session.releaseSenderReservation();
        sessions.delete(session.id);
        if (session.stagedOutput !== null) {
            releaseManagedTempFileHandle({ senderId: session.senderId }, session.stagedOutput.leaseId);
            session.stagedOutput = null;
        }
        removeAllowedOpenPath(session.tempPath);
        await session.handle.close().catch(() => undefined);
        await rm(session.tempPath, { force: true }).catch(() => undefined);
        session.lifecycleOperation.complete();
    })();
    session.cleanupPromise = cleanupPromise;
    pendingCleanupPromises.add(cleanupPromise);
    void cleanupPromise.then(
        () => pendingCleanupPromises.delete(cleanupPromise),
        () => pendingCleanupPromises.delete(cleanupPromise),
    );
    return cleanupPromise;
}

function finishSessionLifecycle(session: ISerializedPdfPersistenceSession) {
    clearSessionTimeout(session);
    session.unregisterSenderCleanup();
    session.releaseSenderReservation();
    sessions.delete(session.id);
    if (session.stagedOutput !== null) {
        releaseManagedTempFileHandle({ senderId: session.senderId }, session.stagedOutput.leaseId);
        session.stagedOutput = null;
    }
    removeAllowedOpenPath(session.tempPath);
    session.lifecycleOperation.complete();
}

function registerSessionSenderCleanup(sender: WebContents, getSession: () => ISerializedPdfPersistenceSession) {
    const cleanup = () => {
        const session = getSession();
        if (sessions.get(session.id) === session && !session.isCommitting) {
            void cleanupSession(session);
        }
    };
    return onSenderLifetimeEnd(sender, cleanup, { navigation: true });
}

async function createSession(options: {
    sender: WebContents;
    workingPath: string;
    targetPath: string;
    serializedSaveOptions?: IPdfSerializedSaveOptions | undefined;
    totalBytes: number;
}) {
    const expectedDocumentRevisionToken = normalizeExpectedDocumentRevisionToken(options.workingPath, options.serializedSaveOptions);
    const releaseSenderReservation = reserveSenderPersistenceCapacity(options.sender.id);
    const tempPath = `${makeSiblingTempPath(options.targetPath)}.pdf`;
    let handle: FileHandle;
    try {
        handle = await open(tempPath, 'wx');
    } catch (error) {
        releaseSenderReservation();
        throw error;
    }
    const id = createSessionId('serialized-pdf');
    const lifecycleOperation = registerMainOperation({
        kind: 'critical-write',
        ownerWebContentsId: options.sender.id,
        workingCopyPath: options.workingPath,
    });

    const session: ISerializedPdfPersistenceSession = {
        id,
        senderId: options.sender.id,
        sender: options.sender,
        workingPath: options.workingPath,
        targetPath: options.targetPath,
        changedObjectRefs: options.serializedSaveOptions?.changedObjectRefs ?? [],
        expectedDocumentRevisionToken,
        tempPath,
        totalBytes: options.totalBytes,
        receivedBytes: 0,
        nextSeq: 0,
        maxChunkBytes: SERIALIZED_PDF_MAX_CHUNK_BYTES,
        portAttached: false,
        isCommitting: false,
        isStaged: false,
        pendingPortMessages: 0,
        portQueueOverflowed: false,
        handle,
        hash: createHash('sha256'),
        streamedTail: Buffer.alloc(0),
        stagedOutput: null,
        stagedValidation: null,
        progressTimeoutMs: SERIALIZED_PDF_PROGRESS_TIMEOUT_MS,
        resultTimeoutMs: SERIALIZED_PDF_RESULT_TIMEOUT_MS,
        timeoutPhase: 'progress',
        timeout: null,
        queue: Promise.resolve(),
        unregisterSenderCleanup: () => undefined,
        releaseSenderReservation,
        lifecycleOperation,
    };
    session.unregisterSenderCleanup = registerSessionSenderCleanup(options.sender, () => session);
    refreshSessionTimeout(session);
    sessions.set(id, session);
    return session;
}

export async function beginSerializedPdfSaveToWorkingCopy(
    context: IDocumentsWebContentsContext,
    workingPath: unknown,
    totalBytes: unknown,
    serializedSaveOptions?: IPdfSerializedSaveOptions,
): Promise<IBeginSerializedPdfPersistenceResult> {
    const normalizedWorkingPath = normalizeWorkingPath(workingPath);
    const normalizedTotalBytes = normalizeTotalBytes(totalBytes);
    if (serializedSaveOptions?.workingCopyOnly !== true) {
        throw new Error('Serialized PDF persistence only stages managed working copies');
    }

    requireOpenDocument(normalizedWorkingPath, context.senderId);
    const session = await createSession({
        sender: context.sender,
        workingPath: normalizedWorkingPath,
        targetPath: normalizedWorkingPath,
        serializedSaveOptions,
        totalBytes: normalizedTotalBytes,
    });

    return {
        sessionId: session.id,
        ...getSerializedPdfPersistenceLimits(),
    };
}

function updateStreamedTail(currentTail: Buffer, bytes: Uint8Array) {
    if (bytes.byteLength >= PDF_EOF_TAIL_BYTES) {
        return Buffer.from(bytes.subarray(bytes.byteLength - PDF_EOF_TAIL_BYTES));
    }
    const combined = Buffer.concat([currentTail, Buffer.from(bytes)]);
    return combined.byteLength <= PDF_EOF_TAIL_BYTES ? combined : combined.subarray(combined.byteLength - PDF_EOF_TAIL_BYTES);
}

function containsPdfEofMarker(bytes: Uint8Array) {
    return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).includes(Buffer.from('%%EOF'));
}

async function stageSession(session: ISerializedPdfPersistenceSession): Promise<ISerializedPdfPersistenceStageResult> {
    if (session.receivedBytes !== session.totalBytes) {
        return {
            validation: createEmptyPdfValidationResult(
                `PDF persistence stream ended after ${session.receivedBytes} of ${session.totalBytes} bytes`,
            ),
            stagedOutput: null,
        };
    }

    await syncFileHandleForDurability(session.handle);
    // The file this session wrote, as it is now: the receipt below must name this file object unchanged.
    const writtenFile = await session.handle.stat({ bigint: true });
    await session.handle.close();
    const validation = await validatePdfFile(session.tempPath, { signal: session.lifecycleOperation.signal });
    if (!validation.isValid) {
        return {
            validation,
            stagedOutput: null,
        };
    }
    const stagedValidation = validation;
    if (stagedValidation.tool !== 'qpdf') {
        throw new Error('Serialized PDF staging requires qpdf validation');
    }
    if (allowOpenPath(session.tempPath, session.sender) === null) {
        throw new Error('Serialized PDF staging path could not be granted for verification');
    }
    const tailCheck = containsPdfEofMarker(session.streamedTail);
    const artifactOptions = {
        cleanupOnRelease: true,
        trustedFingerprint: {
            bytes: session.totalBytes,
            sha256: session.hash.digest('hex'),
            writtenFile,
        },
    };
    const stagedOutput = await createTypedStagedArtifact(
        { senderId: session.senderId },
        session.tempPath,
        {
            qpdfCheck: true,
            qpdfResult: stagedValidation,
            tailCheck,
            semanticCheck: false,
            fsynced: true,
        },
        artifactOptions,
    );
    session.isStaged = true;
    session.stagedOutput = stagedOutput;
    session.stagedValidation = stagedValidation;
    refreshSessionTimeout(session);
    return {
        validation: stagedValidation,
        stagedOutput,
    };
}

async function commitSession(
    session: ISerializedPdfPersistenceSession,
    stagedOutput: ITypedStagedArtifact,
): Promise<ISerializedPdfPersistenceCommitResult> {
    if (
        !session.isStaged ||
        session.stagedOutput === null ||
        session.stagedValidation === null ||
        !isDeepStrictEqual(stagedOutput, session.stagedOutput)
    ) {
        throw new Error('Serialized PDF persistence session does not match the staged artifact');
    }
    const committedValidation = session.stagedValidation;
    await enqueueWorkingCopyMutation(
        session.workingPath,
        async () => {
            await assertQueuedWorkingCopyMutationPreconditions(session.workingPath, session.expectedDocumentRevisionToken);
            await verifyPdfTempFile(session.tempPath, {
                signal: session.lifecycleOperation.signal,
                ownerId: `serialized-pdf:${session.id}`,
                receipt: {
                    artifact: stagedOutput,
                    context: { senderId: session.senderId },
                },
                ...(session.changedObjectRefs.length ? { changedObjectRefs: session.changedObjectRefs } : {}),
            });
            await commitDocumentMutation(
                requireOpenDocument(session.workingPath, session.senderId),
                session.expectedDocumentRevisionToken,
                { kind: 'move', file: session.tempPath },
                'replace-working-copy',
            );
        },
        { ownerWebContentsId: session.senderId },
    );

    return {
        validation: committedValidation,
        targetWriteCommitted: true,
    };
}

function getSessionForPortEvent(event: IpcMainEvent, rawSessionId: unknown) {
    const sessionId = parseSessionId(rawSessionId);
    const session = sessionId === null ? undefined : sessions.get(sessionId);
    if (!session) {
        throw new Error('PDF persistence session was not found');
    }
    if (session.senderId !== event.sender.id) {
        throw new Error('PDF persistence session belongs to a different sender');
    }

    return session;
}

function getOwnedStagedSession(context: IDocumentsSenderIdContext, rawSessionId: unknown) {
    const sessionId = parseSessionId(rawSessionId);
    const session = sessionId === null ? undefined : sessions.get(sessionId);
    if (!session) {
        throw new Error('PDF persistence session was not found');
    }
    if (session.senderId !== context.senderId) {
        throw new Error('PDF persistence session belongs to a different sender');
    }
    if (!session.isStaged || session.stagedOutput === null) {
        throw new Error('PDF persistence session has no staged artifact');
    }
    return session;
}

export async function commitStagedSerializedPdf(
    context: IDocumentsSenderIdContext,
    sessionId: unknown,
    stagedOutput: ITypedStagedArtifact,
) {
    const session = getOwnedStagedSession(context, sessionId);
    if (session.isCommitting) {
        throw new Error('PDF persistence session is already committing');
    }
    session.isCommitting = true;
    session.lifecycleOperation.markCommitStarted();
    clearSessionTimeout(session);
    const executeCommit = async () => {
        try {
            const result = await commitSession(session, stagedOutput);
            const path = result.targetWriteCommitted ? requireDocumentRef(session.targetPath) : null;
            if (result.targetWriteCommitted) {
                finishSessionLifecycle(session);
                await rm(session.tempPath, { force: true }).catch(() => undefined);
            } else {
                await cleanupSession(session);
            }
            return {
                path,
                validation: result.validation,
            };
        } catch (error) {
            await cleanupSession(session);
            throw error;
        }
    };
    const commitPromise = session.queue.then(executeCommit, executeCommit);
    session.queue = commitPromise.then(
        () => undefined,
        () => undefined,
    );
    return commitPromise;
}

export async function cancelStagedSerializedPdf(
    context: IDocumentsSenderIdContext,
    sessionId: unknown,
    stagedOutput: ITypedStagedArtifact,
) {
    const session = getOwnedStagedSession(context, sessionId);
    if (session.isCommitting) {
        throw new Error('PDF persistence session is already committing');
    }
    if (!isDeepStrictEqual(stagedOutput, session.stagedOutput)) {
        throw new Error('Serialized PDF persistence session does not match the staged artifact');
    }
    await cleanupSession(session);
    return true;
}

export function attachSerializedPdfPersistencePort(event: IpcMainEvent, rawSessionId: unknown) {
    const session = getSessionForPortEvent(event, rawSessionId);
    if (session.portAttached) {
        throw new Error('PDF persistence MessagePort is already attached');
    }
    const port = event.ports[0];
    if (!port) {
        throw new Error('PDF persistence MessagePort is missing');
    }
    session.portAttached = true;
    let resolvePortClosed!: () => void;
    const portClosed = new Promise<void>((resolve) => {
        resolvePortClosed = resolve;
    });

    port.on('message', (messageEvent) => {
        const maxQueuedMessages = SERIALIZED_PDF_MAX_IN_FLIGHT_CHUNKS + 2;
        if (session.portQueueOverflowed || sessions.get(session.id) !== session) {
            return;
        }
        if (session.pendingPortMessages >= maxQueuedMessages) {
            session.portQueueOverflowed = true;
            return;
        }
        session.pendingPortMessages += 1;
        const processMessage = async () => {
            try {
                await handlePortMessage(session, port, messageEvent);
            } finally {
                session.pendingPortMessages = Math.max(0, session.pendingPortMessages - 1);
            }
        };
        session.queue = session.queue.then(processMessage, processMessage);
    });
    port.once('close', () => {
        if (sessions.get(session.id) === session && !session.isCommitting && !session.isStaged) {
            void cleanupSession(session).then(resolvePortClosed, resolvePortClosed);
            return;
        }
        // A session that timed out or failed is already being cleaned up; the
        // port counts as closed once that cleanup has removed its temp file.
        void (session.cleanupPromise ?? Promise.resolve()).then(resolvePortClosed, resolvePortClosed);
    });
    port.start();
    refreshSessionTimeout(session, 'progress');
    port.postMessage(createPdfPersistenceReadyFrame());
    return portClosed;
}

async function handlePortMessage(session: ISerializedPdfPersistenceSession, port: MessagePortMain, message: unknown) {
    let errorPhase: TPdfPersistenceErrorPhase = 'streaming';
    let errorSeq: number | undefined;
    try {
        if (sessions.get(session.id) !== session) {
            return;
        }
        if (session.portQueueOverflowed) {
            throw new Error(`PDF persistence stream exceeded queued message limit (${SERIALIZED_PDF_MAX_IN_FLIGHT_CHUNKS + 2})`);
        }
        if (session.lifecycleOperation.signal.aborted && !session.isCommitting) {
            throw createAbortError('PDF persistence stream canceled during shutdown');
        }
        const normalizedMessage = normalizePdfPersistencePreloadToMainPayload(message);
        if (!isPdfPersistencePreloadToMainPayload(normalizedMessage)) {
            throw new Error(`Unknown PDF persistence message (${describePdfPersistenceMessage(normalizedMessage)})`);
        }
        const payload = normalizedMessage;
        if (payload.type === 'chunk') {
            errorPhase = 'streaming';
            if (session.lifecycleOperation.signal.aborted && !session.isCommitting) {
                throw createAbortError('PDF persistence stream canceled during shutdown');
            }
            errorSeq = typeof payload.seq === 'number' ? payload.seq : undefined;
            if (payload.seq !== session.nextSeq) {
                throw new Error('Unexpected PDF persistence chunk sequence');
            }

            const bytes = getPdfPersistenceChunkBytes(payload.bytes);
            if (bytes.byteLength === 0) {
                throw new Error('PDF persistence chunk must not be empty');
            }
            if (bytes.byteLength > session.maxChunkBytes) {
                throw new Error(`PDF persistence chunk exceeds maximum size (${session.maxChunkBytes} bytes)`);
            }
            const receivedBytes = session.receivedBytes + bytes.byteLength;
            if (receivedBytes > session.totalBytes) {
                throw new Error('PDF persistence stream exceeded expected byte count');
            }

            await writeFileHandleFully(session.handle, bytes);
            session.receivedBytes = receivedBytes;
            session.hash.update(bytes);
            session.streamedTail = updateStreamedTail(session.streamedTail, bytes);
            port.postMessage(createPdfPersistenceAckFrame(session.nextSeq, session.receivedBytes));
            session.nextSeq += 1;
            refreshSessionTimeout(session, 'progress');
            return;
        }

        if (payload.type === 'complete') {
            errorPhase = 'complete';
            if (session.lifecycleOperation.signal.aborted && !session.isCommitting) {
                throw createAbortError('PDF persistence stream canceled during shutdown');
            }
            refreshSessionTimeout(session, 'result');
            const stageResult = await stageSession(session);
            if (stageResult.stagedOutput === null) {
                await cleanupSession(session);
                port.postMessage(createPdfPersistenceResultFrame(null, stageResult.validation));
            } else {
                port.postMessage(createPdfPersistenceStagedFrame(session.id, stageResult.stagedOutput, stageResult.validation));
            }
            port.close();
            return;
        }

        await cleanupSession(session);
        port.postMessage(
            createPdfPersistenceErrorFrame('PDF persistence stream canceled', {
                phase: 'cancel',
                expected: true,
            }),
        );
        port.close();
        return;
    } catch (error) {
        await cleanupSession(session);
        const errorFrameOptions: {
            phase: TPdfPersistenceErrorPhase;
            seq?: number;
        } = { phase: errorPhase };
        if (errorSeq !== undefined) {
            errorFrameOptions.seq = errorSeq;
        }
        port.postMessage(createPdfPersistenceErrorFrame(error, errorFrameOptions));
        port.close();
    }
}

export async function shutdownSerializedPdfPersistence() {
    while (sessions.size > 0 || pendingCleanupPromises.size > 0) {
        const activeSessionPromises = [...sessions.values()].map(async (session) => {
            if (session.isCommitting) {
                await session.queue.catch(() => undefined);
                return;
            }
            await cleanupSession(session);
        });
        await Promise.all([...activeSessionPromises, ...pendingCleanupPromises].map((promise) => promise.catch(() => undefined)));
    }
}
