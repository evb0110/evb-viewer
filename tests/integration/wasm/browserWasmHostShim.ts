import { closeSync, constants, fstatSync, fsyncSync, ftruncateSync, openSync, readSync, writeSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { vi } from 'vitest';

export const BROWSER_WASM_ORIGIN = 'https://wasm-parity.test';

/** The Node equivalent of a file-backed Blob with synchronous range reads in a worker. */
export class SyncBlob extends Blob {
    public readonly rangeBytes: Uint8Array;

    public constructor(rangeBytes: Uint8Array) {
        super();
        this.rangeBytes = rangeBytes;
    }

    public override get size() {
        return this.rangeBytes.length;
    }

    public override slice(start?: number, end?: number) {
        return new SyncBlob(this.rangeBytes.subarray(start, end));
    }
}

type TWorkerListener = (event: { data: unknown; ports: MessagePort[] }) => void;

// Only the browser platform primitives are supplied here. The PageOps and qpdf
// adapters, mounts, worker request parsers and WASM loader are the production modules.
export function installBrowserWasmHostShim(root: () => string, allowedArtifacts: readonly string[]) {
    let listener: TWorkerListener | undefined;
    let receive: ((reply: unknown) => void) | undefined;
    let nextId = 0;
    vi.stubGlobal('self', {
        location: { href: BROWSER_WASM_ORIGIN },
        addEventListener(type: string, callback: TWorkerListener) {
            if (type === 'message') {
                listener = callback;
            }
        },
        postMessage(reply: unknown) {
            // Workers can also post compiled-module notices and request progress.
            if (
                typeof reply === 'object' &&
                reply !== null &&
                Reflect.get(reply, 'id') === nextId &&
                typeof Reflect.get(reply, 'ok') === 'boolean'
            ) {
                receive?.(reply);
            }
        },
    });
    vi.stubGlobal('fetch', async (url: string) => {
        const { pathname } = new URL(url);
        if (!allowedArtifacts.includes(pathname)) {
            throw new Error(`Unexpected WASM URL ${url}`);
        }
        return new Response(await readFile(`public${pathname}`), { headers: { 'content-type': 'application/wasm' } });
    });
    vi.stubGlobal(
        'FileReaderSync',
        class {
            public readAsArrayBuffer(blob: SyncBlob) {
                return Uint8Array.from(blob.rangeBytes).buffer;
            }
        },
    );
    const openHandles = new Set<number>();
    vi.stubGlobal('navigator', {
        storage: {
            async getDirectory() {
                return {
                    async getFileHandle(name: string) {
                        return {
                            async createSyncAccessHandle() {
                                const path = join(root(), name);
                                const fd = openSync(path, constants.O_CREAT | constants.O_RDWR, 0o600);
                                openHandles.add(fd);
                                return {
                                    getSize: () => fstatSync(fd).size,
                                    read: (into: Uint8Array, { at }: { at: number }) => readSync(fd, into, 0, into.length, at),
                                    write: (bytes: Uint8Array, { at }: { at: number }) => writeSync(fd, bytes, 0, bytes.length, at),
                                    truncate: (length: number) => ftruncateSync(fd, length),
                                    flush: () => fsyncSync(fd),
                                    close() {
                                        closeSync(fd);
                                        openHandles.delete(fd);
                                    },
                                };
                            },
                        };
                    },
                };
            },
        },
    });

    return {
        async worker<TReply>(load: () => Promise<unknown>) {
            listener = undefined;
            await load();
            const handle = listener as TWorkerListener | undefined;
            if (!handle) {
                throw new Error('Expected the production worker message listener');
            }
            return (request: object) =>
                new Promise<TReply>((resolve) => {
                    receive = (reply) => {
                        receive = undefined;
                        resolve(reply as TReply);
                    };
                    handle({ data: { id: ++nextId, ...request }, ports: [] });
                });
        },
        openHandles,
        dispose() {
            vi.unstubAllGlobals();
            for (const fd of openHandles) {
                closeSync(fd);
            }
        },
    };
}
