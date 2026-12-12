import { readBrowserExtensionDocumentUrl } from '@contracts/browserExtensionLaunch';
import type { TDocumentRef } from '@contracts/documentRef';
import {
    abortPrefetchedExtensionResponse,
    openBrowserExtensionUrlNatively,
    readRememberedExtensionDocumentRef,
    type IBrowserExtensionLaunchSession,
    type IBrowserExtensionPrefetchedLaunch,
} from '@app/platform/browserExtensionLaunch';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { getBrowserWindowId } from '@app/platform/browserWindowTabs';
import { hasBrowserWorkspaceCheckpoint } from '@app/platform/browser/browserWorkspaceRecovery';
import { BrowserLogger } from '@app/utils/browserLogger';
import { isBrowserExtensionPage } from '@app/utils/isBrowserExtensionPage';
import { detectDocumentFormat, DOCUMENT_HEADER_BYTES } from '@pdf-core/documentOpenFileTypes';

// The Chrome extension's viewer page opens the document the extension
// redirected here (packages/chrome-extension). Anything it cannot open as a
// PDF or DjVu document, Chrome opens itself.

type TLaunchDocumentKind = 'pdf' | 'djvu';

interface ILaunchResponse {
    /** The document's bytes as they arrive; nothing holds them whole. */
    body: ReadableStream<Uint8Array>;
    contentDisposition: string | null;
    totalBytes: number | null;
    progressReportedByTransport?: boolean;
    url: string;
}

const FILE_EXTENSION: Record<TLaunchDocumentKind, string> = {
    pdf: '.pdf',
    djvu: '.djvu',
};
const FILE_EXTENSION_PATTERN: Record<TLaunchDocumentKind, RegExp> = {
    pdf: /\.pdf$/iu,
    djvu: /\.djvu?$/iu,
};

function createAbortError() {
    return new DOMException('The document download was aborted', 'AbortError');
}

function parseIdentityContentLength(headers: Headers): number | null {
    const encoding = headers.get('content-encoding')?.trim().toLowerCase();
    if (encoding && encoding !== 'identity') {
        return null;
    }
    const rawLength = headers.get('content-length')?.trim();
    if (!rawLength || !/^\d+$/u.test(rawLength)) {
        return null;
    }
    const parsed = Number(rawLength);
    return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
}

/**
 * Reads the start of `body` far enough to know what it is, and returns a stream of all of it from its first byte:
 * the chunks read so far, then the rest as it arrives. Only the header's chunks are held, and each byte is reported once.
 */
