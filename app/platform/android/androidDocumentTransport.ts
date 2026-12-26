import { evbShell } from '@app/platform/android/bridge';

interface IOutputChannel extends EventTarget {
    postMessage: (bytes: ArrayBuffer) => void;
}

declare global {
    interface Window {
        EvbDocumentOutput?: IOutputChannel;
    }
}

const MAX_CHUNK = 4 * 1024 * 1024;

export async function* blobChunks(blob: Blob) {
    for (let offset = 0; offset < blob.size; offset += MAX_CHUNK) {
        yield await blob.slice(offset, offset + MAX_CHUNK).arrayBuffer();
    }
}

// One outstanding frame per transfer. Include the transfer UUID and sequence in
// each message so a late acknowledgement cannot advance a different write.
async function writeFrame(channel: IOutputChannel, id: string, sequence: number, bytes: ArrayBuffer, signal?: AbortSignal) {
    signal?.throwIfAborted();
    const key = id + ':' + sequence;
    const header = new TextEncoder().encode(key + '\n');
    const frame = new Uint8Array(header.length + bytes.byteLength);
    frame.set(header);
    frame.set(new Uint8Array(bytes), header.length);
    await new Promise<void>((resolve, reject) => {
        const fail = (error: unknown = new Error('Android document write failed')) => {
            clear();
            reject(error);
        };
        const onAbort = () => {
            try {
                signal?.throwIfAborted();
            } catch (error) {
                fail(error);
                return;
            }
            fail(new DOMException('The operation was aborted', 'AbortError'));
        };
        const timeout = window.setTimeout(() => fail(), 30000);
        function clear() {
            window.clearTimeout(timeout);
            channel.removeEventListener('message', receive);
            signal?.removeEventListener('abort', onAbort);
        }
        function receive(event: Event) {
            if (!('data' in event)) {
                return;
            }
            if (event.data === key) {
                clear();
                resolve();
            } else if (event.data === 'error:' + key) {
                fail();
            }
        }
        channel.addEventListener('message', receive);
        signal?.addEventListener('abort', onAbort, { once: true });
        try {
            channel.postMessage(frame.buffer);
        } catch {
            fail();
        }
    });
}

export type TDownloadsSaveOutcome = { status: 'saved'; uri: string; name: string; replaced: boolean } | { status: 'conflict' };

export async function sendDownloadsDocument(
    name: string,
    mime: string,
    size: number,
    chunks: AsyncIterable<ArrayBuffer>,
    options: {
        signal?: AbortSignal;
        targetUri?: string;
        expectedWitness?: string;
        beforeWrite?: (uri: string) => Promise<void>;
    } = {},
): Promise<TDownloadsSaveOutcome> {
    const channel = window.EvbDocumentOutput;
    if (!channel) {
        throw new Error('Binary document transfer is unavailable in this WebView');
    }
    options.signal?.throwIfAborted();
    const begun = await evbShell.beginDocument({
        name,
        mime,
        purpose: 'save-downloads',
        size,
        ...(options.targetUri ? { targetUri: options.targetUri } : {}),
        ...(options.expectedWitness ? { expectedWitness: options.expectedWitness } : {}),
    });
    if (begun.conflict) {
        return { status: 'conflict' };
    }
    if (!begun.id || !begun.uri) {
        throw new Error('Cannot save document to Downloads');
    }
    const { id, uri } = begun;
    try {
        options.signal?.throwIfAborted();
        await options.beforeWrite?.(uri);
        let sequence = 0;
        let sent = 0;
        for await (const bytes of chunks) {
            options.signal?.throwIfAborted();
            sent += bytes.byteLength;
            if (bytes.byteLength > MAX_CHUNK || sent > size) {
                throw new RangeError('Invalid document chunk');
            }
            await writeFrame(channel, id, sequence++, bytes, options.signal);
        }
        if (sent !== size) {
            throw new RangeError('Incomplete document');
        }
        options.signal?.throwIfAborted();
        const { ok, savedUri, savedName, replaced } = await evbShell.finishDocument({ id, abort: false });
        if (!ok) {
            throw new Error('The document copy could not be verified');
        }
        return { status: 'saved', uri: savedUri ?? uri, name: savedName ?? name, replaced: replaced === true };
    } catch (error) {
        await evbShell.finishDocument({ id, abort: true }).catch(() => undefined);
        throw error;
    }
}

export async function sendDocument(
    purpose: 'save' | 'print' | 'share' | 'engine' | 'ocr-model',
    name: string,
    mime: string,
    size: number,
    chunks: AsyncIterable<ArrayBuffer>,
    signal?: AbortSignal,
    beforeWrite?: () => Promise<void>,
    receipt?: (file: Awaited<ReturnType<typeof evbShell.finishDocument>>['file']) => void,
) {
    const channel = window.EvbDocumentOutput;
    if (!channel) {
        throw new Error('Binary document transfer is unavailable in this WebView');
    }
    signal?.throwIfAborted();
    const { id } = await evbShell.beginDocument({ name, mime, purpose, size });
    if (!id) {
        throw new DOMException('Save a copy cancelled', 'AbortError');
    }
    try {
        signal?.throwIfAborted();
        // A cancelled system picker did not publish or stage anything. Only
        // after it returns a fresh target do we record the pending witness.
        await beforeWrite?.();
        let sequence = 0;
        let sent = 0;
        for await (const bytes of chunks) {
            signal?.throwIfAborted();
            sent += bytes.byteLength;
            if (bytes.byteLength > MAX_CHUNK || sent > size) {
                throw new RangeError('Invalid document chunk');
            }
            await writeFrame(channel, id, sequence++, bytes, signal);
        }
        if (sent !== size) {
            throw new RangeError('Incomplete document');
        }
        signal?.throwIfAborted();
        const { ok, file } = await evbShell.finishDocument({ id, abort: false, ...(receipt ? { returnFile: true } : {}) });
        if (!ok) {
            throw new Error('The document copy could not be verified');
        }
        receipt?.(file);
        return id;
    } catch (error) {
        await evbShell.finishDocument({ id, abort: true }).catch(() => undefined);
        throw error;
    }
}
