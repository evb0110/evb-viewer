import {loadVerifiedWasmModule} from './verifiedWasmLoader';
import {
    closeSync,
    constants as fsConstants,
    existsSync,
    fsyncSync,
    ftruncateSync,
    openSync,
    readSync,
    renameSync,
    statSync,
    unlinkSync,
    writeSync,
} from 'node:fs';
import {basename, dirname, isAbsolute, join, resolve} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import type {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';
import {buildQpdfCommandArgs, type TQpdfCommand} from '@pdf-core/qpdfCommands';
import {
    mountQpdfPositionalFileSystem,
    QPDF_FS_ERRNO,
    QpdfFsHostError,
    type IQpdfEmscriptenFs,
    type IQpdfPositionalMount,
    type IWasmRangeSource,
    type IWasmSeekableStage,
} from '@pdf-core/qpdfPositionalFileSystem';
import {createTempSiblingPath, PdfPageOpsNativeError, type IPageOpsProcessResult} from '@node-runtime/pdfPageOpsWasmRunner';
import {openAppendExtentChain, type IAppendExtentChain, type IAppendExtentManifest} from '@node-runtime/pdfAppendExtents';

const __dirname = dirname(fileURLToPath(import.meta.url));

export const QPDF_WASM_FILE_NAME = 'evb-qpdf.wasm';
export const QPDF_MJS_FILE_NAME = 'evb-qpdf.mjs';

const DEFAULT_MAX_STDOUT_BYTES = 16 * 1024 * 1024;
const DEFAULT_MAX_STDERR_BYTES = 1 * 1024 * 1024;
const READ_BLOCK_BYTES = 256 * 1024;
const MAX_CACHED_READ_BLOCKS = 8;

const WASM_TOO_LARGE_ERROR_PATTERN =
    /\b(?:cannot enlarge memory|out of memory|abort\(oom\)|std::bad_alloc|bad_alloc|std::length_error|length_error|memory growth|unable to grow)\b/iu;
const QPDF_STREAM_LIMIT_STDERR_PATTERN =
    /error decoding stream data for object \d+ \d+:\s*(?:std::)?(?:basic_string|bad_alloc|length_error|vector)\b/iu;

interface IQpdfEmscriptenModule {
    callMain(args: string[]): number;
    FS: IQpdfEmscriptenFs;
}

export type TQpdfEmscriptenFactory = (options: {
    instantiateWasm: (
        imports: WebAssembly.Imports,
        receive: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
    ) => object;
    thisProgram: string;
    stdout: (byte: number | null) => void;
    stderr: (byte: number | null) => void;
    printErr: (line: string) => void;
}) => Promise<IQpdfEmscriptenModule>;

export interface IVirtualQpdfInput {
    hostPath: string;
    virtualName: string;
    virtualPath: string;
}

export interface IDesktopQpdfInvocation {
    virtualArgs: string[];
    inputs: IVirtualQpdfInput[];
    outputHostPath: string | null;
}

export interface IExecuteDesktopQpdfOptions {
    allowedExitCodes?: readonly number[];
    commandLabel?: string;
    cwd?: string;
    deferPublish?: boolean;
    maxStdoutBytes?: number;
    maxStderrBytes?: number;
    rejectOnStdoutTruncation?: boolean;
    stagedOutputPath?: string;
    /**
     * Optimize's final rewrite: its single input is read in place from this append extent chain, the stage is
     * created exclusively, and a host fault fails the command even when qpdf exits with warnings.
     */
    appendExtentInput?: IAppendExtentManifest;
}

/** The first host fault of a pilot command; the guest sees only an errno, so its exit code cannot clear it. */
interface IHostFaultLatch {
    error: unknown;
}

export interface IDesktopQpdfResult extends IPageOpsProcessResult, IWasmLinearMemorySample {}

export interface IResolveQpdfWasmPathOptions {
    currentDir?: string;
    isPackaged?: boolean;
    resourcesPath?: string;
}

export function isQpdfWasmPath(command: string) {
    return basename(command).toLowerCase() === QPDF_WASM_FILE_NAME;
}

export function resolveDesktopQpdfWasmPath(options: IResolveQpdfWasmPathOptions = {}): string | null {
    const currentDir = options.currentDir ?? __dirname;
    const isPackaged = options.isPackaged ?? currentDir.includes('app.asar');
    if (isPackaged) {
        const resourcesPath = options.resourcesPath ?? (process as NodeJS.Process & {resourcesPath?: string}).resourcesPath;
        const candidates = [
            ...(resourcesPath
                ? [
                      join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', QPDF_WASM_FILE_NAME),
                      join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'wasm', QPDF_WASM_FILE_NAME),
                  ]
                : []),
            join(currentDir, '..', 'nuxt-output', 'public', 'wasm', QPDF_WASM_FILE_NAME),
        ];
        return candidates.find((candidate) => existsSync(candidate)) ?? null;
    }
    const candidates = [
        join(currentDir, '..', 'public', 'wasm', QPDF_WASM_FILE_NAME),
        join(currentDir, '..', '..', 'public', 'wasm', QPDF_WASM_FILE_NAME),
        join(currentDir, '..', '..', '..', 'public', 'wasm', QPDF_WASM_FILE_NAME),
        join(process.cwd(), 'public', 'wasm', QPDF_WASM_FILE_NAME),
    ];
    return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

export function resolveDesktopQpdfMjsPath(wasmPath: string) {
    return join(dirname(wasmPath), QPDF_MJS_FILE_NAME);
}

const cachedFactories = new Map<string, Promise<TQpdfEmscriptenFactory>>();

export async function loadQpdfWasmModule(wasmPath?: string, expectedSha256?: string): Promise<WebAssembly.Module> {
    const filePath = wasmPath ?? resolveDesktopQpdfWasmPath();
    if (!filePath) {
        throw new PdfPageOpsNativeError('native-failure', `${QPDF_WASM_FILE_NAME} was not found`);
    }
    const {module} = await loadVerifiedWasmModule({role: 'qpdf', filePath, expectedSha256});
    return module;
}

export function loadQpdfModuleFactory(mjsPath: string): Promise<TQpdfEmscriptenFactory> {
    const existing = cachedFactories.get(mjsPath);
    if (existing) {
        return existing;
    }
    const pending = (import(pathToFileURL(mjsPath).href) as Promise<{default?: unknown}>)
        .then((imported) => {
            if (typeof imported.default !== 'function') {
                throw new PdfPageOpsNativeError('native-failure', `Invalid qpdf WASM factory module at ${mjsPath}`);
            }
            return imported.default as TQpdfEmscriptenFactory;
        })
        .catch((error: unknown) => {
            if (cachedFactories.get(mjsPath) === pending) {
                cachedFactories.delete(mjsPath);
            }
            throw error;
        });
    cachedFactories.set(mjsPath, pending);
    return pending;
}

const QPDF_VIRTUAL_OUTPUT_NAME = '0.pdf';
const QPDF_VIRTUAL_OUTPUT_PATH = `/out/${QPDF_VIRTUAL_OUTPUT_NAME}`;

/** A relative host path resolves against the command's `cwd`, the same way for inputs and the output. */
function resolveQpdfHostPath(rawPath: string, cwd?: string) {
    return cwd !== undefined && !isAbsolute(rawPath) ? resolve(cwd, rawPath) : rawPath;
}

/** The host file a command writes, or null when it only reads. */
export function getDesktopQpdfOutputPath(command: TQpdfCommand, cwd?: string): string | null {
    return 'outputPath' in command ? resolveQpdfHostPath(command.outputPath, cwd) : null;
}

/**
 * Maps a named qpdf command onto Emscripten virtual paths: each distinct host
 * input mounts once as `/in/<N>.pdf` in first-use order and the output stages
 * as `/out/0.pdf`. Host filesystem paths never cross into qpdf argv, avoiding
 * Windows drive letters, UNC paths, Unicode, and CR/LF.
 */
export function buildDesktopQpdfInvocation(command: TQpdfCommand, cwd?: string): IDesktopQpdfInvocation {
    const inputByHostPath = new Map<string, IVirtualQpdfInput>();
    const registerInput = (rawHostPath: string) => {
        const hostPath = resolveQpdfHostPath(rawHostPath, cwd);
        let entry = inputByHostPath.get(hostPath);
        if (entry === undefined) {
            const virtualName = `${inputByHostPath.size}.pdf`;
            entry = {hostPath, virtualName, virtualPath: `/in/${virtualName}`};
            inputByHostPath.set(hostPath, entry);
        }
        return entry.virtualPath;
    };
    let virtualArgs: string[];
    try {
        virtualArgs = buildQpdfCommandArgs(command, {input: registerInput, output: QPDF_VIRTUAL_OUTPUT_PATH});
    } catch (error) {
        if (error instanceof RangeError) {
            throw new PdfPageOpsNativeError('invalid-request', error.message);
        }
        throw error;
    }
    return {
        virtualArgs,
        inputs: [...inputByHostPath.values()],
        outputHostPath: getDesktopQpdfOutputPath(command, cwd),
    };
}

const MAX_OPEN_INPUT_FDS = 64;

interface IOpenedHostInput {
    hostPath: string;
    fd: number | null;
    chain?: IAppendExtentChain;
    size: number;
    mtimeMs: number;
    dev: number;
    ino: number;
    virtualName: string;
    blocks: Map<number, Buffer>;
}

/** One positional `readSync` attempt, counted as physical I/O even when it throws. */
function readSyncCounted(
    fd: number,
    target: Uint8Array,
    offset: number,
    length: number,
    position: number,
    telemetry: WasmJobCollector | null,
): number {
    if (telemetry) {
        telemetry.physicalReadCalls += 1;
    }
    const read = readSync(fd, target, offset, length, position);
    if (telemetry) {
        telemetry.physicalReadBytes += read;
    }
    return read;
}

/** The guest errno a host file failure maps to: a full disk stays `ENOSPC`, anything else is `EIO`. */
function toQpdfFsHostError(error: unknown, operation: string) {
    const full = (error as {code?: unknown} | null)?.code === 'ENOSPC';
    return new QpdfFsHostError(full ? QPDF_FS_ERRNO.ENOSPC : QPDF_FS_ERRNO.EIO, `qpdf staged output ${operation} failed`, {cause: error});
}

/**
 * Mounts each input read-only at `/in` through the shared positional mount. Each file keeps a lazily opened
 * descriptor (at most `MAX_OPEN_INPUT_FDS` stay open, least recently used first to close) and a small block
 * cache; a read of at least one block goes straight to the descriptor.
 */
function mountHostInputs(
    fs: IQpdfEmscriptenFs,
    inputs: readonly IVirtualQpdfInput[],
    telemetry: WasmJobCollector | null,
    appendExtentInput: IAppendExtentManifest | undefined,
    faults: {latched: IHostFaultLatch | null} | null,
) {
    const opened: IOpenedHostInput[] = [];
    const liveFdOrder = new Set<IOpenedHostInput>();

    const closeEntryFd = (entry: IOpenedHostInput) => {
        entry.chain?.close();
        if (entry.fd === null) {
            return;
        }
        const fd = entry.fd;
        entry.fd = null;
        liveFdOrder.delete(entry);
        try {
            closeSync(fd);
        } catch {
            // Best-effort fd cleanup.
        }
    };

    const ensureEntryFd = (entry: IOpenedHostInput): number => {
        if (entry.fd !== null) {
            liveFdOrder.delete(entry);
            liveFdOrder.add(entry);
            return entry.fd;
        }
        while (liveFdOrder.size >= MAX_OPEN_INPUT_FDS) {
            const oldest = liveFdOrder.values().next().value;
            if (!oldest) {
                break;
            }
            closeEntryFd(oldest);
        }
        const fd = openSync(entry.hostPath, 'r');
        entry.fd = fd;
        liveFdOrder.add(entry);
        return fd;
    };

    /** A chain reads across its joins and charges its own descriptor reads; a plain input reads its descriptor. */
    const readEntry = (entry: IOpenedHostInput, target: Uint8Array, offset: number, length: number, position: number) =>
        entry.chain
            ? entry.chain.read(target, offset, length, position)
            : readSyncCounted(ensureEntryFd(entry), target, offset, length, position, telemetry);

    /** Bytes a fill brings in outside the demanded `[demandStart, demandEnd)` of the block count as read-ahead. */
    const createInputReadBlock = (entry: IOpenedHostInput, blockIndex: number, demandStart: number, demandEnd: number) => {
        let block = entry.blocks.get(blockIndex);
        if (block !== undefined) {
            entry.blocks.delete(blockIndex);
            entry.blocks.set(blockIndex, block);
            return block;
        }
        const start = blockIndex * READ_BLOCK_BYTES;
        const toRead = Math.min(READ_BLOCK_BYTES, Math.max(0, entry.size - start));
        block = Buffer.allocUnsafe(toRead);
        let offset = 0;
        while (offset < toRead) {
            const read = readEntry(entry, block, offset, toRead - offset, start + offset);
            if (read <= 0) {
                block = block.subarray(0, offset);
                break;
            }
            offset += read;
        }
        telemetry?.readAhead(block.byteLength - Math.max(0, Math.min(block.byteLength, demandEnd) - demandStart));
        if (entry.blocks.size >= MAX_CACHED_READ_BLOCKS) {
            const oldest = entry.blocks.keys().next().value;
            if (oldest !== undefined) {
                entry.blocks.delete(oldest);
            }
        }
        entry.blocks.set(blockIndex, block);
        return block;
    };

    const createInputSource = (entry: IOpenedHostInput, sourceId: number): IWasmRangeSource => ({
        length: entry.size,
        readAt(view, at) {
            let done = 0;
            try {
                if (view.byteLength >= READ_BLOCK_BYTES) {
                    done = readEntry(entry, view, 0, view.byteLength, at);
                    return done;
                }
                while (done < view.byteLength) {
                    const position = at + done;
                    const blockIndex = Math.floor(position / READ_BLOCK_BYTES);
                    const from = position - blockIndex * READ_BLOCK_BYTES;
                    const block = createInputReadBlock(entry, blockIndex, from, from + view.byteLength - done);
                    const count = Math.min(view.byteLength - done, block.byteLength - from);
                    if (count <= 0) {
                        break;
                    }
                    view.set(block.subarray(from, from + count), done);
                    done += count;
                }
                return done;
            } catch (error) {
                if (faults !== null) {
                    faults.latched ??= {error};
                }
                throw error;
            } finally {
                telemetry?.hostReadRange(sourceId, at, done);
            }
        },
    });

    const releaseInputs = () => {
        for (const entry of opened) {
            entry.blocks.clear();
            closeEntryFd(entry);
        }
    };

    if (appendExtentInput !== undefined && (inputs.length !== 1 || resolve(inputs[0]!.hostPath) !== appendExtentInput.segments[0]?.path)) {
        throw new PdfPageOpsNativeError('invalid-request', 'An append extent chain must be the single qpdf input it starts with');
    }
    for (const input of inputs) {
        if (appendExtentInput !== undefined) {
            const chain = openAppendExtentChain(appendExtentInput);
            chain.counters = telemetry;
            const base = appendExtentInput.segments[0]!.witness;
            opened.push({
                hostPath: input.hostPath,
                fd: null,
                chain,
                size: chain.length,
                mtimeMs: Number(BigInt(base.mtimeNs) / 1_000_000n),
                dev: Number(base.dev),
                ino: Number(base.ino),
                virtualName: input.virtualName,
                blocks: new Map(),
            });
            continue;
        }
        const st = statSync(input.hostPath);
        if (!st.isFile()) {
            throw new PdfPageOpsNativeError('io', `qpdf input is not a regular file: ${input.hostPath}`);
        }
        opened.push({
            hostPath: input.hostPath,
            fd: null,
            size: st.size,
            mtimeMs: st.mtimeMs,
            dev: st.dev,
            ino: st.ino,
            virtualName: input.virtualName,
            blocks: new Map(),
        });
    }

    let mount: IQpdfPositionalMount | null = null;
    if (opened.length > 0) {
        try {
            mount = mountQpdfPositionalFileSystem(fs, {
                mountpoint: '/in',
                entries: opened.map((entry, sourceId) => ({
                    name: entry.virtualName,
                    source: createInputSource(entry, sourceId),
                    mtimeMs: entry.mtimeMs,
                })),
            });
        } catch (error) {
            releaseInputs();
            throw error;
        }
    }

    return {
        entries: opened,
        /** Every chain segment still matches its witness by pathname and descriptor. */
        assertUnchanged() {
            for (const entry of opened) {
                entry.chain?.assertUnchanged();
            }
        },
        close() {
            try {
                mount?.unmount();
            } finally {
                releaseInputs();
            }
        },
    };
}

/** The staged output's descriptor id for adjacent-overlap accounting, distinct from every input index. */
const OUTPUT_SOURCE_ID = -1;

/**
 * Mounts the private staged output as the fixed slot `/out/0.pdf`. The stage is a fresh `w+` file; a short
 * write continues until every byte is stored, and a write that makes no progress fails with `ENOSPC`. The
 * mount owns the guest view, and this owner seals the stage (unmount, fsync, close) or discards it.
 */
function mountHostOutput(
    fs: IQpdfEmscriptenFs,
    stagedOutputPath: string,
    telemetry: WasmJobCollector | null,
    faults: {latched: IHostFaultLatch | null} | null,
) {
    const fd =
        faults === null
            ? openSync(stagedOutputPath, 'w+')
            : openSync(
                  stagedOutputPath,
                  fsConstants.O_CREAT |
                      fsConstants.O_EXCL |
                      fsConstants.O_RDWR |
                      (typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0),
                  0o600,
              );
    let closed = false;
    const latch = (error: QpdfFsHostError) => {
        if (faults !== null) {
            faults.latched ??= {error};
        }
        return error;
    };

    const stage: IWasmSeekableStage = {
        length: 0,
        readAt(view, at) {
            let read = 0;
            try {
                read = readSyncCounted(fd, view, 0, view.byteLength, at, telemetry);
                return read;
            } finally {
                telemetry?.hostReadRange(OUTPUT_SOURCE_ID, at, read);
            }
        },
        writeAt(view, at) {
            let done = 0;
            try {
                while (done < view.byteLength) {
                    let written: number;
                    try {
                        if (telemetry) {
                            telemetry.physicalWriteCalls += 1;
                        }
                        written = writeSync(fd, view, done, view.byteLength - done, at + done);
                    } catch (error) {
                        throw latch(toQpdfFsHostError(error, 'write'));
                    }
                    if (written <= 0) {
                        throw latch(new QpdfFsHostError(QPDF_FS_ERRNO.ENOSPC, 'qpdf staged output write made no progress'));
                    }
                    done += written;
                    if (telemetry) {
                        telemetry.physicalWriteBytes += written;
                    }
                }
            } finally {
                telemetry?.hostWrite(done);
            }
        },
        truncate(length) {
            try {
                ftruncateSync(fd, length);
            } catch (error) {
                throw latch(toQpdfFsHostError(error, 'truncate'));
            }
        },
    };

    let mount: IQpdfPositionalMount;
    try {
        mount = mountQpdfPositionalFileSystem(fs, {mountpoint: '/out', entries: [{name: QPDF_VIRTUAL_OUTPUT_NAME, stage}]});
    } catch (error) {
        closed = true;
        try {
            closeSync(fd);
        } catch {
            // Best-effort fd cleanup on mount failure.
        }
        if (faults !== null) {
            // The exclusive stage was created here, and only its owner removes it.
            unlinkSync(stagedOutputPath);
        }
        throw error;
    }

    return {
        syncAndClose() {
            if (closed) {
                return;
            }
            closed = true;
            try {
                mount.unmount();
                fsyncSync(fd);
            } finally {
                closeSync(fd);
            }
        },
        closeQuietly() {
            if (closed) {
                return;
            }
            closed = true;
            try {
                try {
                    mount.unmount();
                } finally {
                    closeSync(fd);
                }
            } catch {
                // Best-effort cleanup of a rejected output.
            }
        },
    };
}

const BYTE_CAPTURE_CHUNK_BYTES = 64 * 1024;
const STDERR_CLASSIFY_LINE_MAX_BYTES = 4096;

function trimIncompleteTrailingUtf8Sequence(bytes: Buffer): Buffer {
    const length = bytes.byteLength;
    if (length === 0) {
        return bytes;
    }
    let leadIndex = length - 1;
    const minIndex = Math.max(0, length - 4);
    while (leadIndex > minIndex && (bytes[leadIndex]! & 0xc0) === 0x80) {
        leadIndex -= 1;
    }
    const lead = bytes[leadIndex]!;
    let expectedLength = 1;
    if ((lead & 0x80) === 0) {
        expectedLength = 1;
    } else if ((lead & 0xe0) === 0xc0) {
        expectedLength = 2;
    } else if ((lead & 0xf0) === 0xe0) {
        expectedLength = 3;
    } else if ((lead & 0xf8) === 0xf0) {
        expectedLength = 4;
    } else {
        return bytes;
    }
    return length - leadIndex < expectedLength ? bytes.subarray(0, leadIndex) : bytes;
}

class BoundedByteCapture {
    private readonly chunks: Buffer[] = [];
    private current: Buffer | null = null;
    private currentOffset = 0;
    private bytes = 0;
    private truncated = false;

    constructor(private readonly maxBytes: number) {}

    pushByte(rawByte: number | null) {
        if (rawByte === null || this.truncated) {
            return;
        }
        if (this.bytes >= this.maxBytes) {
            this.truncated = true;
            return;
        }
        if (this.current === null || this.currentOffset >= this.current.byteLength) {
            const nextChunkSize = Math.min(BYTE_CAPTURE_CHUNK_BYTES, this.maxBytes - this.bytes);
            this.current = Buffer.allocUnsafe(nextChunkSize);
            this.chunks.push(this.current);
            this.currentOffset = 0;
        }
        this.current[this.currentOffset] = rawByte & 0xff;
        this.currentOffset += 1;
        this.bytes += 1;
    }

    isTruncated() {
        return this.truncated;
    }

    toString() {
        if (this.bytes === 0) {
            return '';
        }
        const slices = this.chunks.map((chunk, index) =>
            index === this.chunks.length - 1 ? chunk.subarray(0, this.currentOffset) : chunk,
        );
        const combined = Buffer.concat(slices, this.bytes);
        return (this.truncated ? trimIncompleteTrailingUtf8Sequence(combined) : combined).toString('utf8');
    }
}

class BoundedStderrCapture {
    private readonly capture: BoundedByteCapture;
    private readonly lineBuffer = Buffer.allocUnsafe(STDERR_CLASSIFY_LINE_MAX_BYTES);
    private lineLength = 0;
    private tooLargeDetail: string | null = null;

    constructor(maxBytes: number) {
        this.capture = new BoundedByteCapture(maxBytes);
    }

    private inspectLine(line: string) {
        if (this.tooLargeDetail === null && (QPDF_STREAM_LIMIT_STDERR_PATTERN.test(line) || WASM_TOO_LARGE_ERROR_PATTERN.test(line))) {
            this.tooLargeDetail = line.trim();
        }
    }

    pushByte(rawByte: number | null) {
        if (rawByte === null) {
            return;
        }
        const byte = rawByte & 0xff;
        // Always classify every stderr byte before applying the byte capture cap
        // so preceding warnings or >4 KiB single lines cannot hide a stream-limit/OOM failure.
        if (byte === 0x0a) {
            this.flushPendingLine();
        } else {
            if (this.lineLength === this.lineBuffer.byteLength) {
                const chunk = this.lineBuffer.toString('utf8');
                this.inspectLine(chunk);
                const overlap = Math.min(512, this.lineBuffer.byteLength);
                this.lineBuffer.copy(this.lineBuffer, 0, this.lineBuffer.byteLength - overlap);
                this.lineLength = overlap;
            }
            this.lineBuffer[this.lineLength] = byte;
            this.lineLength += 1;
        }
        this.capture.pushByte(byte);
    }

    recordLine(line: string) {
        this.inspectLine(line);
        const bytes = Buffer.from(`${line}\n`, 'utf8');
        for (let index = 0; index < bytes.byteLength; index += 1) {
            this.capture.pushByte(bytes[index]!);
        }
    }

    flushPendingLine() {
        if (this.lineLength === 0) {
            return;
        }
        const line = this.lineBuffer.subarray(0, this.lineLength).toString('utf8');
        this.lineLength = 0;
        this.inspectLine(line);
    }

    getTooLargeDetail() {
        this.flushPendingLine();
        return this.tooLargeDetail;
    }

    toString() {
        this.flushPendingLine();
        return this.capture.toString();
    }
}

function isWasmTooLargeFailure(error: unknown, stderr: string) {
    if (QPDF_STREAM_LIMIT_STDERR_PATTERN.test(stderr) || WASM_TOO_LARGE_ERROR_PATTERN.test(stderr)) {
        return true;
    }
    if (error === undefined || error === null) {
        return false;
    }
    if (error instanceof RangeError) {
        return true;
    }
    const message = error instanceof Error ? error.message : String(error);
    if (WASM_TOO_LARGE_ERROR_PATTERN.test(message)) {
        return true;
    }
    if (error instanceof WebAssembly.RuntimeError && /memory|oob|out of bounds|unreachable/iu.test(message)) {
        return true;
    }
    return false;
}

function extractFirstStderrSummary(stderr: string) {
    const lines = stderr
        .split(/\r?\n/u)
        .map((line) => line.trim())
        .filter(Boolean);
    return lines.slice(0, 3).join(' | ');
}

/** Counts qpdf instances this runner created; a command that bound none reports generation 0. */
let qpdfInstanceGeneration = 0;

function findWasmMemory(instance: WebAssembly.Instance, imports: WebAssembly.Imports) {
    // Export names can be minified, so discover the memory by value.
    const candidates = [
        ...Object.values(instance.exports),
        ...Object.values(imports).flatMap((namespace) =>
            typeof namespace === 'object' && namespace !== null ? Object.values(namespace) : [],
        ),
    ];
    return candidates.find((value): value is WebAssembly.Memory => value instanceof WebAssembly.Memory) ?? null;
}

/**
 * Executes one named qpdf command inside a fresh Emscripten instance created
 * from the pre-compiled `evb-qpdf.wasm` module.
 *
 * Host files are exposed strictly under virtual paths (`/in/<N>.pdf`, `/out/0.pdf`).
 * Outputs are staged into a sibling temporary file and atomically renamed into
 * place only on an allowed exit code with no wasm32 memory/stream truncation
 * error, guaranteeing that a failed or >2 GiB single-stream run never writes
 * truncated output. The instance is command-local, so its linear memory is
 * released with the command: the sample reports its capacity as the peak and
 * retains nothing.
 */
export async function executeDesktopQpdfCommand(
    wasmModule: WebAssembly.Module,
    factory: TQpdfEmscriptenFactory,
    command: TQpdfCommand,
    options: IExecuteDesktopQpdfOptions = {},
    onMemorySample?: (sample: IWasmLinearMemorySample) => void,
    telemetry: WasmJobCollector | null = null,
): Promise<IDesktopQpdfResult> {
    const label = options.commandLabel ?? 'qpdf';
    const allowedExitCodes = options.allowedExitCodes ?? [0];
    const maxStdoutBytes = options.maxStdoutBytes ?? DEFAULT_MAX_STDOUT_BYTES;
    const maxStderrBytes = options.maxStderrBytes ?? DEFAULT_MAX_STDERR_BYTES;

    let memory: WebAssembly.Memory | null = null;
    let generation = 0;
    const readMemorySample = (): IWasmLinearMemorySample => ({
        peakLinearBytes: memory?.buffer.byteLength ?? 0,
        retainedLinearBytes: 0,
        generation,
        scope: 'qpdf',
    });

    try {
        if (options.appendExtentInput !== undefined && command.command !== 'optimize-rewrite') {
            throw new PdfPageOpsNativeError('invalid-request', 'Append extent input is only supported for the Optimize rewrite');
        }
        const invocation = buildDesktopQpdfInvocation(command, options.cwd);
        const stdoutCapture = new BoundedByteCapture(maxStdoutBytes);
        const stderrCapture = new BoundedStderrCapture(maxStderrBytes);

        let instance: IQpdfEmscriptenModule;
        try {
            let rejectInstantiate!: (reason: unknown) => void;
            const instantiateFailed = new Promise<never>((_resolve, reject) => {
                rejectInstantiate = reject;
            });
            // Both promises are observed before the factory's first continuation,
            // so an asynchronous instantiation failure settles the race at once.
            instance = await Promise.race([
                Promise.resolve().then(() =>
                    factory({
                        instantiateWasm(imports, receive) {
                            void Promise.resolve()
                                .then(() => {
                                    telemetry?.begin('instantiateMs');
                                    return WebAssembly.instantiate(wasmModule, imports);
                                })
                                .finally(() => telemetry?.end('instantiateMs'))
                                .then((created) => {
                                    memory = findWasmMemory(created, imports);
                                    generation = ++qpdfInstanceGeneration;
                                    receive(created, wasmModule);
                                })
                                .catch(rejectInstantiate);
                            return {};
                        },
                        thisProgram: 'qpdf',
                        stdout(byte) {
                            stdoutCapture.pushByte(byte);
                        },
                        stderr(byte) {
                            stderrCapture.pushByte(byte);
                        },
                        printErr(line) {
                            stderrCapture.recordLine(line);
                        },
                    }),
                ),
                instantiateFailed,
            ]);
        } catch (error) {
            const stderr = stderrCapture.toString();
            const tooLargeDetail = stderrCapture.getTooLargeDetail();
            if (tooLargeDetail !== null || isWasmTooLargeFailure(error, stderr)) {
                throw new PdfPageOpsNativeError(
                    'too-large',
                    `${label} exceeded WebAssembly memory limits: ${tooLargeDetail || (error instanceof Error ? error.message : String(error))}`,
                );
            }
            throw new PdfPageOpsNativeError(
                'native-failure',
                `${label} failed to initialize evb-qpdf.wasm: ${error instanceof Error ? error.message : String(error)}`,
            );
        }

        if (options.deferPublish && invocation.outputHostPath !== null && !options.stagedOutputPath) {
            throw new PdfPageOpsNativeError('invalid-request', `${label} requires stagedOutputPath when deferPublish is enabled`);
        }

        const stagedOutputPath =
            invocation.outputHostPath === null ? null : (options.stagedOutputPath ?? createTempSiblingPath(invocation.outputHostPath));
        let outputCommitted = false;
        // A plain stage is always this command's to remove; an exclusive stage only once this command created it.
        let stageOwned = options.appendExtentInput === undefined;
        let result: IPageOpsProcessResult;

        telemetry?.observeIo();
        const faults: {latched: IHostFaultLatch | null} | null = options.appendExtentInput === undefined ? null : {latched: null};
        const inputMount = mountHostInputs(instance.FS, invocation.inputs, telemetry, options.appendExtentInput, faults);
        let outputMount: ReturnType<typeof mountHostOutput> | null = null;
        try {
            if (invocation.outputHostPath !== null) {
                const normalizedOutput = resolve(invocation.outputHostPath);
                let outputStat: ReturnType<typeof statSync> | null = null;
                try {
                    outputStat = statSync(invocation.outputHostPath);
                } catch {
                    outputStat = null;
                }
                const outputIdentity = outputStat === null ? null : statSync(invocation.outputHostPath, {bigint: true});
                const segments = (options.appendExtentInput?.segments ?? []).map((segment) => ({
                    path: segment.path,
                    dev: BigInt(segment.witness.dev),
                    ino: BigInt(segment.witness.ino),
                }));
                for (const entry of inputMount.entries) {
                    const samePath = resolve(entry.hostPath) === normalizedOutput;
                    const sameInode =
                        outputStat !== null && outputStat.ino !== 0 && outputStat.dev === entry.dev && outputStat.ino === entry.ino;
                    const aliasesSegment = segments.some(
                        (segment) =>
                            resolve(segment.path) === normalizedOutput ||
                            (outputIdentity !== null && outputIdentity.dev === segment.dev && outputIdentity.ino === segment.ino),
                    );
                    if (samePath || sameInode || aliasesSegment) {
                        throw new PdfPageOpsNativeError(
                            'invalid-request',
                            `${label} refuses to write output over an input file: ${invocation.outputHostPath}`,
                        );
                    }
                }
            }
            if (stagedOutputPath !== null) {
                outputMount = mountHostOutput(instance.FS, stagedOutputPath, telemetry, faults);
                stageOwned = true;
            }

            let exitCode: number;
            try {
                exitCode = instance.callMain(invocation.virtualArgs);
            } catch (error) {
                if (error instanceof WebAssembly.RuntimeError) {
                    telemetry?.recordTrap(error);
                }
                const stderr = stderrCapture.toString();
                const tooLargeDetail = stderrCapture.getTooLargeDetail();
                if (tooLargeDetail !== null || isWasmTooLargeFailure(error, stderr)) {
                    const detail =
                        tooLargeDetail || extractFirstStderrSummary(stderr) || (error instanceof Error ? error.message : String(error));
                    throw new PdfPageOpsNativeError(
                        'too-large',
                        `${label} exceeded qpdf WebAssembly memory or single-stream limits: ${detail}`,
                    );
                }
                throw new PdfPageOpsNativeError(
                    'native-failure',
                    `${label} aborted in evb-qpdf.wasm: ${error instanceof Error ? error.message : String(error)}`,
                );
            }

            const stdout = stdoutCapture.toString();
            const stderr = stderrCapture.toString();
            const tooLargeDetail = stderrCapture.getTooLargeDetail();

            // In wasm32, a single stream exceeding 2 GiB causes std::basic_string
            // length_error inside qpdf's stream copy/decode path; qpdf may still
            // exit 3 while skipping the stream and writing a truncated file. Fail
            // closed with a typed 'too-large' error and never publish staged output,
            // even if earlier warnings filled the stderr capture buffer.
            if (tooLargeDetail !== null || isWasmTooLargeFailure(null, stderr)) {
                const detail = tooLargeDetail || extractFirstStderrSummary(stderr);
                throw new PdfPageOpsNativeError(
                    'too-large',
                    `${label} exceeded qpdf WebAssembly single-stream or memory limits: ${detail}`,
                );
            }

            if (options.rejectOnStdoutTruncation && stdoutCapture.isTruncated()) {
                throw new PdfPageOpsNativeError('too-large', `${label} stdout exceeded ${maxStdoutBytes} bytes`);
            }

            if (faults?.latched) {
                throw new PdfPageOpsNativeError(
                    'io',
                    `${label} hit a host file fault: ${faults.latched.error instanceof Error ? faults.latched.error.message : String(faults.latched.error)}`,
                );
            }

            if (!allowedExitCodes.includes(exitCode)) {
                const detail = extractFirstStderrSummary(stderr);
                const failure = new Error(
                    detail ? `${label} exited with code ${exitCode}: ${detail}` : `${label} exited with code ${exitCode}`,
                ) as Error & {
                    exitCode?: number;
                    stdout?: string;
                    stderr?: string;
                };
                failure.exitCode = exitCode;
                failure.stdout = stdout;
                failure.stderr = stderr;
                throw failure;
            }

            if (invocation.outputHostPath !== null && stagedOutputPath !== null && outputMount !== null) {
                outputMount.syncAndClose();
                inputMount.assertUnchanged();
                if (!options.deferPublish) {
                    renameSync(stagedOutputPath, invocation.outputHostPath);
                }
                outputCommitted = true;
            }

            result = {stdout, stderr, exitCode};
        } finally {
            outputMount?.closeQuietly();
            inputMount.close();
            if (stagedOutputPath !== null && !outputCommitted && stageOwned) {
                try {
                    unlinkSync(stagedOutputPath);
                } catch {
                    // Staging file may not exist or already been removed.
                }
            }
        }
        return {...result, ...readMemorySample()};
    } finally {
        onMemorySample?.(readMemorySample());
    }
}
