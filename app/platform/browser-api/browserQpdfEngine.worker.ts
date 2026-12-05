/// <reference lib="webworker" />

import {
    BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
    BROWSER_QPDF_ENGINE_ERROR_CODES,
    BROWSER_QPDF_ENGINE_REVISION,
    BROWSER_QPDF_MAX_DIAGNOSTIC_CHARACTERS,
    BROWSER_QPDF_MAX_INPUT_BYTES,
    BROWSER_QPDF_MEMORY_LIMIT_PATTERN,
    BROWSER_QPDF_STREAM_LIMIT_PATTERN,
    getBrowserQpdfCompactInterleaveArgs,
    isBrowserQpdfReadOnlyCommand,
    parseBrowserQpdfEngineRequest,
    type IBrowserQpdfFileRunResult,
    type IBrowserQpdfRunResult,
    type TBrowserQpdfCommand,
    type TBrowserQpdfEngineRequest,
} from '@contracts/browserQpdfEngine';
import {getBrowserPageOpsWorkerRequestId} from '@contracts/browserPageOpsWorker';
import {compileWasmWithDeadline, handlePrecompiledWasmModuleMessage} from '@app/platform/browser/loadWasmWithDeadline';
import {opfsFileHandle} from '@app/platform/browser/opfsFileHandle';
import {
    ERRNO_EINVAL,
    ERRNO_ENOENT,
    ERRNO_EPERM,
    mountQpdfFileOutput,
    S_IFDIR,
    S_IFREG,
    toQpdfFilePosition,
    type IQpdfFileStream,
    type IQpdfFileSystem,
    type IQpdfFsNode,
} from '@app/platform/browser-api/browserQpdfFileSystem';
import {
    getQpdfCheckArgs,
    getQpdfConformanceRepairArgs,
    getQpdfLosslessRewriteArgs,
    getQpdfOptimizeRewriteArgs,
    getQpdfPageCountArgs,
    getQpdfRewriteArgs,
    isQpdfSuccessExitCode,
} from '@pdf-core/qpdfCommands';
import {getErrorMessage} from '@app/utils/error';
import {isStorageQuotaError} from '@app/utils/storageQuotaError';

declare const self: DedicatedWorkerGlobalScope;

interface IQpdfModule {
    callMain(args: string[]): number;
    FS: IQpdfFileSystem;
}

/** An output larger than the engine accepts as input; it could not be opened or edited next. */
class OutputBudgetError extends Error {}
/** A stream or the engine's memory exceeded wasm32 limits; whatever qpdf wrote is not the document. */
class QpdfTooLargeError extends Error {}
/** The store file the output went to is full. */
class QpdfStorageFullError extends Error {}

type TQpdfModuleFactory = (options: {
    instantiateWasm: (
        imports: WebAssembly.Imports,
        receive: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
    ) => object;
    thisProgram: string;
    print: (line: string) => void;
    printErr: (line: string) => void;
}) => Promise<IQpdfModule>;

const WORK_DIR = '/work';
const INPUT_NAME = 'input.pdf';
const SECONDARY_INPUT_NAME = 'secondary.pdf';
const OUTPUT_NAME = 'output.pdf';
const INPUT_PATH = `${WORK_DIR}/${INPUT_NAME}`;
const SECONDARY_INPUT_PATH = `${WORK_DIR}/${SECONDARY_INPUT_NAME}`;
const OUTPUT_PATH = `${WORK_DIR}/${OUTPUT_NAME}`;
// Blob inputs are mounted read-only here, and the work paths link to them, so commands and their messages name
// one path whatever holds the bytes.
const BLOB_MOUNT = '/blob';
// A store file output is mounted here, and `OUTPUT_PATH` links to it.
const FILE_OUTPUT_MOUNT = '/store';
// qpdf seeks back to objects it has passed: a few cached blocks keep a rewrite to about two reads of its input.
const BLOB_BLOCK_BYTES = 256 * 1024;
const BLOB_CACHED_BLOCKS = 8;

type TQpdfRunPayload = TBrowserQpdfEngineRequest['payload'];

/** Each command line, built here from the request's command and its named options. */
const COMMAND_ARGS: {[K in TBrowserQpdfCommand]: (payload: Extract<TQpdfRunPayload, {command: K}>) => string[]} = {
    check: () => getQpdfCheckArgs(INPUT_PATH),
    'page-count': () => getQpdfPageCountArgs(INPUT_PATH),
    rewrite: () => getQpdfRewriteArgs(INPUT_PATH, OUTPUT_PATH),
    'lossless-rewrite': () => getQpdfLosslessRewriteArgs(INPUT_PATH, OUTPUT_PATH),
    'conformance-repair': () => getQpdfConformanceRepairArgs(INPUT_PATH, OUTPUT_PATH),
    'optimize-rewrite': (payload) => getQpdfOptimizeRewriteArgs(INPUT_PATH, OUTPUT_PATH, payload.optimize),
    'compact-interleave': (payload) => getBrowserQpdfCompactInterleaveArgs(INPUT_PATH, SECONDARY_INPUT_PATH, OUTPUT_PATH, payload.runs),
};