async function peekDocumentHeader(
    body: ReadableStream<Uint8Array>,
    signal: AbortSignal,
    onReceivedBytes?: (receivedBytes: number, done: boolean) => void,
) {
    const reader = body.getReader();
    const onAbort = () => {
        void reader.cancel(createAbortError()).catch(() => undefined);
    };
    if (signal.aborted) {
        onAbort();
        throw createAbortError();
    }
    signal.addEventListener('abort', onAbort, { once: true });

    const chunks: Uint8Array[] = [];
    let length = 0;
    let receivedBytes = 0;
    let ended = false;
    try {
        while (length < DOCUMENT_HEADER_BYTES) {
            const next = await reader.read();
            if (signal.aborted) {
                await reader.cancel(createAbortError()).catch(() => undefined);
                throw createAbortError();
            }
            if (next.done) {
                ended = true;
                break;
            }
            chunks.push(next.value);
            length += next.value.byteLength;
            receivedBytes += next.value.byteLength;
            onReceivedBytes?.(receivedBytes, false);
        }
    } catch (error) {
        signal.removeEventListener('abort', onAbort);
        throw error;
    }
    if (ended) {
        onReceivedBytes?.(receivedBytes, true);
        signal.removeEventListener('abort', onAbort);
    }

    const header = new Uint8Array(Math.min(length, DOCUMENT_HEADER_BYTES));
    let offset = 0;
    for (const chunk of chunks) {
        if (offset === header.byteLength) {
            break;
        }
        const part = chunk.subarray(0, header.byteLength - offset);
        header.set(part, offset);
        offset += part.byteLength;
    }

    const stream = new ReadableStream<Uint8Array>({
        start(controller) {
            for (const chunk of chunks) {
                controller.enqueue(chunk);
            }
            chunks.length = 0;
            if (ended) {
                controller.close();
            }
        },
        async pull(controller) {
            if (signal.aborted) {
                signal.removeEventListener('abort', onAbort);
                await reader.cancel(createAbortError()).catch(() => undefined);
                controller.error(createAbortError());
                return;
            }
            try {
                const next = await reader.read();
                if (signal.aborted) {
                    signal.removeEventListener('abort', onAbort);
                    await reader.cancel(createAbortError()).catch(() => undefined);
                    controller.error(createAbortError());
                    return;
                }
                if (next.done) {
                    signal.removeEventListener('abort', onAbort);
                    onReceivedBytes?.(receivedBytes, true);
                    controller.close();
                } else {
                    receivedBytes += next.value.byteLength;
                    onReceivedBytes?.(receivedBytes, false);
                    controller.enqueue(next.value);
                }
            } catch (error) {
                signal.removeEventListener('abort', onAbort);
                controller.error(error);
            }
        },
        cancel: (reason) => {
            signal.removeEventListener('abort', onAbort);
            return reader.cancel(reason);
        },
    });
    // A body that ended within its header has that size; any other is longer than a DjVu header can claim.
    return { header, size: ended ? length : Number.MAX_SAFE_INTEGER, stream };
}

function detectDocumentKind(header: Uint8Array, size: number): TLaunchDocumentKind | null {
    const format = detectDocumentFormat(header, size);
    // A truncated DjVu still goes to the DjVu decoder, which can show the pages it holds.
    if (format === 'invalid-djvu') {
        return 'djvu';
    }
    return format === 'pdf' || format === 'djvu' ? format : null;
}

function decodeFileName(value: string) {
    try {
        return decodeURIComponent(value);
    } catch {
        return value;
    }
}

