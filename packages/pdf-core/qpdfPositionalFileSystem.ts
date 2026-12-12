/**
 * The positional file system qpdf's Emscripten guest sees on both hosts. A
 * mount exposes host-owned byte ranges as fixed regular files: read-only
 * sources (desktop file descriptors, browser Blobs) and writable stages
 * (desktop staged output, a browser store file). The mount only moves bytes by
 * position and reports guest errno; where the bytes live, how a stage is
 * sealed, published or discarded, and how a store refusal is reported stay
 * with each host's owner.
 */

/** The Emscripten errno values (`scripts/build-qpdf-wasm.sh` links the wasi errno table). */
export const QPDF_FS_ERRNO = {
    EPERM: 63,
    ENOENT: 44,
    EINVAL: 28,
    EIO: 29,
    ENOSPC: 51,
} as const;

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

/** The part of the Emscripten module's file system a mount uses. */
export interface IQpdfEmscriptenFs {
    mkdirTree(path: string): void;
    createNode(parent: IQpdfFsNode | null, name: string, mode: number, rdev: number): IQpdfFsNode;
    mount(type: { mount(): IQpdfFsNode }, options: object, mountpoint: string): void;
    unmount(mountpoint: string): void;
    ErrnoError: new (errno: number) => Error;
}

/** Read-only bytes of a known length, read synchronously by position. */
export interface IWasmRangeSource {
    readonly length: number;
    /**
     * Fills `view` from `at`, which the mount keeps within `length`, and returns the bytes it observed: fewer
     * than asked is an early short read and is reported to the guest as such.
     */
    readAt(view: Uint8Array, at: number): number;
}

/** A positional sink that writes all of `view` at `at` or throws. */
export interface IWasmStagedSink {
    writeAt(view: Uint8Array, at: number): void;
}

/** A writable file: reads back what it holds, writes in full, and truncates or extends to a length. */
export interface IWasmSeekableStage extends IWasmRangeSource, IWasmStagedSink {
    truncate(length: number): void;
}

/** A host failure that names the errno the guest should see; any other thrown error reaches the guest as `EIO`. */
export class QpdfFsHostError extends Error {
    override name = 'QpdfFsHostError';
    readonly errno: number;

    constructor(errno: number, message: string, options?: ErrorOptions) {
        super(message, options);
        this.errno = errno;
    }
}

export type TQpdfMountEntry = { name: string; source: IWasmRangeSource; mtimeMs?: number } | { name: string; stage: IWasmSeekableStage };

export interface IQpdfPositionalMountOptions {
    mountpoint: string;
    entries: readonly TQpdfMountEntry[];
}

export interface IQpdfPositionalMount {
    /** The length the guest sees for a mounted file: its initial length, moved only by successful writes and truncation. */
    lengthOf(name: string): number;
    /** Removes the guest mount; later calls do nothing. The host still owns what backs each entry. */
    unmount(): void;
}

interface IMountedFile {
    node: IQpdfFsNode;
    source: IWasmRangeSource;
    stage: IWasmSeekableStage | null;
    length: number;
    mtimeMs: number;
}

const S_IFDIR = 0o040000;
const S_IFREG = 0o100000;
const SEEK_SET = 0;
const SEEK_CUR = 1;
const SEEK_END = 2;
const MAX_SAFE_BIGINT = BigInt(Number.MAX_SAFE_INTEGER);

/**
 * Mounts `entries` at `mountpoint` as fixed regular files under a read-only directory. A source reads by
 * position and refuses writes; a stage also writes, extends and truncates. Each output is one precreated slot:
 * qpdf's `O_TRUNC` open truncates it, and no name can be created, renamed, linked or removed. Positions are
 * exact past 2 GiB, an unsafe 64-bit offset or result is `EINVAL`, a seek may pass the end without growing the
 * file, and a read at the end returns zero.
 */
