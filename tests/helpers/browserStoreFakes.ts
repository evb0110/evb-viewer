import { vi } from 'vitest';

/**
 * A seekable `FileSystemSyncAccessHandle` over sparse chunks, so a test can write past 4 GiB without holding it.
 * `quota` bounds the file: past it a write throws `QuotaExceededError`, or with `shortWrites` stores fewer bytes.
 */
export class SparseSyncAccessHandle {
    public chunks: { at: number; bytes: Uint8Array }[] = [];
    public size = 0;
    public closed = false;
    public flushes = 0;
    public writes = 0;
    public quota = Number.POSITIVE_INFINITY;
    public shortWrites = false;
    public failFlush = false;
    public failClose = false;
    public failWrite: Error | null = null;

    private assertOpen() {
        if (this.closed) {
            throw new DOMException('The handle is closed', 'InvalidStateError');
        }
    }

    public read(view: Uint8Array, { at }: { at: number }) {
        this.assertOpen();
        const count = Math.max(0, Math.min(view.byteLength, this.size - at));
        view.fill(0, 0, count);
        for (const chunk of this.chunks) {
            const from = Math.max(at, chunk.at);
            const to = Math.min(at + count, chunk.at + chunk.bytes.byteLength);
            if (from < to) {
                view.set(chunk.bytes.subarray(from - chunk.at, to - chunk.at), from - at);
            }
        }
        return count;
    }

    public write(view: Uint8Array, { at }: { at: number }) {
        this.assertOpen();
        this.writes += 1;
        if (this.failWrite) {
            throw this.failWrite;
        }
        let length = view.byteLength;
        if (at + length > this.quota) {
            if (!this.shortWrites) {
                throw new DOMException("The browser's storage is full", 'QuotaExceededError');
            }
            length = Math.max(0, this.quota - at);
        }
        this.chunks.push({ at, bytes: view.slice(0, length) });
        this.size = Math.max(this.size, at + length);
        return length;
    }

    public truncate(size: number) {
        this.assertOpen();
        if (size > this.quota) {
            throw new DOMException("The browser's storage is full", 'QuotaExceededError');
        }
        this.chunks = this.chunks
            .filter((chunk) => chunk.at < size)
            .map((chunk) => ({ at: chunk.at, bytes: chunk.bytes.subarray(0, size - chunk.at) }));
        this.size = size;
    }

    public getSize() {
        this.assertOpen();
        return this.size;
    }

    public flush() {
        this.assertOpen();
        if (this.failFlush) {
            throw new DOMException("The browser's storage is full", 'QuotaExceededError');
        }
        this.flushes += 1;
    }

    public close() {
        if (this.failClose) {
            this.failClose = false;
            throw new Error('OPFS close failed');
        }
        this.closed = true;
    }

    /** `length` bytes at `at`, read even after the handle closed. */
    public bytesAt(at: number, length: number) {
        const bytes = new Uint8Array(Math.max(0, Math.min(length, this.size - at)));
        const open = this.closed;
        this.closed = false;
        this.read(bytes, { at });
        this.closed = open;
        return bytes;
    }

    /** The whole file, for files small enough to hold. */
    public content() {
        return this.bytesAt(0, this.size);
    }
}

/** A Blob whose slices a test reads synchronously, as `FileReaderSync` reads a Blob in a worker; Node has none. */
export class SyncReadableBlob extends Blob {
    public readonly content: Uint8Array;

    public constructor(content: Uint8Array) {
        super([content as BlobPart]);
        this.content = content;
    }

    public read() {
        return this.content.slice();
    }

    public override slice(start = 0, end = this.size) {
        return new SyncReadableBlob(this.content.subarray(start, end));
    }
}

/** A sparse Blob: `size` bytes, zeros except `segments`, read by slice without ever being held whole. */
export class SparseBlob extends Blob {
    private readonly totalSize: number;
    private readonly segments: readonly { at: number; bytes: Uint8Array }[];
    private readonly from: number;

    public constructor(totalSize: number, segments: readonly { at: number; bytes: Uint8Array }[], from = 0) {
        super([]);
        this.totalSize = totalSize;
        this.segments = segments;
        this.from = from;
    }

    public override get size() {
        return this.totalSize - this.from;
    }

    public read() {
        const bytes = new Uint8Array(this.size);
        for (const segment of this.segments) {
            const start = Math.max(segment.at, this.from);
            const end = Math.min(segment.at + segment.bytes.byteLength, this.totalSize);
            if (start < end) {
                bytes.set(segment.bytes.subarray(start - segment.at, end - segment.at), start - this.from);
            }
        }
        return bytes;
    }

    public override slice(start = 0, end = this.size) {
        const from = this.from + start;
        const to = Math.min(this.from + end, this.totalSize);
        return new SparseBlob(to, this.segments, from);
    }
}

/** A worker's `FileReaderSync` over the Blobs above; a Blob of another kind is a test bug. */
export function stubFileReaderSync() {
    vi.stubGlobal(
        'FileReaderSync',
        class {
            public readAsArrayBuffer(blob: Blob) {
                if (!('read' in blob) || typeof blob.read !== 'function') {
                    throw new TypeError('The engine read a Blob it was not given');
                }
                return (blob.read as () => Uint8Array)().buffer;
            }
        },
    );
}

export interface IStoreFile {
    handle: SparseSyncAccessHandle;
    locked: boolean;
}

/**
 * The origin private file system behind `navigator.storage`: one `scratch` directory of store files, each of which
 * one `FileSystemSyncAccessHandle` at a time may hold, as the browser locks it.
 */
export function stubOriginPrivateFileSystem(options: { withoutSyncAccess?: boolean } = {}) {
    const files = new Map<string, IStoreFile>();
    const fileHandle = (name: string, create: boolean) => {
        let file = files.get(name);
        if (!file) {
            if (!create) {
                throw new DOMException(name, 'NotFoundError');
            }
            file = { handle: new SparseSyncAccessHandle(), locked: false };
            files.set(name, file);
        }
        const entry = file;
        return {
            kind: 'file',
            ...(options.withoutSyncAccess
                ? {}
                : {
                      async createSyncAccessHandle() {
                          if (entry.locked) {
                              throw new DOMException('Another handle holds the file', 'NoModificationAllowedError');
                          }
                          entry.locked = true;
                          entry.handle.closed = false;
                          const close = entry.handle.close.bind(entry.handle);
                          entry.handle.close = () => {
                              close();
                              entry.locked = false;
                          };
                          return entry.handle;
                      },
                  }),
            async getFile() {
                return new File([entry.handle.content() as BlobPart], name);
            },
        };
    };
    const scratch = {
        getFileHandle: async (name: string, handleOptions?: { create?: boolean }) => fileHandle(name, handleOptions?.create ?? false),
    };
    vi.stubGlobal('navigator', {
        storage: {
            getDirectory: async () => ({
                getDirectoryHandle: async (name: string) => {
                    if (name !== 'scratch') {
                        throw new DOMException(name, 'NotFoundError');
                    }
                    return scratch;
                },
            }),
        },
    });
    return files;
}
