import { statSync } from 'fs';
import { open as openFileHandle, readFile, type FileHandle } from 'fs/promises';
import type { IFileStatResult } from '@contracts/electronApiDocuments';
import { requireEpochMs } from '@contracts/timestamps';
import {
    getWorkingCopyBackingEntry,
    readOpenDocument,
    runWithWorkingCopyReadBacking,
    statOpenDocument,
} from '@electron/file-access/documentStore';
import { normalizePathForLookup } from '@electron/file-access/normalizePathForLookup';
import {
    assertWithinIpcReadBudget,
    resolveExistingReadableDocumentOrImagePath,
} from '@electron/features/documents/main/documentFilePathResolution';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';
import { quarantineWorkingCopy } from '@electron/file-access/workingCopyQuarantine';
import { registerMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import { abortErrorFromSignal } from '@electron/utils/abort';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

/** Bound each IPC read independently of the total document size. */
const MAX_CHUNK = 8 * 1024 * 1024;

const RANGE_READ_GLOBAL_IN_FLIGHT_BYTES = 32 * 1024 * 1024;
const RANGE_READ_PER_DOCUMENT_IN_FLIGHT_BYTES = 8 * 1024 * 1024;
const RANGE_READ_MAX_WAITERS = 256;
const RANGE_READ_WAITER_TIMEOUT_MS = 30_000;
const MAX_CACHED_READ_HANDLES = 4;
const CACHED_READ_HANDLE_IDLE_MS = 15_000;

interface ICachedReadFileHandle {
    readonly key: string;
    readonly handle: FileHandle;
    readonly size: number;
    readonly mtimeMs: number;
    inUse: number;
    closing: boolean;
    idleTimer: ReturnType<typeof setTimeout> | null;
}

const cachedReadFileHandles = new Map<string, ICachedReadFileHandle>();

function clearCachedHandleTimer(entry: ICachedReadFileHandle) {
    if (entry.idleTimer !== null) {
        clearTimeout(entry.idleTimer);
        entry.idleTimer = null;
    }
}

function retireCachedReadFileHandle(entry: ICachedReadFileHandle): Promise<void> {
    clearCachedHandleTimer(entry);
    if (cachedReadFileHandles.get(entry.key) === entry) {
        cachedReadFileHandles.delete(entry.key);
    }
    if (entry.closing) {
        return Promise.resolve();
    }
    entry.closing = true;
    if (entry.inUse > 0) {
        return Promise.resolve();
    }
    return entry.handle.close().catch(() => undefined);
}

function scheduleCachedHandleIdleClose(entry: ICachedReadFileHandle) {
    clearCachedHandleTimer(entry);
    if (entry.closing || entry.inUse > 0) {
        return;
    }
    entry.idleTimer = setTimeout(() => {
        entry.idleTimer = null;
        if (!entry.closing && entry.inUse === 0) {
            void retireCachedReadFileHandle(entry);
        }
    }, CACHED_READ_HANDLE_IDLE_MS);
    entry.idleTimer.unref?.();
}

export async function closeCachedReadFileHandles(): Promise<void> {
    const entries = [...cachedReadFileHandles.values()];
    cachedReadFileHandles.clear();
    await Promise.allSettled(entries.map((entry) => retireCachedReadFileHandle(entry)));
}

const pendingRangeReads = new Map<string, Promise<Uint8Array>>();
const rangeReadBytesByPath = new Map<string, number>();
let rangeReadGlobalBytes = 0;
const rangeReadBudgetWaiters: Array<{
    path: string;
    bytes: number;
    resolve: () => void;
}> = [];

function getRangeReadCacheKey(filePath: string) {
    return normalizePathForLookup(filePath) || filePath;
}

function canReserveRangeRead(path: string, bytes: number) {
    const cacheKey = getRangeReadCacheKey(path);
    return (
        rangeReadGlobalBytes + bytes <= RANGE_READ_GLOBAL_IN_FLIGHT_BYTES &&
        (rangeReadBytesByPath.get(cacheKey) ?? 0) + bytes <= RANGE_READ_PER_DOCUMENT_IN_FLIGHT_BYTES
    );
}

function reserveRangeRead(path: string, bytes: number) {
    const cacheKey = getRangeReadCacheKey(path);
    rangeReadGlobalBytes += bytes;
    rangeReadBytesByPath.set(cacheKey, (rangeReadBytesByPath.get(cacheKey) ?? 0) + bytes);
}

function pumpRangeReadBudgetWaiters() {
    for (let index = 0; index < rangeReadBudgetWaiters.length;) {
        const waiter = rangeReadBudgetWaiters[index]!;
        if (!canReserveRangeRead(waiter.path, waiter.bytes)) {
            index += 1;
            continue;
        }
        rangeReadBudgetWaiters.splice(index, 1);
        reserveRangeRead(waiter.path, waiter.bytes);
        waiter.resolve();
    }
}

async function acquireRangeReadBudget(path: string, bytes: number, ownerWebContentsId: number | undefined) {
    if (!canReserveRangeRead(path, bytes)) {
        if (rangeReadBudgetWaiters.length >= RANGE_READ_MAX_WAITERS) {
            throw new Error('PDF range read queue is full; retry after active reads finish');
        }
        await new Promise<void>((resolve, reject) => {
            // The invoke and the window waiting for these bytes can give up before capacity returns.
            const owner = registerMainOperation({ kind: 'abortable-work', ownerWebContentsId });
            const settle = () => {
                clearTimeout(timer);
                owner.signal.removeEventListener('abort', abort);
                owner.complete();
            };
            const drop = (error: Error) => {
                const index = rangeReadBudgetWaiters.indexOf(waiter);
                if (index >= 0) {
                    rangeReadBudgetWaiters.splice(index, 1);
                }
                settle();
                reject(error);
            };
            const abort = () => drop(abortErrorFromSignal(owner.signal));
            const timer = setTimeout(() => drop(new Error('Timed out waiting for PDF range read capacity')), RANGE_READ_WAITER_TIMEOUT_MS);
            const waiter = {
                path,
                bytes,
                resolve: () => {
                    settle();
                    resolve();
                },
            };
            rangeReadBudgetWaiters.push(waiter);
            if (owner.signal.aborted) {
                abort();
            } else {
                owner.signal.addEventListener('abort', abort, { once: true });
            }
        });
    } else {
        reserveRangeRead(path, bytes);
    }
    let released = false;
    return () => {
        if (released) {
            return;
        }
        released = true;
        rangeReadGlobalBytes -= bytes;
        const cacheKey = getRangeReadCacheKey(path);
        const remaining = (rangeReadBytesByPath.get(cacheKey) ?? bytes) - bytes;
        if (remaining > 0) {
            rangeReadBytesByPath.set(cacheKey, remaining);
        } else {
            rangeReadBytesByPath.delete(cacheKey);
        }
        pumpRangeReadBudgetWaiters();
    };
}

/**
 * Runs a native read of `path`. A reader whose termination cannot be proven may still hold the file, so the
 * document it belongs to is quarantined rather than deleted when it closes.
 */
export async function withContentReadLease<T>(logicalRef: string, reader: () => Promise<T>) {
    try {
        return await reader();
    } catch (error) {
        const unprovenTermination = getUnprovenNativeTerminationDetail(error);
        if (unprovenTermination !== undefined) {
            quarantineWorkingCopy(logicalRef, unprovenTermination);
        }
        throw error;
    }
}

/**
 * How a native reader reaches the bytes behind an open document's ref: the current revision file, or the
 * destination while the document has none of its own, checked unchanged around the read. `null` for other paths.
 */
export function resolveDocumentReadTransport(logicalRef: string, senderId?: number) {
    const entry = getWorkingCopyBackingEntry(logicalRef, senderId);
    if (!entry) {
        return null;
    }
    const identity = statOpenDocument(entry);
    return {
        identity,
        read: <T>(reader: (physicalPath: string) => Promise<T>) =>
            withContentReadLease(entry.ref, () =>
                runWithWorkingCopyReadBacking(entry.ref, reader, senderId === undefined ? {} : { ownerWebContentsId: senderId }),
            ),
    };
}

export async function handleFileRead(context: IDocumentsSenderIdContext, filePath: unknown) {
    const resolvedPath = await resolveExistingReadableDocumentOrImagePath(filePath, context.senderId);
    const entry = getWorkingCopyBackingEntry(resolvedPath, context.senderId);
    if (entry) {
        const { size } = statOpenDocument(entry);
        assertWithinIpcReadBudget(resolvedPath, size);
        return readOpenDocument(entry, 0, size);
    }

    let size: number;
    try {
        ({ size } = statSync(resolvedPath));
    } catch {
        throw new Error(`File not found: ${String(filePath)}`);
    }

    assertWithinIpcReadBudget(resolvedPath, size);
    const buffer = await readFile(resolvedPath);
    return new Uint8Array(buffer);
}

export async function handleFileStat(context: IDocumentsSenderIdContext, filePath: unknown): Promise<IFileStatResult> {
    const resolvedPath = await resolveExistingReadableDocumentOrImagePath(filePath, context.senderId);
    const entry = getWorkingCopyBackingEntry(resolvedPath, context.senderId);
    // Sync on purpose: packaged Windows Electron mishandles fs.promises
    // metadata calls through its ASAR fs shim (issue #82).
    const s = entry ? statOpenDocument(entry) : statSync(resolvedPath);
    return {
        size: s.size,
        modifiedAt: requireEpochMs(Math.trunc('mtimeMs' in s ? s.mtimeMs : s.modifiedAt)),
    };
}

async function acquireCachedReadFileHandle(path: string): Promise<ICachedReadFileHandle> {
    const key = getRangeReadCacheKey(path);
    const st = statSync(path);
    const existing = cachedReadFileHandles.get(key);
    if (existing && !existing.closing && existing.size === st.size && existing.mtimeMs === st.mtimeMs) {
        cachedReadFileHandles.delete(key);
        cachedReadFileHandles.set(key, existing);
        clearCachedHandleTimer(existing);
        existing.inUse += 1;
        return existing;
    }
    if (existing) {
        void retireCachedReadFileHandle(existing);
    }
    const handle = await openFileHandle(path, 'r');
    let openedStat: { size: number; mtimeMs: number };
    try {
        openedStat = await handle.stat();
    } catch (error) {
        await handle.close().catch(() => undefined);
        throw error;
    }
    const entry: ICachedReadFileHandle = {
        key,
        handle,
        size: openedStat.size,
        mtimeMs: openedStat.mtimeMs,
        inUse: 1,
        closing: false,
        idleTimer: null,
    };
    const raceExisting = cachedReadFileHandles.get(key);
    if (raceExisting) {
        void retireCachedReadFileHandle(raceExisting);
    }
    while (cachedReadFileHandles.size >= MAX_CACHED_READ_HANDLES) {
        const oldest = cachedReadFileHandles.values().next().value;
        if (!oldest) {
            break;
        }
        void retireCachedReadFileHandle(oldest);
    }
    cachedReadFileHandles.set(key, entry);
    return entry;
}

async function readFileRange(path: string, offset: number, length: number) {
    const entry = await acquireCachedReadFileHandle(path);
    let failed = false;
    try {
        const buf = Buffer.allocUnsafe(length);
        const { bytesRead } = await entry.handle.read(buf, 0, length, offset);
        return new Uint8Array(buf.subarray(0, bytesRead));
    } catch (error) {
        failed = true;
        throw error;
    } finally {
        entry.inUse -= 1;
        if (failed || entry.closing) {
            entry.closing = true;
            if (cachedReadFileHandles.get(entry.key) === entry) {
                cachedReadFileHandles.delete(entry.key);
            }
            if (entry.inUse === 0) {
                clearCachedHandleTimer(entry);
                await entry.handle.close().catch(() => undefined);
            }
        } else if (entry.inUse === 0) {
            scheduleCachedHandleIdleClose(entry);
        }
    }
}

export async function handleFileReadRange(context: IDocumentsSenderIdContext, filePath: unknown, offset: unknown, length: unknown) {
    const resolvedPath = await resolveExistingReadableDocumentOrImagePath(filePath, context.senderId);
    const entry = getWorkingCopyBackingEntry(resolvedPath, context.senderId);
    const off = Number(offset);
    const len = Number(length);
    if (!Number.isSafeInteger(off) || !Number.isSafeInteger(len) || off < 0 || len <= 0) {
        throw new Error('Invalid range: offset must be >=0 and length must be >0');
    }

    const want = Math.min(len, MAX_CHUNK);
    const revision = entry?.doc.state().current?.id ?? 0;
    const readKey = `${context.senderId}\0${getRangeReadCacheKey(resolvedPath)}\0${entry?.registrationId ?? 'file'}\0${revision}\0${off}\0${want}`;
    const existingRead = pendingRangeReads.get(readKey);
    if (existingRead) {
        return existingRead;
    }

    const readPromise = (async () => {
        const releaseBudget = await acquireRangeReadBudget(resolvedPath, want, context.senderId);
        try {
            return entry ? await readOpenDocument(entry, off, want) : await readFileRange(resolvedPath, off, want);
        } finally {
            releaseBudget();
        }
    })();
    pendingRangeReads.set(readKey, readPromise);
    return readPromise.finally(() => {
        if (pendingRangeReads.get(readKey) === readPromise) {
            pendingRangeReads.delete(readKey);
        }
    });
}