export function mountQpdfPositionalFileSystem(fs: IQpdfEmscriptenFs, options: IQpdfPositionalMountOptions): IQpdfPositionalMount {
    const errno = (code: number) => new fs.ErrnoError(code);
    const refuse = (code: number) => () => {
        throw errno(code);
    };
    const toSafeInteger = (value: number | bigint) => {
        if (typeof value === 'bigint') {
            if (value > MAX_SAFE_BIGINT || value < -MAX_SAFE_BIGINT) {
                throw errno(QPDF_FS_ERRNO.EINVAL);
            }
            return Number(value);
        }
        if (!Number.isSafeInteger(value)) {
            throw errno(QPDF_FS_ERRNO.EINVAL);
        }
        return value;
    };
    const toPosition = (value: number | bigint) => {
        const position = toSafeInteger(value);
        if (position < 0) {
            throw errno(QPDF_FS_ERRNO.EINVAL);
        }
        return position;
    };
    const hostCall = <T>(call: () => T): T => {
        try {
            return call();
        } catch (error) {
            throw errno(error instanceof QpdfFsHostError ? error.errno : QPDF_FS_ERRNO.EIO);
        }
    };

    const files = new Map<string, IMountedFile>();
    const fileByNode = new WeakMap<IQpdfFsNode, IMountedFile>();
    const hasStage = options.entries.some((entry) => 'stage' in entry);

    const node_ops = {
        getattr(node: IQpdfFsNode) {
            const file = fileByNode.get(node);
            const size = file ? file.length : 4096;
            const time = file ? file.mtimeMs : 0;
            return {
                dev: 1,
                ino: node.id,
                mode: node.mode,
                nlink: 1,
                uid: 0,
                gid: 0,
                rdev: 0,
                size,
                atime: new Date(time),
                mtime: new Date(time),
                ctime: new Date(time),
                atimeMs: time,
                mtimeMs: time,
                ctimeMs: time,
                blksize: 4096,
                blocks: Math.ceil(size / 4096),
            };
        },
        // `open` with `O_TRUNC` and `ftruncate` arrive here; a stage has no mode or times to keep.
        setattr(node: IQpdfFsNode, attr: { size?: number | bigint }) {
            const file = fileByNode.get(node);
            if (!file?.stage) {
                throw errno(QPDF_FS_ERRNO.EPERM);
            }
            if (attr.size === undefined) {
                return;
            }
            const length = toPosition(attr.size);
            const stage = file.stage;
            hostCall(() => stage.truncate(length));
            file.length = length;
        },
        lookup(_parent: IQpdfFsNode, name: string) {
            const file = files.get(name);
            if (!file) {
                throw errno(QPDF_FS_ERRNO.ENOENT);
            }
            return file.node;
        },
        mknod: refuse(QPDF_FS_ERRNO.EPERM),
        rename: refuse(QPDF_FS_ERRNO.EPERM),
        unlink: refuse(QPDF_FS_ERRNO.EPERM),
        rmdir: refuse(QPDF_FS_ERRNO.EPERM),
        symlink: refuse(QPDF_FS_ERRNO.EPERM),
        readdir: () => ['.', '..', ...files.keys()],
    };

    const createStreamOps = (file: IMountedFile) => ({
        read(_stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, rawPosition: number | bigint) {
            const at = toPosition(rawPosition);
            if (length <= 0 || at >= file.length) {
                return 0;
            }
            const view = buffer.subarray(offset, offset + Math.min(length, file.length - at));
            const observed = hostCall(() => file.source.readAt(view, at));
            if (!Number.isSafeInteger(observed) || observed < 0 || observed > view.byteLength) {
                throw errno(QPDF_FS_ERRNO.EIO);
            }
            return observed;
        },
        write(_stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, rawPosition: number | bigint) {
            const stage = file.stage;
            if (!stage) {
                throw errno(QPDF_FS_ERRNO.EPERM);
            }
            const at = toPosition(rawPosition);
            if (length <= 0) {
                return 0;
            }
            const end = at + length;
            if (!Number.isSafeInteger(end)) {
                throw errno(QPDF_FS_ERRNO.EINVAL);
            }
            hostCall(() => stage.writeAt(buffer.subarray(offset, offset + length), at));
            file.length = Math.max(file.length, end);
            return length;
        },
        llseek(stream: IQpdfFileStream, rawOffset: number | bigint, whence: number) {
            const offset = toSafeInteger(rawOffset);
            let base: number;
            if (whence === SEEK_SET) {
                base = 0;
            } else if (whence === SEEK_CUR) {
                base = stream.position;
            } else if (whence === SEEK_END) {
                base = file.length;
            } else {
                throw errno(QPDF_FS_ERRNO.EINVAL);
            }
            return toPosition(base + offset);
        },
    });

    fs.mkdirTree(options.mountpoint);
    fs.mount(
        {
            mount() {
                const root = Object.assign(fs.createNode(null, '/', S_IFDIR | (hasStage ? 0o755 : 0o555), 0), {
                    node_ops,
                    stream_ops: {},
                });
                for (const entry of options.entries) {
                    const stage = 'stage' in entry ? entry.stage : null;
                    const source = 'stage' in entry ? entry.stage : entry.source;
                    const node = fs.createNode(root, entry.name, S_IFREG | (stage ? 0o644 : 0o444), 0);
                    const file: IMountedFile = {
                        node,
                        source,
                        stage,
                        length: source.length,
                        mtimeMs: 'source' in entry ? (entry.mtimeMs ?? 0) : 0,
                    };
                    Object.assign(node, { node_ops, stream_ops: createStreamOps(file) });
                    fileByNode.set(node, file);
                    files.set(entry.name, file);
                }
                return root;
            },
        },
        {},
        options.mountpoint,
    );

    let mounted = true;
    return {
        lengthOf(name) {
            const file = files.get(name);
            if (!file) {
                throw new RangeError(`No file ${JSON.stringify(name)} is mounted at ${options.mountpoint}`);
            }
            return file.length;
        },
        unmount() {
            if (!mounted) {
                return;
            }
            mounted = false;
            try {
                fs.unmount(options.mountpoint);
            } catch {
                // The instance is discarded with its mounts.
            }
        },
    };
}
