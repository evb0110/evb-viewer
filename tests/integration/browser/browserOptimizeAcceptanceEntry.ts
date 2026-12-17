import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import {
    cancelBrowserPdfOptimize,
    captureBrowserPdfOptimizeDraftSample,
    inspectBrowserPdfForOptimization,
    prepareBrowserOptimizedPdfCandidate,
    renderBrowserOptimizedPdfPreviewPair,
    saveBrowserOptimizedPdfCandidate,
} from '@app/platform/browser-api/optimizeBrowserPdfAsCopy';
import { browserDocumentsMenuCapability } from '@app/platform/browser-api/documentsMenuCapability';
import { createRequestId } from '@contracts/shared';

const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] as const;

function isPngBytes(bytes: Uint8Array) {
    return bytes.byteLength >= PNG_MAGIC.length && PNG_MAGIC.every((byte, index) => bytes[index] === byte);
}

/** A PDF the fixture worker writes into the origin private file system; zeros are holes it never writes. */
export interface IOptimizeFixtureLayout {
    /** Zeros between the header and the first object, which a rewrite drops. */
    gapBytes: number;
    /** The page's one content stream: zeros past 2 GiB make a single stream wasm32 cannot hold. */
    contentBytes: number;
    /** Catalog-referenced `/JPXDecode` streams of zeros, copied verbatim by the structural rewrite. */
    jpxStreams: number;
    jpxStreamBytes: number;
}

/** Runs in a dedicated worker: writes the fixture through a sync access handle, holes left by truncation. */
function writeOptimizeFixture() {
    self.onmessage = async (event: MessageEvent<{ name: string; layout: IOptimizeFixtureLayout }>) => {
        const { name, layout } = event.data;
        const encoder = new TextEncoder();
        const parts: Array<{ at: number; bytes: Uint8Array }> = [];
        let position = 0;
        const put = (text: string) => {
            const bytes = encoder.encode(text);
            parts.push({ at: position, bytes });
            position += bytes.byteLength;
        };
        const offsets: number[] = [];
        const object = (id: number, text: string) => {
            offsets[id] = position;
            put(`${id} 0 obj\n${text}\nendobj\n`);
        };
        const streamObject = (id: number, dict: string, length: number) => {
            offsets[id] = position;
            put(`${id} 0 obj\n<< ${dict} /Length ${length} >>\nstream\n`);
            position += length;
            put('\nendstream\nendobj\n');
        };
        put('%PDF-1.7\n%âãÏÓ\n');
        position += layout.gapBytes;
        put('\n');
        const jpxIds = Array.from({ length: layout.jpxStreams }, (_, index) => 5 + index);
        object(1, `<< /Type /Catalog /Pages 2 0 R /EvbData [${jpxIds.map((id) => `${id} 0 R`).join(' ')}] >>`);
        object(2, '<< /Type /Pages /Kids [3 0 R] /Count 1 >>');
        object(3, '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>');
        if (layout.contentBytes > 0) {
            streamObject(4, '', layout.contentBytes);
        } else {
            offsets[4] = position;
            put('4 0 obj\n<< /Length 3 >>\nstream\nq Q\nendstream\nendobj\n');
        }
        for (const id of jpxIds) {
            streamObject(id, '/Filter /JPXDecode', layout.jpxStreamBytes);
        }
        const xrefAt = position;
        const count = 5 + layout.jpxStreams;
        put(
            `xref\n0 ${count}\n0000000000 65535 f \n${offsets
                .slice(1)
                .map((offset) => `${String(offset).padStart(10, '0')} 00000 n \n`)
                .join('')}trailer\n<< /Size ${count} /Root 1 0 R >>\nstartxref\n${xrefAt}\n%%EOF\n`,
        );
        const file = await (await navigator.storage.getDirectory()).getFileHandle(name, { create: true });
        const handle = await (
            file as FileSystemFileHandle & { createSyncAccessHandle(): Promise<FileSystemSyncAccessHandle> }
        ).createSyncAccessHandle();
        try {
            handle.truncate(0);
            handle.truncate(position);
            for (const part of parts) {
                handle.write(part.bytes, { at: part.at });
            }
            handle.flush();
            self.postMessage(handle.getSize());
        } finally {
            handle.close();
        }
    };
}

async function createFixture(name: string, layout: IOptimizeFixtureLayout) {
    const worker = new Worker(URL.createObjectURL(new Blob([`(${writeOptimizeFixture.toString()})()`], { type: 'text/javascript' })));
    try {
        return await new Promise<number>((resolve, reject) => {
            worker.onmessage = (event) => resolve(event.data as number);
            worker.onerror = (event) => reject(new Error(event.message));
            worker.postMessage({ name, layout });
        });
    } finally {
        worker.terminate();
    }
}

async function opfsFile(name: string) {
    return (await navigator.storage.getDirectory()).getFileHandle(name, { create: true });
}

const WHOLE_READ_BYTES = 64 * 1024 * 1024;
/** Reads of a whole Blob of at least `WHOLE_READ_BYTES` the window made since the last `prepare`. */
const wholeReads: Array<{ method: string; size: number }> = [];
for (const method of ['arrayBuffer', 'bytes', 'text', 'stream'] as const) {
    const original = Blob.prototype[method] as (this: Blob) => unknown;
    Object.defineProperty(Blob.prototype, method, {
        configurable: true,
        writable: true,
        value(this: Blob) {
            if (this.size >= WHOLE_READ_BYTES) {
                wholeReads.push({ method, size: this.size });
            }
            return original.call(this);
        },
    });
}

