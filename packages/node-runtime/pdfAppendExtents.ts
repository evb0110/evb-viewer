import { createHash } from 'node:crypto';
import { isErrnoException } from '@contracts/runtimeGuards';
import { lstat, open, type FileHandle } from 'node:fs/promises';
import {
    closeSync,
    constants as fsConstants,
    fstatSync,
    fsyncSync,
    lstatSync,
    openSync,
    readSync,
    unlinkSync,
    writeSync,
    type BigIntStats,
} from 'node:fs';

/**
 * Desktop Optimize's append extents: a logical PDF held as a read-only base
 * file followed by sealed append-only tails, so an incremental pass on storage
 * without reflinks writes only its revision instead of a copy of the prefix.
 * This module owns the manifest, its witnesses, the checked range reader over
 * the joins and the writable tail of one pass.
 */

const MIB = 1024 * 1024;
export const APPEND_EXTENT_MAX_TAIL_BYTES = 256 * MIB;
export const APPEND_EXTENT_MAX_TAILS = 3;

/** A regular file's identity; bigint stat fields travel as exact decimal strings. */
export interface IExtentWitness {
    dev: string;
    ino: string;
    size: string;
    mtimeNs: string;
    ctimeNs: string;
    sampleSha256: string;
}

export interface IExtentSegment {
    path: string;
    witness: IExtentWitness;
}

/** A base segment followed by up to `APPEND_EXTENT_MAX_TAILS` sealed tails, read as one byte range. */
export interface IAppendExtentManifest {
    segments: readonly IExtentSegment[];
}

/** Physical I/O counters a read or write charges; a `WasmJobCollector` fits. */
export interface IExtentIoCounters {
    physicalReadCalls: number;
    physicalReadBytes: number;
    physicalWriteCalls: number;
    physicalWriteBytes: number;
}

/** A host failure of the extent chain; `code` is the native error code callers already classify. */
export class AppendExtentError extends Error {
    override name = 'AppendExtentError';
    readonly code = 'io';
}

/** A valid write the extent model does not support (before the prefix, a hole, over the cap); the pass replays on the ordinary path. */
export class AppendExtentUnsupportedError extends Error {
    override name = 'AppendExtentUnsupportedError';
}

// Two same-size writes can share ctime even when the filesystem reports nanoseconds.
// Cover small files in full and sample the header, middle and trailer of large PDFs.
// Keep checks independent of PDF size, including sparse multi-GiB inputs.
function sampleRanges(size: number) {
    const bytes = 64 * 1024;
    if (size <= 3 * bytes) {
        return [{ position: 0, length: size }];
    }
    return [0, Math.floor((size - bytes) / 2), size - bytes].map((position) => ({ position, length: bytes }));
}

function metadata(st: BigIntStats) {
    return {
        dev: st.dev.toString(),
        ino: st.ino.toString(),
        size: st.size.toString(),
        mtimeNs: st.mtimeNs.toString(),
        ctimeNs: st.ctimeNs.toString(),
    };
}

function sameMetadata(left: ReturnType<typeof metadata>, right: IExtentWitness) {
    return (
        left.dev === right.dev &&
        left.ino === right.ino &&
        left.size === right.size &&
        left.mtimeNs === right.mtimeNs &&
        left.ctimeNs === right.ctimeNs
    );
}

export function sameExtentWitness(left: IExtentWitness, right: IExtentWitness) {
    return sameMetadata(left, right) && left.sampleSha256 === right.sampleSha256;
}

function checkedLength(value: string, label: string): number {
    if (!/^\d{1,16}$/u.test(value) || !Number.isSafeInteger(Number(value))) {
        throw new AppendExtentError(`${label} length is not a safe integer`);
    }
    return Number(value);
}

function checkedRange(position: number, length: number) {
    if (!Number.isSafeInteger(position) || position < 0 || !Number.isSafeInteger(length) || length < 0) {
        throw new AppendExtentError('Append extent range is not a nonnegative safe integer');
    }
    if (!Number.isSafeInteger(position + length)) {
        throw new AppendExtentError('Append extent range ends past the safe integer limit');
    }
}

const READ_FLAGS = fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0) | (fsConstants.O_NONBLOCK ?? 0);

