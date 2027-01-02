import { sha256Hex } from '@app/platform/browser/browserStagedArtifact';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { canStoreBrowserOcrModels } from '@app/utils/browserOcrSupport';
import { isInstalledAndroidApp } from '@app/platform/androidShell';
import { isStorageQuotaError } from '@app/utils/storageQuotaError';
import type { IOcrModelDownloadProgress } from '@contracts/electronApiOcr';
import {
    getOcrModelDownloadUrl,
    OCR_LANGUAGE_MODEL_BYTES,
    OCR_LANGUAGE_MODEL_SHA256,
    OCR_MODEL_CODES,
    type TOcrModelCode,
} from '@contracts/ocrLanguages';

export { canStoreBrowserOcrModels };

/**
 * The browser's OCR models: the pinned models from `evb-ocr-models` desktop
 * uses, downloaded once per browser profile and kept in Cache Storage, which
 * the page and the engine workers both read. Bytes are checked against the
 * registry's size and SHA-256 when they arrive and again when a worker loads
 * them.
 */

const MODEL_CACHE_NAME = 'evb-ocr-models-v1';
// As on desktop: an attempt fails after this long without headers or body
// bytes, however long a steady download takes in total.
const DOWNLOAD_STALL_TIMEOUT_MS = 90_000;
const DOWNLOAD_ATTEMPTS = 3;
const RETRY_DELAY_MS = 1_500;
const NON_RETRYABLE_HTTP_STATUSES = new Set([400, 401, 403, 404, 410]);

type TProgressListener = (progress: IOcrModelDownloadProgress) => void;

interface ISharedDownload {
    promise: Promise<void>;
    controller: AbortController;
    listeners: Set<TProgressListener>;
    waiters: number;
    progress?: IOcrModelDownloadProgress;
}

const downloads = new Map<TOcrModelCode, ISharedDownload>();

export class BrowserOcrModelError extends Error {
    public readonly retryable: boolean;
    /** The browser's storage for this site is full, so the model could not be kept. */
    public readonly storageFull: boolean;

    public constructor(message: string, retryable: boolean, storageFull = false) {
        super(message);
        this.name = 'BrowserOcrModelError';
        this.retryable = retryable;
        this.storageFull = storageFull;
    }
}

function storageFullError(code: TOcrModelCode) {
    return new BrowserOcrModelError(`OCR model ${code} could not be stored: the browser's storage is full`, false, true);
}

/**
 * Whether OCR stopped because this site's storage is full: a model that could
 * not be kept, a store write the browser refused, or either reported by a
 * worker under the `OCR_STORAGE_QUOTA_EXCEEDED` code. A full store stays full
 * for every page, so this ends the job.
 */
export function isBrowserOcrStorageFullError(error: unknown) {
    return (
        (error instanceof BrowserOcrModelError && error.storageFull) ||
        isStorageQuotaError(error) ||
        (error instanceof Error && 'code' in error && error.code === 'OCR_STORAGE_QUOTA_EXCEEDED')
    );
}

let pruneUnpinnedModelsPromise: Promise<void> | null = null;

function resolvePinnedModelUrls() {
    const baseHref = typeof globalThis.location?.href === 'string' ? globalThis.location.href : undefined;
    return new Set(
        OCR_MODEL_CODES.map((code) => {
            const url = getOcrModelDownloadUrl(code);
            return baseHref ? new URL(url, baseHref).href : new URL(url).href;
        }),
    );
}

async function pruneUnpinnedModels(cache: Cache) {
    try {
        if (typeof cache.keys !== 'function') {
            return;
        }
        const pinnedUrls = resolvePinnedModelUrls();
        const requests = await cache.keys();
        await Promise.all(requests.filter((request) => !pinnedUrls.has(request.url)).map((request) => cache.delete(request)));
    } catch (error) {
        console.warn('[browser-ocr-models] Failed to prune unpinned cached OCR models', error);
    }
}

/** The model cache; a full store fails it as storage, not as a download to retry. */
async function openModelCache(code: TOcrModelCode) {
    let cache: Cache;
    try {
        cache = await caches.open(MODEL_CACHE_NAME);
    } catch (error) {
        throw isStorageQuotaError(error) ? storageFullError(code) : error;
    }
    if (!pruneUnpinnedModelsPromise) {
        pruneUnpinnedModelsPromise = pruneUnpinnedModels(cache);
    }
    await pruneUnpinnedModelsPromise;
    return cache;
}

function abortError(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : new DOMException('OCR model download was canceled', 'AbortError');
}