/** The name a server gave the file, preferring the RFC 6266 extended form. */
function readDispositionFileName(contentDisposition: string | null) {
    if (!contentDisposition) {
        return null;
    }
    const extended = /filename\*\s*=\s*[^']*'[^']*'([^;]+)/iu.exec(contentDisposition)?.[1];
    if (extended) {
        return decodeFileName(extended.trim());
    }
    return /filename\s*=\s*(?:"([^"]+)"|([^;]+))/iu.exec(contentDisposition)?.slice(1).find(Boolean)?.trim() ?? null;
}

function readUrlFileName(url: string) {
    const segment = new URL(url).pathname.split('/').findLast(Boolean);
    return segment ? decodeFileName(segment) : null;
}

function resolveLaunchFileName(response: Pick<ILaunchResponse, 'contentDisposition' | 'url'>, kind?: TLaunchDocumentKind) {
    const name = (readDispositionFileName(response.contentDisposition) ?? readUrlFileName(response.url) ?? 'document').replaceAll(
        /[\\/]/gu,
        '_',
    );
    if (!kind) {
        return name;
    }
    return FILE_EXTENSION_PATTERN[kind].test(name) ? name : `${name}${FILE_EXTENSION[kind]}`;
}

// fetch() cannot read file URLs; an extension that may read local files can with XHR.
function readLocalFile(
    url: string,
    signal: AbortSignal,
    onProgress?: (receivedBytes: number, totalBytes: number | null, force?: boolean) => void,
) {
    return new Promise<ILaunchResponse>((resolve, reject) => {
        if (signal.aborted) {
            reject(createAbortError());
            return;
        }
        const request = new XMLHttpRequest();
        const onAbort = () => {
            request.abort();
            reject(createAbortError());
        };
        const cleanup = () => signal.removeEventListener('abort', onAbort);
        signal.addEventListener('abort', onAbort, { once: true });
        request.open('GET', url);
        request.responseType = 'blob';
        request.onprogress = (event) => {
            const total = event.lengthComputable && event.total > 0 ? event.total : null;
            onProgress?.(event.loaded, total);
        };
        request.onload = () => {
            cleanup();
            if (signal.aborted) {
                reject(createAbortError());
                return;
            }
            if (request.response instanceof Blob) {
                const total = request.response.size > 0 ? request.response.size : null;
                onProgress?.(request.response.size, total, true);
                resolve({
                    body: request.response.stream(),
                    contentDisposition: null,
                    totalBytes: total,
                    progressReportedByTransport: true,
                    url,
                });
            } else {
                reject(new Error('The local file could not be read'));
            }
        };
        request.onerror = () => {
            cleanup();
            reject(new Error('The local file could not be read'));
        };
        request.onabort = () => {
            cleanup();
            reject(createAbortError());
        };
        request.send();
    });
}

async function readLaunchDocument(
    url: string,
    session: IBrowserExtensionLaunchSession,
    prefetched?: IBrowserExtensionPrefetchedLaunch,
): Promise<ILaunchResponse> {
    if (session.abortSignal.aborted) {
        abortPrefetchedExtensionResponse(prefetched);
        throw createAbortError();
    }
    if (new URL(url).protocol === 'file:') {
        abortPrefetchedExtensionResponse(prefetched);
        return readLocalFile(url, session.abortSignal, (received, total, force) => session.reportProgress(received, total, force));
    }
    const usePrefetched = prefetched?.url === url;
    if (!usePrefetched) {
        abortPrefetchedExtensionResponse(prefetched);
    }
    const response = usePrefetched ? await prefetched.response : await fetch(url, { credentials: 'include', signal: session.abortSignal });
    if (session.abortSignal.aborted) {
        await response.body?.cancel().catch(() => undefined);
        throw createAbortError();
    }
    // An error page is not the document, nor is a range of it: storing that would keep, and reopen, a truncated
    // copy. A refused response's body is cancelled, so its connection does not go on downloading it.
    const refusal = !response.ok
        ? `The document request failed with HTTP ${String(response.status)}`
        : response.status === 206 || response.headers.has('content-range')
          ? 'The server sent part of the document'
          : null;
    if (refusal !== null) {
        await response.body?.cancel().catch(() => undefined);
        throw new Error(refusal);
    }
    return {
        body: response.body ?? new Blob().stream(),
        contentDisposition: response.headers.get('content-disposition'),
        totalBytes: parseIdentityContentLength(response.headers),
        url: response.url || url,
    };
}

async function fetchLaunchDocument(
    documentUrl: string,
    session: IBrowserExtensionLaunchSession,
    prefetched?: IBrowserExtensionPrefetchedLaunch,
) {
    const response = await readLaunchDocument(documentUrl, session, prefetched);
    session.setMetadata({
        fileName: resolveLaunchFileName(response),
        totalBytes: response.totalBytes,
    });
    if (response.progressReportedByTransport) {
        // Local file XHR already finished reading the file bytes; switch to the normal opening bar while storing in OPFS.
        session.setDownloading(false);
    }
    const reportReceived = response.progressReportedByTransport
        ? undefined
        : (receivedBytes: number, done: boolean) => {
              session.reportProgress(receivedBytes, response.totalBytes, done);
          };
    const { header, size, stream } = await peekDocumentHeader(response.body, session.abortSignal, reportReceived);
    const kind = detectDocumentKind(header, size);
    if (!kind) {
        await stream.cancel().catch(() => undefined);
        throw new Error('The response is not a PDF or DjVu document');
    }
    const fileName = resolveLaunchFileName(response, kind);
    session.setMetadata({
        fileName,
        isDjvu: kind === 'djvu',
        totalBytes: response.totalBytes,
    });
    // The body streams into the stored copy as it downloads. That copy is locked before it exists, so no window's
    // startup collection takes it; a download that fails part way leaves no document, and Chrome opens the URL.
    // A store that fails before it reads the body still lets it go, so the connection stops downloading it.
    let ref: TDocumentRef;
    try {
        ref = await browserDocumentStore.createStoredDocument(fileName, stream, {
            kind: 'source',
            retention: 'durable',
            mimeType: kind === 'pdf' ? 'application/pdf' : 'image/vnd.djvu',
        });
    } catch (error) {
        await stream.cancel().catch(() => undefined);
        throw error;
    }
    // If Cancel or tab close raced with the final manifest commit, remove the unadopted copy immediately.
    if (session.abortSignal.aborted) {
        await browserDocumentStore.remove(ref).catch(() => undefined);
        throw createAbortError();
    }
    return ref;
}

// A window with unsaved work restores its own tabs, the launched document among them.
async function hasWindowRecovery() {
    try {
        const windowId = getBrowserWindowId();
        return windowId !== null && (await hasBrowserWorkspaceCheckpoint(windowId));
    } catch {
        return false;
    }
}

/** The document this history entry already opened, while the browser still stores it. */
async function readLaunchedDocument() {
    const launched = readRememberedExtensionDocumentRef();
    return launched && (await browserDocumentStore.exists(launched)) ? launched : null;
}

/**
 * Opens the document the page was launched with. The launch parameter stays
 * in the URL, so the address bar shows the document's source and a bookmark
 * opens it again; a reload reuses the copy this history entry stored once the
 * workspace opens it successfully.
 */
export async function openBrowserExtensionDocument(session: IBrowserExtensionLaunchSession): Promise<TDocumentRef | null> {
    const { prefetched } = session;
    if (!isBrowserExtensionPage()) {
        abortPrefetchedExtensionResponse(prefetched);
        session.resolveDocument(null);
        return null;
    }
    session.setNewDocumentCleanup((ref) => browserDocumentStore.remove(ref).catch(() => undefined));

    if (session.abortSignal.aborted) {
        abortPrefetchedExtensionResponse(prefetched);
        if (!session.isOpeningInChromeRequested()) {
            session.resolveDocument(null);
        }
        return null;
    }

    const launched = await readLaunchedDocument();
    if (launched) {
        abortPrefetchedExtensionResponse(prefetched);
        if (await hasWindowRecovery()) {
            session.resolveDocument(null);
            return null;
        }
        session.setDownloading(false);
        session.resolveDocument(launched);
        return launched;
    }

    const documentUrl = session.sourceUrl ?? readBrowserExtensionDocumentUrl(location.href);
    if (!documentUrl) {
        abortPrefetchedExtensionResponse(prefetched);
        session.resolveDocument(null);
        return null;
    }

    session.setDownloading(true);
    try {
        const ref = await fetchLaunchDocument(documentUrl, session, prefetched);
        session.setDownloading(false);
        session.resolveDocument(ref, { createdByLaunch: true });
        return ref;
    } catch (error) {
        // Explicit Open in Chrome owns settling the session once Chrome replies.
        if (session.isOpeningInChromeRequested()) {
            return null;
        }
        session.setDownloading(false);
        if (session.abortSignal.aborted || session.isUserCancelled()) {
            session.resolveDocument(null);
            return null;
        }
        const keepWorkspace = !session.canAutoHandBack() || (await hasWindowRecovery()) || !session.canAutoHandBack();
        if (session.isOpeningInChromeRequested()) {
            return null;
        }
        if (session.abortSignal.aborted || session.isUserCancelled()) {
            session.resolveDocument(null);
            return null;
        }
        if (keepWorkspace) {
            BrowserLogger.warn('browserExtensionLaunch', 'Keeping workspace instead of handing back to Chrome', error);
            session.fail(error);
            return null;
        }
        BrowserLogger.warn('browserExtensionLaunch', 'Chrome opens the document instead', error);
        const handedBack = await openBrowserExtensionUrlNatively(documentUrl);
        if (handedBack) {
            session.resolveDocument(null);
        } else {
            session.fail(error);
        }
        return null;
    }
}