function requireRegularFile(st: BigIntStats, path: string) {
    if (!st.isFile()) {
        throw new AppendExtentError(`Append extent is not a regular file: ${path}`);
    }
    return checkedLength(st.size.toString(), path);
}

function readDescriptorWitness(fd: number, st: BigIntStats, path: string) {
    const hash = createHash('sha256');
    for (const { position, length } of sampleRanges(requireRegularFile(st, path))) {
        const bytes = Buffer.allocUnsafe(length);
        readFully(fd, bytes, 0, length, position, null);
        hash.update(bytes);
    }
    return { ...metadata(st), sampleSha256: hash.digest('hex') };
}

function assertMetadata(path: string, actual: BigIntStats, expected: IExtentWitness, label: string) {
    if (!actual.isFile() || !sameMetadata(metadata(actual), expected)) {
        throw new AppendExtentError(`${label} changed on disk while Optimize was running: ${path}`);
    }
}

export function readExtentWitness(path: string): IExtentWitness {
    const fd = openSync(path, READ_FLAGS);
    try {
        const witness = readDescriptorWitness(fd, fstatSync(fd, { bigint: true }), path);
        assertMetadata(path, lstatSync(path, { bigint: true }), witness, 'Optimize extent');
        return witness;
    } finally {
        closeSync(fd);
    }
}

/** Main-process counterpart. Keep file reads off the Electron event loop. */
export async function readExtentWitnessAsync(path: string, handle?: FileHandle): Promise<IExtentWitness> {
    const file = handle ?? (await open(path, READ_FLAGS));
    try {
        const st = await file.stat({ bigint: true });
        const hash = createHash('sha256');
        for (const { position, length } of sampleRanges(requireRegularFile(st, path))) {
            const bytes = Buffer.allocUnsafe(length);
            let done = 0;
            while (done < length) {
                const { bytesRead } = await file.read(bytes, done, length - done, position + done);
                if (!bytesRead) {
                    throw new AppendExtentError(`Optimize extent ended early: ${path}`);
                }
                done += bytesRead;
            }
            hash.update(bytes);
        }
        const witness = { ...metadata(st), sampleSha256: hash.digest('hex') };
        assertMetadata(path, await lstat(path, { bigint: true }), witness, 'Optimize extent');
        return witness;
    } finally {
        if (!handle) {
            await file.close();
        }
    }
}

function assertWitness(fd: number, path: string, expected: IExtentWitness, label: string) {
    const st = fstatSync(fd, { bigint: true });
    assertMetadata(path, st, expected, label);
    if (!sameExtentWitness(readDescriptorWitness(fd, st, path), expected)) {
        throw new AppendExtentError(`${label} changed on disk while Optimize was running: ${path}`);
    }
    assertMetadata(path, lstatSync(path, { bigint: true }), expected, label);
}

/** Opens `path` read-only without following a symlink and checks both the pathname and the descriptor against `expected`. */
export function openWitnessedFile(path: string, expected: IExtentWitness, label: string): number {
    let fd: number;
    try {
        fd = openSync(path, READ_FLAGS);
    } catch (error) {
        throw new AppendExtentError(`Failed to open ${label}: ${path}`, { cause: error });
    }
    try {
        assertWitness(fd, path, expected, label);
        return fd;
    } catch (error) {
        closeSync(fd);
        throw error;
    }
}

function readFully(fd: number, target: Uint8Array, offset: number, length: number, position: number, counters: IExtentIoCounters | null) {
    let done = 0;
    while (done < length) {
        if (counters) {
            counters.physicalReadCalls += 1;
        }
        const read = readSync(fd, target, offset + done, length - done, position + done);
        if (counters) {
            counters.physicalReadBytes += read;
        }
        if (read <= 0) {
            throw new AppendExtentError('Append extent component ended before its witnessed length');
        }
        done += read;
    }
}

interface IOpenedSegment {
    path: string;
    fd: number;
    start: number;
    length: number;
    witness: IExtentWitness;
    label: string;
}

/** The read-only logical file a manifest names. */
export interface IAppendExtentChain {
    readonly length: number;
    readonly segmentCount: number;
    readonly basePath: string;
    /** The base segment's descriptor; it lives as long as the chain. */
    readonly baseFd: number;
    /** Where reads charge their physical I/O; the host attaches its request telemetry. */
    counters: IExtentIoCounters | null;
    /** Reads up to `length` bytes at logical `position` across every join, clamped at the logical end; a component that ends early throws. */
    read(target: Uint8Array, offset: number, length: number, position: number): number;
    /** Every segment's pathname and descriptor still match its witness. */
    assertUnchanged(): void;
    close(): void;
}