const phases: string[] = [];
const phaseTimes: string[] = [];
let phaseOrigin = 0;
browserDocumentsMenuCapability.onPdfOptimizeProgress((progress) => {
    if (phases.at(-1) !== progress.phase) {
        phases.push(progress.phase);
        phaseTimes.push(`${progress.phase}@${Math.round(performance.now() - phaseOrigin)}ms`);
    }
});

function serializeError(error: unknown) {
    return error instanceof Error
        ? { name: error.name, message: error.message, code: (error as { code?: unknown }).code ?? null }
        : { name: 'Error', message: String(error), code: null };
}

const scenarios = {
    createFixture,
    /** A working copy of the OPFS file `name`, opened through its handle as a picked file is: no copy is made. */
    async open(name: string) {
        const handle = await opfsFile(name);
        const source = await browserDocumentStore.registerFile(await handle.getFile(), { saveHandle: handle });
        return browserDocumentStore.cloneAsWorkingCopy(source);
    },
    /** The store's document directories, by name: what every run must leave as it found. */
    async storeDocuments() {
        const root = await navigator.storage.getDirectory();
        let documents: FileSystemDirectoryHandle;
        try {
            documents = await root.getDirectoryHandle('documents');
        } catch {
            return [];
        }
        const names: string[] = [];
        for await (const name of (documents as unknown as { keys(): AsyncIterable<string> }).keys()) {
            names.push(name);
        }
        return names.sort();
    },
    async estimate() {
        return navigator.storage.estimate();
    },
    /**
     * Prepares an Optimize candidate of `ref`. `cancelOn` cancels the run `cancelAfterMs` after it reaches that phase. Returns the
     * result or its error, the phases it went through, its time and every whole read of a large Blob.
     */
    async prepare(ref: string, preset: 'lossless' | 'balancedScanned', cancelOn?: string, cancelAfterMs = 0) {
        wholeReads.length = 0;
        phases.length = 0;
        phaseTimes.length = 0;
        phaseOrigin = performance.now();
        const requestId = createRequestId('optimize-acceptance');
        const started = performance.now();
        let canceled = false;
        const watch = cancelOn
            ? setInterval(() => {
                  if (!canceled && phases.includes(cancelOn)) {
                      canceled = true;
                      setTimeout(() => cancelBrowserPdfOptimize(requestId), cancelAfterMs);
                  }
              }, 5)
            : null;
        try {
            const result = await prepareBrowserOptimizedPdfCandidate(ref as never, { preset }, requestId);
            return {
                result,
                phases: [...phases],
                phaseTimes: [...phaseTimes],
                ms: Math.round(performance.now() - started),
                wholeReads: [...wholeReads],
            };
        } catch (error) {
            return {
                error: serializeError(error),
                phases: [...phases],
                ms: Math.round(performance.now() - started),
                wholeReads: [...wholeReads],
            };
        } finally {
            if (watch) {
                clearInterval(watch);
            }
        }
    },
    async inspect(ref: string) {
        wholeReads.length = 0;
        const inspection = await inspectBrowserPdfForOptimization(ref as never);
        return { inspection, wholeReads: [...wholeReads] };
    },
    async captureDraft(ref: string, pageNumber: number) {
        wholeReads.length = 0;
        const { token } = await browserDocumentStore.readableRevision(ref as never);
        const sample = await captureBrowserPdfOptimizeDraftSample(ref as never, pageNumber, token as never, new AbortController().signal);
        return {
            sample: sample
                ? {
                      pageNumber: sample.pageNumber,
                      width: sample.width,
                      height: sample.height,
                      bytes: sample.png.byteLength,
                      isPng: isPngBytes(sample.png),
                  }
                : null,
            wholeReads: [...wholeReads],
        };
    },
    async previewPair(ref: string, candidateId: string, pageNumber: number) {
        wholeReads.length = 0;
        const pair = await renderBrowserOptimizedPdfPreviewPair(ref as never, candidateId, pageNumber);
        return {
            pair: pair
                ? {
                      pageNumber: pair.pageNumber,
                      width: pair.width,
                      height: pair.height,
                      originalBytes: pair.originalPng.byteLength,
                      optimizedBytes: pair.optimizedPng.byteLength,
                      originalIsPng: isPngBytes(pair.originalPng),
                      optimizedIsPng: isPngBytes(pair.optimizedPng),
                  }
                : null,
            wholeReads: [...wholeReads],
        };
    },
    /** Saves a ready candidate as a copy into the OPFS file `name`, as Save Copy does into a picked file. */
    async save(ref: string, candidateId: string, name: string) {
        wholeReads.length = 0;
        const started = performance.now();
        try {
            const result = await saveBrowserOptimizedPdfCandidate(ref as never, candidateId, undefined, {
                canceled: false,
                fileName: name,
                handle: await opfsFile(name),
            });
            return {
                result,
                size: (await (await opfsFile(name)).getFile()).size,
                ms: Math.round(performance.now() - started),
                wholeReads: [...wholeReads],
            };
        } catch (error) {
            return { error: serializeError(error), wholeReads: [...wholeReads] };
        }
    },
    /** Starts a download of the OPFS file `name`, for readers outside the browser. */
    async download(name: string) {
        const link = document.createElement('a');
        link.href = URL.createObjectURL(await (await opfsFile(name)).getFile());
        link.download = name;
        link.click();
    },
    async removeFile(name: string) {
        await (await navigator.storage.getDirectory()).removeEntry(name).catch(() => undefined);
    },
    async remove(ref: string) {
        await browserDocumentStore.remove(ref);
    },
};
Reflect.set(globalThis, '__evbOptimize', scenarios);