async function isPinnedModel(code: TOcrModelCode, bytes: Uint8Array<ArrayBuffer>) {
    return bytes.byteLength === OCR_LANGUAGE_MODEL_BYTES[code] && (await sha256Hex(bytes)) === OCR_LANGUAGE_MODEL_SHA256[code];
}

function nativeModelUrl(code: TOcrModelCode) {
    return `/_evb/models/${code}.traineddata`;
}

async function installAndroidModel(code: TOcrModelCode, bytes: Uint8Array<ArrayBuffer>, signal: AbortSignal) {
    const { installOcrModel } = await import('@app/platform/android/androidEngine');
    await installOcrModel(code, bytes, signal);
}

// Old WebView downloads become native only after ModelStore verifies and
// publishes the file. A failed transfer leaves the previous cache usable.
async function migrateAndroidModel(code: TOcrModelCode, signal: AbortSignal) {
    if (typeof caches === 'undefined' || !(await caches.has(MODEL_CACHE_NAME))) {
        return false;
    }
    const cache = await caches.open(MODEL_CACHE_NAME);
    const url = getOcrModelDownloadUrl(code);
    const response = await cache.match(url);
    if (!response) {
        return false;
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    const valid = await isPinnedModel(code, bytes);
    if (valid) {
        await installAndroidModel(code, bytes, signal);
    }
    // Native installation already published the verified model; a transient
    // Cache Storage cleanup failure must not fail the OCR handoff.
    try {
        await cache.delete(url);
    } catch {
        // Ignore cleanup failure after verified native publication.
    }
    return valid;
}

export async function hasInstalledOcrModel(code: TOcrModelCode) {
    if (isInstalledAndroidApp()) {
        // Presence check for the OCR panel; full SHA-256 verification still runs on GET and before OCR starts.
        const response = await fetch(nativeModelUrl(code), { method: 'HEAD', cache: 'no-store' });
        return response.status === 200;
    }
    return hasCachedOcrModel(code);
}

export async function hasCachedOcrModel(code: TOcrModelCode) {
    if (isInstalledAndroidApp()) {
        // The native route verifies the complete digest before serving a range.
        const response = await fetch(nativeModelUrl(code), { headers: { Range: 'bytes=0-0' }, cache: 'no-store' });
        return response.status === 206;
    }
    const cache = await openModelCache(code);
    return (await cache.match(getOcrModelDownloadUrl(code))) !== undefined;
}

/** This context's model repairs, each running alone among the repairs of its model. */
const repairs = new Map<TOcrModelCode, Promise<unknown>>();

async function underRepairLock<T>(code: TOcrModelCode, signal: AbortSignal | undefined, repair: () => Promise<T>): Promise<T> {
    while (true) {
        if (signal?.aborted) {
            throw abortError(signal);
        }
        const previous = repairs.get(code);
        if (!previous) {
            break;
        }
        await awaitWithAbort(
            previous.catch(() => undefined),
            signal,
        );
    }
    const run =
        typeof navigator !== 'undefined' && navigator.locks
            ? navigator.locks.request(`evb-ocr-model-repair:${code}`, signal ? { signal } : {}, repair)
            : repair();
    repairs.set(code, run);
    try {
        return await run;
    } finally {
        if (repairs.get(code) === run) {
            repairs.delete(code);
        }
    }
}

/**
 * Repairs one native Android OCR model once under the model's repair lock.
 * Re-checks the verified native route first so a slower caller reuses a repair
 * another caller already stored, then re-downloads through the shared download
 * and verifies the installed file again before returning.
 */
export async function repairAndroidOcrModel(
    code: TOcrModelCode,
    options: {
        signal?: AbortSignal;
        onProgress?: TProgressListener;
    } = {},
) {
    const { signal, onProgress } = options;
    return underRepairLock(code, signal, async () => {
        if (await awaitWithAbort(hasCachedOcrModel(code), signal)) {
            return;
        }
        await ensureBrowserOcrModel(code, {
            ...(signal !== undefined ? { signal } : {}),
            ...(onProgress !== undefined ? { onProgress } : {}),
        });
        if (!(await awaitWithAbort(hasCachedOcrModel(code), signal))) {
            throw new BrowserOcrModelError(`The stored OCR model ${code} is damaged; it will be downloaded again`, true);
        }
    });
}

/**
 * A cached model's verified bytes. A damaged entry heals once: under the
 * model's repair lock it is read again and, if still damaged, removed,
 * downloaded again through the shared download and read again, so a slower
 * reader never removes the repair a faster one stored. A missing entry joins
 * this context's download or repair in flight; with neither it is not
 * downloaded. Only a model still missing or damaged after that fails the read.
 */
export async function readCachedOcrModel(code: TOcrModelCode, signal?: AbortSignal) {
    if (isInstalledAndroidApp()) {
        const response = await fetch(nativeModelUrl(code), { cache: 'no-store', signal: signal ?? null });
        if (response.status !== 200) {
            throw new BrowserOcrModelError(`OCR model ${code} is not downloaded`, true);
        }
        const bytes = new Uint8Array(await response.arrayBuffer());
        if (bytes.byteLength !== OCR_LANGUAGE_MODEL_BYTES[code]) {
            throw new BrowserOcrModelError(`The stored OCR model ${code} is incomplete; it will be downloaded again`, true);
        }
        return bytes;
    }
    const cache = await awaitWithAbort(openModelCache(code), signal);
    const url = getOcrModelDownloadUrl(code);
    // Read-only work can outlive a canceled repair. Keep mutations inside the lock until they settle.
    const read = async () => {
        const response = await awaitWithAbort(cache.match(url), signal);
        if (!response) {
            return null;
        }
        const bytes = new Uint8Array(await awaitWithAbort(response.arrayBuffer(), signal));
        return { bytes, valid: await awaitWithAbort(isPinnedModel(code, bytes), signal) };
    };
    const cached = await read();
    if (cached?.valid) {
        return cached.bytes;
    }
    return underRepairLock(code, signal, async () => {
        const current = await read();
        if (current?.valid) {
            return current.bytes;
        }
        if (current) {
            await cache.delete(url);
        }
        if (current || downloads.has(code)) {
            await ensureBrowserOcrModel(code, signal === undefined ? {} : { signal });
        }
        const healed = await read();
        if (!healed) {
            throw new BrowserOcrModelError(`OCR model ${code} is not downloaded`, true);
        }
        if (healed.valid) {
            return healed.bytes;
        }
        await cache.delete(url);
        throw new BrowserOcrModelError(`The stored OCR model ${code} is damaged; it will be downloaded again`, true);
    });
}

async function readBodyWithStallTimeout(
    response: Response,
    code: TOcrModelCode,
    attempt: number,
    signal: AbortSignal,
    report: TProgressListener,
) {
    const totalBytes = OCR_LANGUAGE_MODEL_BYTES[code];
    const reader = response.body?.getReader();
    if (!reader) {
        throw new BrowserOcrModelError(`OCR model ${code} download returned no body`, true);
    }
    const bytes = new Uint8Array(totalBytes);
    let receivedBytes = 0;
    for (;;) {
        let stallTimer: ReturnType<typeof setTimeout> | undefined;
        const stalled = new Promise<never>((_resolve, reject) => {
            stallTimer = setTimeout(
                () => reject(new BrowserOcrModelError(`OCR model ${code} download stalled`, true)),
                DOWNLOAD_STALL_TIMEOUT_MS,
            );
        });
        try {
            const chunk = await Promise.race([reader.read(), stalled]);
            if (chunk.done) {
                break;
            }
            if (receivedBytes + chunk.value.byteLength > totalBytes) {
                throw new BrowserOcrModelError(`OCR model ${code} download is larger than the pinned model`, false);
            }
            bytes.set(chunk.value, receivedBytes);
            receivedBytes += chunk.value.byteLength;
            report({
                languageCode: code,
                receivedBytes,
                totalBytes,
                attempt,
                maxAttempts: DOWNLOAD_ATTEMPTS,
                retrying: false,
            });
        } catch (error) {
            await reader.cancel().catch(() => {});
            throw signal.aborted ? abortError(signal) : error;
        } finally {
            clearTimeout(stallTimer);
        }
    }
    if (receivedBytes !== totalBytes) {
        throw new BrowserOcrModelError(`OCR model ${code} download ended early`, true);
    }
    return bytes;
}

async function downloadAttempt(code: TOcrModelCode, attempt: number, signal: AbortSignal, report: TProgressListener) {
    if (signal.aborted) {
        throw abortError(signal);
    }
    const attemptController = new AbortController();
    const abortAttempt = () => attemptController.abort(signal.reason);
    signal.addEventListener('abort', abortAttempt, { once: true });
    const headerTimer = setTimeout(
        () => attemptController.abort(new BrowserOcrModelError(`OCR model ${code} download stalled`, true)),
        DOWNLOAD_STALL_TIMEOUT_MS,
    );
    try {
        const response = await fetch(getOcrModelDownloadUrl(code), {
            signal: attemptController.signal,
            cache: 'no-store',
            credentials: 'omit',
        });
        clearTimeout(headerTimer);
        if (!response.ok) {
            throw new BrowserOcrModelError(
                `OCR model ${code} download failed with HTTP ${response.status}`,
                !NON_RETRYABLE_HTTP_STATUSES.has(response.status),
            );
        }
        const bytes = await readBodyWithStallTimeout(response, code, attempt, attemptController.signal, report);
        if (!(await isPinnedModel(code, bytes))) {
            throw new BrowserOcrModelError(`OCR model ${code} does not match its pinned SHA-256`, true);
        }
        return bytes;
    } catch (error) {
        if (signal.aborted) {
            throw abortError(signal);
        }
        if (attemptController.signal.reason instanceof BrowserOcrModelError) {
            throw attemptController.signal.reason;
        }
        throw error instanceof BrowserOcrModelError
            ? error
            : new BrowserOcrModelError(
                  `OCR model ${code} download failed: ${error instanceof Error ? error.message : String(error)}`,
                  true,
              );
    } finally {
        clearTimeout(headerTimer);
        signal.removeEventListener('abort', abortAttempt);
    }
}

function waitBeforeRetry(signal: AbortSignal, attempt: number) {
    return new Promise<void>((resolve, reject) => {
        const timer = setTimeout(() => {
            signal.removeEventListener('abort', onAbort);
            resolve();
        }, RETRY_DELAY_MS * attempt);
        const onAbort = () => {
            clearTimeout(timer);
            reject(abortError(signal));
        };
        signal.addEventListener('abort', onAbort, { once: true });
    });
}

async function downloadAndStore(code: TOcrModelCode, signal: AbortSignal, report: TProgressListener) {
    // Another tab may be downloading the same model; take turns and reuse its result.
    const run = async () => {
        if (signal.aborted) {
            throw abortError(signal);
        }
        if (await awaitWithAbort(hasCachedOcrModel(code), signal)) {
            return;
        }
        if (signal.aborted) {
            throw abortError(signal);
        }
        if (isInstalledAndroidApp() && (await migrateAndroidModel(code, signal))) {
            return;
        }
        for (let attempt = 1; ; attempt += 1) {
            try {
                const bytes = await downloadAttempt(code, attempt, signal, report);
                if (isInstalledAndroidApp()) {
                    await installAndroidModel(code, bytes, signal);
                    return;
                }
                const cache = await openModelCache(code);
                try {
                    await cache.put(
                        getOcrModelDownloadUrl(code),
                        new Response(bytes, { headers: { 'content-type': 'application/octet-stream' } }),
                    );
                } catch (error) {
                    // A full store stays full however often the model downloads again.
                    throw isStorageQuotaError(error) ? storageFullError(code) : error;
                }
                return;
            } catch (error) {
                const retryable = error instanceof BrowserOcrModelError && error.retryable;
                if (signal.aborted || !retryable || attempt >= DOWNLOAD_ATTEMPTS) {
                    throw error;
                }
                report({
                    languageCode: code,
                    receivedBytes: 0,
                    totalBytes: OCR_LANGUAGE_MODEL_BYTES[code],
                    attempt: attempt + 1,
                    maxAttempts: DOWNLOAD_ATTEMPTS,
                    retrying: true,
                });
                await waitBeforeRetry(signal, attempt);
            }
        }
    };
    if (typeof navigator !== 'undefined' && navigator.locks) {
        await navigator.locks.request(`evb-ocr-model:${code}`, { signal }, run);
    } else {
        await run();
    }
}

/**
 * Makes one model available. Concurrent callers share one download; a caller
 * that cancels stops waiting, and the download stops when no caller is left.
 */
export async function ensureBrowserOcrModel(
    code: TOcrModelCode,
    options: {
        signal?: AbortSignal;
        onProgress?: TProgressListener;
    } = {},
) {
    options.signal?.throwIfAborted();
    let download = downloads.get(code);
    if (!download) {
        const controller = new AbortController();
        const listeners = new Set<TProgressListener>();
        const created: ISharedDownload = {
            controller,
            listeners,
            waiters: 0,
            promise: Promise.resolve(),
        };
        created.promise = downloadAndStore(code, controller.signal, (progress) => {
            created.progress = progress;
            for (const listener of listeners) {
                listener(progress);
            }
        }).finally(() => {
            if (downloads.get(code) === created) {
                downloads.delete(code);
            }
        });
        created.promise.catch(() => {});
        downloads.set(code, created);
        download = created;
    }
    const listener = options.onProgress;
    if (listener) {
        download.listeners.add(listener);
        if (download.progress) {
            listener(download.progress);
        }
    }
    download.waiters += 1;
    try {
        await awaitWithAbort(download.promise, options.signal);
    } finally {
        download.waiters -= 1;
        if (listener) {
            download.listeners.delete(listener);
        }
        if (options.signal?.aborted && download.waiters === 0 && downloads.get(code) === download) {
            downloads.delete(code);
            download.controller.abort(abortError(options.signal));
        }
    }
}