/**
 * Opens every segment of `manifest` read-only, checked against its witness by
 * pathname and descriptor. Tails must be single-link files distinct from each
 * other and from the base.
 */
export function openAppendExtentChain(manifest: IAppendExtentManifest): IAppendExtentChain {
    const { segments } = manifest;
    if (segments.length === 0 || segments.length > APPEND_EXTENT_MAX_TAILS + 1) {
        throw new AppendExtentError(`An append extent chain holds 1 to ${APPEND_EXTENT_MAX_TAILS + 1} segments`);
    }
    const opened: IOpenedSegment[] = [];
    const identities = new Set<string>();
    let total = 0;
    try {
        for (const [index, segment] of segments.entries()) {
            const label = index === 0 ? 'Optimize input' : `Optimize append extent ${index}`;
            const length = checkedLength(segment.witness.size, label);
            const identity = `${segment.witness.dev}:${segment.witness.ino}`;
            if (identities.has(identity)) {
                throw new AppendExtentError(`${label} aliases another segment: ${segment.path}`);
            }
            identities.add(identity);
            const fd = openWitnessedFile(segment.path, segment.witness, label);
            opened.push({ path: segment.path, fd, start: total, length, witness: segment.witness, label });
            if (index > 0 && fstatSync(fd, { bigint: true }).nlink !== 1n) {
                throw new AppendExtentError(`${label} must have exactly one link: ${segment.path}`);
            }
            total += length;
            if (!Number.isSafeInteger(total)) {
                throw new AppendExtentError('Append extent chain is longer than the safe integer limit');
            }
        }
    } catch (error) {
        for (const segment of opened) {
            try {
                closeSync(segment.fd);
            } catch {
                // Close the remaining descriptors even if a close fails.
            }
        }
        throw error;
    }
    let closed = false;
    const length = total;
    const chain: IAppendExtentChain = {
        length,
        segmentCount: opened.length,
        basePath: opened[0]!.path,
        baseFd: opened[0]!.fd,
        counters: null,
        read(target, offset, wanted, position) {
            checkedRange(position, wanted);
            if (closed) {
                throw new AppendExtentError('Append extent chain is closed');
            }
            const end = Math.min(length, position + wanted);
            let at = position;
            for (const segment of opened) {
                const segmentEnd = segment.start + segment.length;
                if (at >= end) {
                    break;
                }
                if (at >= segmentEnd) {
                    continue;
                }
                const slice = Math.min(end, segmentEnd) - at;
                readFully(segment.fd, target, offset + (at - position), slice, at - segment.start, chain.counters);
                at += slice;
            }
            return Math.max(0, end - position);
        },
        assertUnchanged() {
            for (const segment of opened) {
                assertWitness(segment.fd, segment.path, segment.witness, segment.label);
            }
        },
        close() {
            if (closed) {
                return;
            }
            closed = true;
            for (const segment of opened) {
                try {
                    closeSync(segment.fd);
                } catch {
                    // Read-only descriptor; nothing to flush.
                }
            }
        },
    };
    return chain;
}

/**
 * The writable view of one append pass: bytes below `prefixLen` are source 0,
 * read-only; bytes from it on live in a fresh tail file at `tailPath`, created
 * exclusively on the first positive write. Writes may overwrite the tail or
 * extend it from its end; anything else is unsupported.
 */
export class AppendExtentSink {
    private readonly prefixLen: number;
    private readonly source: Pick<IAppendExtentChain, 'read'>;
    readonly tailPath: string;
    private readonly counters: IExtentIoCounters | null;
    private fd: number | null = null;
    private tailLength = 0;
    private created = false;

    constructor(prefixLen: number, source: Pick<IAppendExtentChain, 'read'>, tailPath: string, counters: IExtentIoCounters | null = null) {
        this.prefixLen = prefixLen;
        this.source = source;
        this.tailPath = tailPath;
        this.counters = counters;
    }

    get length() {
        return this.prefixLen + this.tailLength;
    }

