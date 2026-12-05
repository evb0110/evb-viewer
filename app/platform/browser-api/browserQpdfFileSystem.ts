import {isStorageQuotaError} from '@app/utils/storageQuotaError';

/** The part of the Emscripten module's file system a qpdf command uses (`scripts/build-qpdf-wasm.sh`). */
export interface IQpdfFsNode {
    id: number;
    mode: number;
    node_ops: object;
    stream_ops: object;
}

export interface IQpdfFileStream {
    path: string;
    position: number;
}

export interface IQpdfFileSystem {
    mkdirTree(path: string): void;
    writeFile(path: string, data: Uint8Array, options?: {canOwn: boolean}): void;
    readFile(path: string): Uint8Array;
    write(stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, position?: number, canOwn?: boolean): number;
    symlink(target: string, path: string): void;
    createNode(parent: IQpdfFsNode | null, name: string, mode: number, rdev: number): IQpdfFsNode;
    mount(type: {mount(): IQpdfFsNode}, options: object, mountpoint: string): void;
    unmount(mountpoint: string): void;
    ErrnoError: new (errno: number) => Error;
}

/** The calls the output mount makes on an origin private file system `FileSystemSyncAccessHandle`. */
export interface IQpdfSyncAccessHandle {
    read(buffer: Uint8Array, options: {at: number}): number;
    write(buffer: Uint8Array, options: {at: number}): number;
    truncate(size: number): void;
    flush(): void;
    close(): void;
}

export const S_IFDIR = 0o040000;
export const S_IFREG = 0o100000;
export const ERRNO_EPERM = 63;
export const ERRNO_ENOENT = 44;
export const ERRNO_EINVAL = 28;
const ERRNO_EIO = 29;
const ERRNO_ENOSPC = 51;

/**
 * The Emscripten loader narrows `_fd_seek`'s 64-bit offset to a number (`bigintToI53Checked`), but a stream
 * operation may still see a bigint; either way a position past 2^53 or below zero is invalid.
 */
export function toQpdfFilePosition(fs: IQpdfFileSystem, value: number | bigint) {
    const position = Number(value);
    if (!Number.isSafeInteger(position) || position < 0) {
        throw new fs.ErrnoError(ERRNO_EINVAL);
    }
    return position;
}

/**
 * Mounts the store file behind `handle` at `mountpoint` as the one writable file `name`, the browser's
 * counterpart of desktop's staged host output (`@node-runtime/qpdfWasmRunner`): qpdf writes, seeks and reads
 * it by position, so the output never grows the engine's memory file system, and its size is bounded only by
 * the store. The mount owns `handle` from here: it starts the file empty, and `commit` or `discard` closes it.
 * A full store (`QuotaExceededError`, or a short write) fails qpdf's write with `ENOSPC` and is kept as
 * `storageError` so the command can report it as such rather than as qpdf's own failure.
 */