function commandArgs(payload: TQpdfRunPayload) {
    return (COMMAND_ARGS[payload.command] as (request: TQpdfRunPayload) => string[])(payload);
}

/** Each input by its name in `WORK_DIR`. */
function commandInputs(payload: TQpdfRunPayload): [string, Uint8Array | Blob][] {
    return payload.command === BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND
        ? [
              [INPUT_NAME, payload.primaryInput],
              [SECONDARY_INPUT_NAME, payload.secondaryInput],
          ]
        : [[INPUT_NAME, payload.input]];
}

class EngineUnavailableError extends Error {}

function cached<T>(load: () => Promise<T>) {
    let pending: Promise<T> | null = null;
    return () => {
        pending ??= load().catch((error: unknown) => {
            // A failed download must not disable the engine for this worker's life.
            pending = null;
            throw new EngineUnavailableError(getErrorMessage(error));
        });
        return pending;
    };
}

const loadQpdf = cached(async () => {
    const [imported, module] = await Promise.all([
        import(/* @vite-ignore */ new URL('/wasm/evb-qpdf.mjs', self.location.href).href) as Promise<{default: TQpdfModuleFactory}>,
        compileWasmWithDeadline(new URL(`/wasm/evb-qpdf.wasm?revision=${BROWSER_QPDF_ENGINE_REVISION}`, self.location.href).href),
    ]);
    return {
        factory: imported.default,
        module,
    };
});

function appendBounded(text: string, line: string) {
    return text.length < BROWSER_QPDF_MAX_DIAGNOSTIC_CHARACTERS
        ? `${text}${line}\n`.slice(0, BROWSER_QPDF_MAX_DIAGNOSTIC_CHARACTERS)
        : text;
}

/** Desktop's reading of a thrown engine failure (`isWasmTooLargeFailure`): wasm32 memory, not the document. */
function isWasmLimitError(error: unknown) {
    if (error instanceof RangeError) {
        return true;
    }
    const message = getErrorMessage(error);
    return (
        BROWSER_QPDF_MEMORY_LIMIT_PATTERN.test(message) ||
        (error instanceof WebAssembly.RuntimeError && /memory|oob|out of bounds|unreachable/iu.test(message))
    );
}

/**
 * Mounts each Blob of `blobs` read-only at `BLOB_MOUNT` under its name. This build has no `WORKERFS`, so the
 * mount is the same idea in a few node and stream operations: reads are synchronous `FileReaderSync` slices of
 * the Blob, through a small block cache per Blob, and nothing writes. No Blob enters the file system's memory
 * as a whole, and positions past 2 GiB read like any other.
 */