    write(view: Uint8Array, at: number) {
        checkedRange(at, view.byteLength);
        if (view.byteLength === 0) {
            return;
        }
        const tailAt = at - this.prefixLen;
        const tailEnd = tailAt + view.byteLength;
        if (tailAt < 0 || tailAt > this.tailLength) {
            throw new AppendExtentUnsupportedError(tailAt < 0 ? 'write before the append prefix' : 'write past the append tail');
        }
        if (tailEnd > APPEND_EXTENT_MAX_TAIL_BYTES) {
            throw new AppendExtentUnsupportedError('append tail over its size cap');
        }
        const fd = this.open();
        let done = 0;
        while (done < view.byteLength) {
            if (this.counters) {
                this.counters.physicalWriteCalls += 1;
            }
            let written: number;
            try {
                written = writeSync(fd, view, done, view.byteLength - done, tailAt + done);
            } catch (error) {
                throw new AppendExtentError('Append extent write failed', { cause: error });
            }
            if (written <= 0) {
                throw new AppendExtentError('Append extent write made no progress');
            }
            if (this.counters) {
                this.counters.physicalWriteBytes += written;
            }
            done += written;
        }
        this.tailLength = Math.max(this.tailLength, tailEnd);
    }

    /** Fills `target` exactly from logical `at`, reading the prefix and the tail from their descriptors. */
    readExact(target: Uint8Array, at: number) {
        checkedRange(at, target.byteLength);
        if (at + target.byteLength > this.length) {
            throw new AppendExtentError('Append extent read past its end');
        }
        const prefixPart = Math.max(0, Math.min(this.prefixLen, at + target.byteLength) - at);
        if (prefixPart > 0 && this.source.read(target, 0, prefixPart, at) !== prefixPart) {
            throw new AppendExtentError('Append extent prefix ended early');
        }
        const tailPart = target.byteLength - prefixPart;
        if (tailPart > 0) {
            readFully(this.open(), target, prefixPart, tailPart, at + prefixPart - this.prefixLen, this.counters);
        }
    }

    /** Syncs and closes the tail and returns its witness; the exact physical length must match what was written. */
    seal(): IExtentSegment {
        const fd = this.fd;
        if (fd === null || this.tailLength === 0) {
            throw new AppendExtentError('An append extent with no bytes cannot be sealed');
        }
        let st: BigIntStats;
        try {
            fsyncSync(fd);
            st = fstatSync(fd, { bigint: true });
        } catch (error) {
            throw new AppendExtentError('Append extent sync failed', { cause: error });
        }
        if (st.size !== BigInt(this.tailLength) || st.nlink !== 1n) {
            throw new AppendExtentError('Append extent length or link count changed while it was written');
        }
        const witness = readDescriptorWitness(fd, st, this.tailPath);
        this.fd = null;
        try {
            closeSync(fd);
        } catch (error) {
            throw new AppendExtentError('Append extent close failed', { cause: error });
        }
        assertMetadata(this.tailPath, lstatSync(this.tailPath, { bigint: true }), witness, 'Optimize append extent');
        return { path: this.tailPath, witness };
    }

    /** Closes and removes the tail this sink created, and proves its pathname is gone. */
    discard() {
        let closeFailure: unknown;
        if (this.fd !== null) {
            try {
                closeSync(this.fd);
            } catch (error) {
                closeFailure = error;
            }
            this.fd = null;
        }
        if (!this.created) {
            return;
        }
        try {
            unlinkSync(this.tailPath);
        } catch (error) {
            if (!isErrnoException(error) || error.code !== 'ENOENT') {
                throw new AppendExtentError(`Failed to remove an abandoned append extent: ${this.tailPath}`, { cause: error });
            }
        }
        this.created = false;
        if (closeFailure !== undefined) {
            throw new AppendExtentError('Abandoned append extent close failed', { cause: closeFailure });
        }
    }

    private open() {
        if (this.fd === null) {
            if (this.created) {
                throw new AppendExtentError('Append extent tail is already sealed');
            }
            try {
                this.fd = openSync(
                    this.tailPath,
                    fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | (fsConstants.O_NOFOLLOW ?? 0),
                    0o600,
                );
            } catch (error) {
                throw new AppendExtentError(`Failed to create an append extent: ${this.tailPath}`, { cause: error });
            }
            this.created = true;
        }
        return this.fd;
    }
}