export function mountQpdfFileOutput(fs: IQpdfFileSystem, handle: IQpdfSyncAccessHandle, mountpoint: string, name: string) {
    let size = 0;
    let closed = false;
    let storageError: unknown = null;
    let ioError: unknown = null;
    const refuse = (errno: number) => () => {
        throw new fs.ErrnoError(errno);
    };
    // A store refusal or I/O failure is remembered so commit never publishes a partial file.
    const storeCall = <T>(call: () => T) => {
        try {
            return call();
        } catch (error) {
            if (isStorageQuotaError(error)) {
                storageError ??= error;
                throw new fs.ErrnoError(ERRNO_ENOSPC);
            }
            ioError ??= error;
            throw new fs.ErrnoError(ERRNO_EIO);
        }
    };
    const nodes = new Map<string, IQpdfFsNode>();
    const node_ops = {
        getattr(node: IQpdfFsNode) {
            const nodeSize = node.mode & S_IFREG ? size : 4096;
            return {
                dev: 2,
                ino: node.id,
                mode: node.mode,
                nlink: 1,
                uid: 0,
                gid: 0,
                rdev: 0,
                size: nodeSize,
                atime: new Date(0),
                mtime: new Date(0),
                ctime: new Date(0),
                atimeMs: 0,
                mtimeMs: 0,
                ctimeMs: 0,
                blksize: 4096,
                blocks: Math.ceil(nodeSize / 4096),
            };
        },
        // `open` with `O_TRUNC` and `ftruncate` arrive here; mode and time changes have nothing to keep.
        setattr(_node: IQpdfFsNode, attr: {size?: number | bigint}) {
            if (attr.size === undefined) {
                return;
            }
            const next = toQpdfFilePosition(fs, attr.size);
            storeCall(() => handle.truncate(next));
            size = next;
        },
        lookup(_parent: IQpdfFsNode, lookupName: string) {
            const node = nodes.get(lookupName);
            if (!node) {
                throw new fs.ErrnoError(ERRNO_ENOENT);
            }
            return node;
        },
        mknod: refuse(ERRNO_EPERM),
        rename: refuse(ERRNO_EPERM),
        unlink: refuse(ERRNO_EPERM),
        rmdir: refuse(ERRNO_EPERM),
        symlink: refuse(ERRNO_EPERM),
        readdir: () => ['.', '..', ...nodes.keys()],
    };
    const stream_ops = {
        read(_stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, rawPosition: number | bigint) {
            const at = toQpdfFilePosition(fs, rawPosition);
            if (length <= 0 || at >= size) {
                return 0;
            }
            const view = buffer.subarray(offset, offset + Math.min(length, size - at));
            return storeCall(() => handle.read(view, {at}));
        },
        write(_stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, rawPosition: number | bigint) {
            const at = toQpdfFilePosition(fs, rawPosition);
            if (length <= 0) {
                return 0;
            }
            const written = storeCall(() => handle.write(buffer.subarray(offset, offset + length), {at}));
            size = Math.max(size, at + written);
            // Firefox reports a full store by storing fewer bytes than asked.
            if (written !== length) {
                storageError ??= new DOMException(
                    `Stored ${written} of ${length} bytes: the browser's storage is full`,
                    'QuotaExceededError',
                );
                throw new fs.ErrnoError(ERRNO_ENOSPC);
            }
            return written;
        },
        llseek(stream: IQpdfFileStream, rawOffset: number | bigint, whence: number) {
            const base = whence === 1 ? stream.position : whence === 2 ? size : 0;
            const position = base + Number(rawOffset);
            if (!Number.isSafeInteger(position) || position < 0) {
                throw new fs.ErrnoError(ERRNO_EINVAL);
            }
            return position;
        },
    };
    const empty = () => {
        size = 0;
        try {
            handle.truncate(0);
            handle.flush();
        } catch {
            // The handle closes next either way; the file is the caller's scratch.
        }
    };
    const finish = (keep: boolean) => {
        if (closed) {
            return;
        }
        closed = true;
        try {
            fs.unmount(mountpoint);
        } catch {
            // The instance is discarded with its mounts.
        }
        try {
            if (keep) {
                handle.flush();
            } else {
                empty();
            }
        } catch (error) {
            empty();
            throw error;
        } finally {
            handle.close();
        }
    };
    try {
        // The store file may hold a stopped run's bytes; this run writes it from its start.
        handle.truncate(0);
        fs.mkdirTree(mountpoint);
        fs.mount(
            {
                mount() {
                    const root = Object.assign(fs.createNode(null, '/', S_IFDIR | 0o755, 0), {node_ops, stream_ops: {}});
                    nodes.set(name, Object.assign(fs.createNode(root, name, S_IFREG | 0o644, 0), {node_ops, stream_ops}));
                    return root;
                },
            },
            {},
            mountpoint,
        );
    } catch (error) {
        closed = true;
        handle.close();
        throw error;
    }
    return {
        /** The store refusal that failed a write, if one did. */
        storageError: () => storageError,
        /** Flushes and closes the file, which now holds the output, and returns its length; a prior I/O failure or failed flush empties it. */
        commit() {
            if (ioError !== null) {
                finish(false);
                throw ioError;
            }
            finish(true);
            return size;
        },
        /** Empties and closes the file, so no partial output remains; does nothing after `commit`. */
        discard() {
            try {
                finish(false);
            } catch {
                // Closing failed; the browser releases the handle with the worker.
            }
        },
    };
}