function mountBlobs(fs: IQpdfFileSystem, blobs: ReadonlyMap<string, Blob>) {
    const reader = new FileReaderSync();
    const blobOfNode = new WeakMap<IQpdfFsNode, Blob>();
    const refuse = (errno: number) => () => {
        throw new fs.ErrnoError(errno);
    };
    const nodes = new Map<string, IQpdfFsNode>();
    const node_ops = {
        getattr(node: IQpdfFsNode) {
            const blob = blobOfNode.get(node);
            const size = blob ? blob.size : 4096;
            const time = blob instanceof File ? blob.lastModified : 0;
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
        setattr: refuse(ERRNO_EPERM),
        lookup: refuse(ERRNO_ENOENT),
        mknod: refuse(ERRNO_EPERM),
        rename: refuse(ERRNO_EPERM),
        unlink: refuse(ERRNO_EPERM),
        rmdir: refuse(ERRNO_EPERM),
        symlink: refuse(ERRNO_EPERM),
        readdir: () => ['.', '..', ...nodes.keys()],
    };
    const createStreamOps = (blob: Blob) => {
        const blocks = new Map<number, Uint8Array>();
        const block = (index: number) => {
            let bytes = blocks.get(index);
            if (bytes) {
                blocks.delete(index);
            } else {
                bytes = new Uint8Array(reader.readAsArrayBuffer(blob.slice(index * BLOB_BLOCK_BYTES, (index + 1) * BLOB_BLOCK_BYTES)));
                if (blocks.size >= BLOB_CACHED_BLOCKS) {
                    blocks.delete(blocks.keys().next().value!);
                }
            }
            blocks.set(index, bytes);
            return bytes;
        };
        return {
            read(_stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, rawPosition: number | bigint) {
                const position = toQpdfFilePosition(fs, rawPosition);
                let done = 0;
                while (done < length && position + done < blob.size) {
                    const at = position + done;
                    const bytes = block(Math.floor(at / BLOB_BLOCK_BYTES));
                    const from = at % BLOB_BLOCK_BYTES;
                    const count = Math.min(length - done, bytes.byteLength - from);
                    if (count <= 0) {
                        break;
                    }
                    buffer.set(bytes.subarray(from, from + count), offset + done);
                    done += count;
                }
                return done;
            },
            write: refuse(ERRNO_EPERM),
            llseek(stream: IQpdfFileStream, offset: number | bigint, whence: number) {
                const position = Number(offset) + (whence === 1 ? stream.position : whence === 2 ? blob.size : 0);
                if (!Number.isSafeInteger(position) || position < 0) {
                    throw new fs.ErrnoError(ERRNO_EINVAL);
                }
                return position;
            },
        };
    };
    fs.mkdirTree(BLOB_MOUNT);
    fs.mount(
        {
            mount() {
                const root = Object.assign(fs.createNode(null, '/', S_IFDIR | 0o555, 0), {node_ops, stream_ops: {}});
                for (const [name, blob] of blobs) {
                    const node = Object.assign(fs.createNode(root, name, S_IFREG | 0o444, 0), {
                        node_ops,
                        stream_ops: createStreamOps(blob),
                    });
                    blobOfNode.set(node, blob);
                    nodes.set(name, node);
                }
                return root;
            },
        },
        {},
        BLOB_MOUNT,
    );
}

/**
 * Runs one qpdf command in a fresh instance. Wasm memory never shrinks and
 * the file system holds whole files, so nothing outlives the command but the
 * compiled module. An input buffer is handed to the file system, not copied;
 * a Blob is mounted read-only and read by range. A rewrite is returned as
 * bytes, bounded as it is written, or, when the request names a store file,
 * written there by position and committed only when qpdf succeeded within
 * wasm32 limits; otherwise the file is left empty. The mounts and the store
 * file's handle end with the instance, whether the command succeeded or not.
 */
async function runQpdf(payload: TQpdfRunPayload): Promise<IBrowserQpdfRunResult | IBrowserQpdfFileRunResult> {
    const writes = !isBrowserQpdfReadOnlyCommand(payload.command);
    const outputFile = 'outputFile' in payload ? payload.outputFile : undefined;
    const engine = await loadQpdf();
    const log = {
        stdout: '',
        stderr: '',
    };
    let limitDiagnostic: string | null = null;
    let instance: IQpdfModule;
    try {
        let rejectInstantiate!: (reason: unknown) => void;
        const instantiateFailed = new Promise<never>((_resolve, reject) => {
            rejectInstantiate = reject;
        });
        // Both promises are observed before the factory's first continuation, so
        // a failed instantiation settles the request at once instead of leaving
        // the factory pending until the client's timeout.
        instance = await Promise.race([
            Promise.resolve().then(() =>
                engine.factory({
                    instantiateWasm(imports, receive) {
                        void Promise.resolve()
                            .then(() => WebAssembly.instantiate(engine.module, imports))
                            .then((created) => {
                                receive(created, engine.module);
                            })
                            .catch(rejectInstantiate);
                        return {};
                    },
                    thisProgram: 'qpdf',
                    print: (line) => {
                        log.stdout = appendBounded(log.stdout, line);
                    },
                    printErr: (line) => {
                        // Read before the bound, so earlier warnings cannot hide a limit qpdf skipped a stream for.
                        if (
                            limitDiagnostic === null &&
                            (BROWSER_QPDF_STREAM_LIMIT_PATTERN.test(line) || BROWSER_QPDF_MEMORY_LIMIT_PATTERN.test(line))
                        ) {
                            limitDiagnostic = line.trim();
                        }
                        log.stderr = appendBounded(log.stderr, line);
                    },
                }),
            ),
            instantiateFailed,
        ]);
    } catch (error) {
        throw new EngineUnavailableError(getErrorMessage(error));
    }
    const fs = instance.FS;
    fs.mkdirTree(WORK_DIR);
    const blobs = new Map<string, Blob>();
    for (const [name, input] of commandInputs(payload)) {
        if (input instanceof Blob) {
            blobs.set(name, input);
        } else {
            fs.writeFile(`${WORK_DIR}/${name}`, input, {canOwn: true});
        }
    }
    if (blobs.size > 0) {
        mountBlobs(fs, blobs);
        for (const name of blobs.keys()) {
            fs.symlink(`${BLOB_MOUNT}/${name}`, `${WORK_DIR}/${name}`);
        }
    }
    let fileOutput: ReturnType<typeof mountQpdfFileOutput> | null = null;
    try {
        if (outputFile !== undefined) {
            const handle = await (await opfsFileHandle(outputFile, true)).createSyncAccessHandle();
            fileOutput = mountQpdfFileOutput(fs, handle, FILE_OUTPUT_MOUNT, OUTPUT_NAME);
            fs.symlink(`${FILE_OUTPUT_MOUNT}/${OUTPUT_NAME}`, OUTPUT_PATH);
        } else {
            // The file system grows JavaScript buffers outside Wasm memory, so an
            // output returned as bytes is bounded as it is written, before it can be allocated.
            const write = fs.write.bind(fs);
            fs.write = (stream, buffer, offset, length, position, canOwn) => {
                if (stream.path === OUTPUT_PATH && (position ?? stream.position) + length > BROWSER_QPDF_MAX_INPUT_BYTES) {
                    throw new OutputBudgetError(`qpdf output exceeds ${BROWSER_QPDF_MAX_INPUT_BYTES} bytes`);
                }
                return write(stream, buffer, offset, length, position, canOwn);
            };
        }
        let exitCode: number;
        try {
            exitCode = instance.callMain(commandArgs(payload));
        } catch (error) {
            if (error instanceof OutputBudgetError) {
                // Reported as qpdf's own failure exit, so callers refuse the rewrite.
                return {
                    exitCode: 2,
                    stdout: log.stdout,
                    stderr: appendBounded(log.stderr, error.message),
                    output: null,
                };
            }
            if (fileOutput?.storageError()) {
                throw new QpdfStorageFullError(getErrorMessage(fileOutput.storageError()));
            }
            if (limitDiagnostic !== null || isWasmLimitError(error)) {
                throw new QpdfTooLargeError(
                    `qpdf exceeded WebAssembly memory or single-stream limits: ${limitDiagnostic ?? getErrorMessage(error)}`,
                );
            }
            throw error;
        }
        // qpdf reports a refused write as its own failure; the store's refusal is the cause.
        if (fileOutput?.storageError()) {
            throw new QpdfStorageFullError(getErrorMessage(fileOutput.storageError()));
        }
        // A stream past wasm32 limits can be skipped with exit 3 and a truncated file: refuse it, as desktop does.
        if (limitDiagnostic !== null && exitCode !== 0) {
            throw new QpdfTooLargeError(`qpdf exceeded WebAssembly single-stream or memory limits: ${limitDiagnostic}`);
        }
        const wrote = writes && isQpdfSuccessExitCode(exitCode);
        if (fileOutput) {
            return {
                exitCode,
                stdout: log.stdout,
                stderr: log.stderr,
                outputLength: wrote ? fileOutput.commit() : null,
            };
        }
        return {
            exitCode,
            stdout: log.stdout,
            stderr: log.stderr,
            output: wrote ? fs.readFile(OUTPUT_PATH) : null,
        };
    } finally {
        fileOutput?.discard();
        if (blobs.size > 0) {
            fs.unmount(BLOB_MOUNT);
        }
    }
}

function getErrorCode(error: unknown) {
    if (error instanceof EngineUnavailableError) {
        return BROWSER_QPDF_ENGINE_ERROR_CODES.unavailable;
    }
    if (error instanceof QpdfTooLargeError) {
        return BROWSER_QPDF_ENGINE_ERROR_CODES.tooLarge;
    }
    if (error instanceof QpdfStorageFullError || isStorageQuotaError(error)) {
        return BROWSER_QPDF_ENGINE_ERROR_CODES.storageFull;
    }
    return BROWSER_QPDF_ENGINE_ERROR_CODES.failed;
}

self.addEventListener('message', async (event: MessageEvent<unknown>) => {
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    const request = parseBrowserQpdfEngineRequest(event.data);
    if (request === null) {
        const id = getBrowserPageOpsWorkerRequestId(event.data);
        if (id !== null) {
            self.postMessage({
                id,
                ok: false,
                error: 'Invalid browser qpdf engine request',
            });
        }
        return;
    }
    try {
        const data = await runQpdf(request.payload);
        self.postMessage(
            {
                id: request.id,
                ok: true,
                type: request.type,
                data,
            },
            'output' in data && data.output ? [data.output.buffer as ArrayBuffer] : [],
        );
    } catch (error) {
        const message = getErrorMessage(error);
        self.postMessage({
            id: request.id,
            ok: false,
            error: message,
            errorEnvelope: {
                code: getErrorCode(error),
                message,
            },
        });
    }
});
