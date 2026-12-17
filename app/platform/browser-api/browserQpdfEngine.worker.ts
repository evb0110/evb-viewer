/// <reference lib="webworker" />

import '@app/platform/legacyBrowserBuiltins';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import {
    BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
    BROWSER_QPDF_ENGINE_ERROR_CODES,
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
import { getBrowserPageOpsWorkerRequestId } from '@contracts/browserPageOpsWorker';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import { compileWasmWithDeadline, handlePrecompiledWasmModuleMessage } from '@app/platform/browser/loadWasmWithDeadline';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { mountQpdfFileOutput, type IQpdfFileSystem } from '@app/platform/browser-api/browserQpdfFileSystem';
import {
    getQpdfCheckArgs,
    getQpdfConformanceRepairArgs,
    getQpdfLosslessRewriteArgs,
    getQpdfOptimizeRewriteArgs,
    getQpdfPageCountArgs,
    getQpdfRewriteArgs,
    isQpdfSuccessExitCode,
} from '@pdf-core/qpdfCommands';
import { mountQpdfPositionalFileSystem, type IWasmRangeSource } from '@pdf-core/qpdfPositionalFileSystem';
import { getErrorMessage } from '@app/utils/error';
import { isStorageQuotaError } from '@app/utils/storageQuotaError';
import { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';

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
/** A mounted input Blob threw a host read failure; guest libc received EIO and nothing judged the PDF. */
class QpdfInputReadError extends Error {}
/** A mounted input Blob became unreadable (`NotReadableError`), such as an invalidated OPFS File snapshot. */
class QpdfInputUnreadableError extends QpdfInputReadError {}

function isNotReadableError(error: unknown) {
    return (
        (error instanceof Error || error instanceof DOMException) &&
        (error.name === 'NotReadableError' ||
            Reflect.get(error, 'code') === 'NotReadableError' ||
            error.message.includes('NotReadableError'))
    );
}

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
// Small blocks keep qpdf's sparse seeks cheap. Large reads use bounded slices without evicting those blocks.
const BLOB_BLOCK_BYTES = 64 * 1024;
const BLOB_CACHED_BLOCKS = 32;
const BLOB_SCAN_CHUNK_BYTES = 256 * 1024;

type TQpdfRunPayload = TBrowserQpdfEngineRequest['payload'];

/** Each command line, built here from the request's command and its named options. */
const COMMAND_ARGS: { [K in TBrowserQpdfCommand]: (payload: Extract<TQpdfRunPayload, { command: K }>) => string[] } = {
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

/** Instances this worker bound; each command binds a fresh one. */
let instanceGeneration = 0;

/**
 * Linear memory of one command's instance. The glue exports only `callMain`
 * and `FS`, so the memory object is taken from the instantiation itself.
 * Nothing is retained after the call: the instance is dropped with it.
 */
class QpdfMemoryProbe {
    private memory: WebAssembly.Memory | null = null;
    private peakBytes = 0;

    public bind(instance: WebAssembly.Instance, imports: WebAssembly.Imports) {
        this.memory = findWasmMemory(instance, imports);
        instanceGeneration += 1;
        this.sample();
    }

    public sample() {
        this.peakBytes = Math.max(this.peakBytes, this.memory?.buffer.byteLength ?? 0);
    }

    public read(): IWasmLinearMemorySample {
        this.sample();
        this.memory = null;
        return {
            peakLinearBytes: this.peakBytes,
            retainedLinearBytes: 0,
            generation: instanceGeneration,
            scope: 'qpdf',
        };
    }
}

function findWasmMemory(instance: WebAssembly.Instance, imports: WebAssembly.Imports): WebAssembly.Memory | null {
    for (const value of Object.values(instance.exports)) {
        if (value instanceof WebAssembly.Memory) {
            return value;
        }
    }
    for (const namespace of Object.values(imports)) {
        if (typeof namespace === 'object' && namespace !== null) {
            for (const value of Object.values(namespace)) {
                if (value instanceof WebAssembly.Memory) {
                    return value;
                }
            }
        }
    }
    return null;
}

/**
 * Loads once per worker. The request that starts the load records its
 * download and compile; one that waits records its own wait, and one that
 * finds it ready records zero.
 */
function cached<T>(load: (telemetry: WasmJobCollector | null) => Promise<T>) {
    let pending: Promise<T> | null = null;
    let ready = false;
    return (telemetry: WasmJobCollector | null) => {
        if (pending !== null) {
            if (ready) {
                telemetry?.setIfUnset('compileReadyMs', 0);
            } else if (telemetry !== null) {
                telemetry.begin('compileReadyMs');
                const endWait = () => telemetry.end('compileReadyMs');
                void pending.then(endWait, endWait);
            }
            return pending;
        }
        telemetry?.begin('compileReadyMs');
        const current = load(telemetry).then(
            (loaded) => {
                ready = true;
                return loaded;
            },
            (error: unknown) => {
                // A failed download must not disable the engine for this worker's life.
                pending = null;
                throw new EngineUnavailableError(getErrorMessage(error));
            },
        );
        pending = current;
        const endLoad = () => telemetry?.end('compileReadyMs');
        void current.then(endLoad, endLoad);
        return current;
    };
}

const loadQpdf = cached(async (telemetry) => {
    const [imported, module] = await Promise.all([
        import(/* @vite-ignore */ new URL(browserWasmPath('evb-qpdf.mjs'), self.location.href).href) as Promise<{
            default: TQpdfModuleFactory;
        }>,
        compileWasmWithDeadline(new URL(browserWasmPath('evb-qpdf.wasm'), self.location.href).href, undefined, telemetry),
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
 * Reads `blob` by position. This build has no `WORKERFS`, so reads are synchronous
 * `FileReaderSync` slices: no Blob enters the file system's memory as a whole, and positions past 2 GiB read
 * like any other.
 */
function createBlobSource(
    reader: FileReaderSync,
    blob: Blob,
    sourceId: number,
    telemetry: WasmJobCollector,
    onReadError: (error: unknown) => void,
): IWasmRangeSource {
    const blocks = new Map<number, Uint8Array>();
    const readSlice = (start: number, length: number) => {
        let raw: ArrayBuffer | null = null;
        try {
            raw = reader.readAsArrayBuffer(blob.slice(start, start + length));
        } catch (error) {
            onReadError(error);
            throw error;
        } finally {
            telemetry.physicalRead(raw?.byteLength ?? 0);
        }
        return new Uint8Array(raw);
    };
    const block = (index: number, demandStart: number, demandEnd: number) => {
        let bytes = blocks.get(index);
        if (bytes) {
            blocks.delete(index);
        } else {
            bytes = readSlice(index * BLOB_BLOCK_BYTES, BLOB_BLOCK_BYTES);
            telemetry.readAhead(bytes.byteLength - Math.max(0, Math.min(bytes.byteLength, demandEnd) - demandStart));
            if (blocks.size >= BLOB_CACHED_BLOCKS) {
                blocks.delete(blocks.keys().next().value!);
            }
        }
        blocks.set(index, bytes);
        return bytes;
    };
    return {
        length: blob.size,
        readAt(view, at) {
            let done = 0;
            try {
                if (view.byteLength >= BLOB_SCAN_CHUNK_BYTES) {
                    while (done < view.byteLength) {
                        const bytes = readSlice(at + done, Math.min(view.byteLength - done, BLOB_SCAN_CHUNK_BYTES));
                        if (bytes.byteLength === 0) {
                            break;
                        }
                        view.set(bytes, done);
                        done += bytes.byteLength;
                    }
                    return done;
                }
                while (done < view.byteLength) {
                    const position = at + done;
                    const from = position % BLOB_BLOCK_BYTES;
                    const bytes = block(Math.floor(position / BLOB_BLOCK_BYTES), from, from + view.byteLength - done);
                    const count = Math.min(view.byteLength - done, bytes.byteLength - from);
                    if (count <= 0) {
                        break;
                    }
                    view.set(bytes.subarray(from, from + count), done);
                    done += count;
                }
                return done;
            } finally {
                telemetry.hostReadRange(sourceId, at, done);
            }
        },
    };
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
async function runQpdf(
    payload: TQpdfRunPayload,
    telemetry: WasmJobCollector,
    memory: QpdfMemoryProbe,
): Promise<IBrowserQpdfRunResult | IBrowserQpdfFileRunResult> {
    const writes = !isBrowserQpdfReadOnlyCommand(payload.command);
    const outputFile = 'outputFile' in payload ? payload.outputFile : undefined;
    const engine = await loadQpdf(telemetry);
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
                            .then(() => {
                                telemetry.begin('instantiateMs');
                                return WebAssembly.instantiate(engine.module, imports);
                            })
                            .finally(() => telemetry.end('instantiateMs'))
                            .then((created) => {
                                memory.bind(created, imports);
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
    telemetry.observeIo();
    fs.mkdirTree(WORK_DIR);
    const blobs = new Map<string, Blob>();
    for (const [name, input] of commandInputs(payload)) {
        if (input instanceof Blob) {
            blobs.set(name, input);
        } else {
            fs.writeFile(`${WORK_DIR}/${name}`, input, { canOwn: true });
        }
    }
    let blobMount: ReturnType<typeof mountQpdfPositionalFileSystem> | null = null;
    let sourceReadError: unknown = null;
    const recordSourceReadError = (error: unknown) => {
        sourceReadError ??= error;
    };
    if (blobs.size > 0) {
        const reader = new FileReaderSync();
        blobMount = mountQpdfPositionalFileSystem(fs, {
            mountpoint: BLOB_MOUNT,
            entries: [...blobs].map(([name, blob], sourceId) => ({
                name,
                source: createBlobSource(reader, blob, sourceId, telemetry, recordSourceReadError),
                mtimeMs: blob instanceof File ? blob.lastModified : 0,
            })),
        });
        for (const name of blobs.keys()) {
            fs.symlink(`${BLOB_MOUNT}/${name}`, `${WORK_DIR}/${name}`);
        }
    }
    let fileOutput: ReturnType<typeof mountQpdfFileOutput> | null = null;
    try {
        if (outputFile !== undefined) {
            const handle = await (await opfsFileHandle(outputFile, true)).createSyncAccessHandle();
            fileOutput = mountQpdfFileOutput(fs, handle, FILE_OUTPUT_MOUNT, OUTPUT_NAME, telemetry);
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
        memory.sample();
        try {
            exitCode = instance.callMain(commandArgs(payload));
        } catch (error) {
            if (error instanceof WebAssembly.RuntimeError) {
                telemetry.recordTrap(error);
            }
            memory.sample();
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
            if (sourceReadError !== null) {
                throw isNotReadableError(sourceReadError)
                    ? new QpdfInputUnreadableError(getErrorMessage(sourceReadError))
                    : new QpdfInputReadError(getErrorMessage(sourceReadError));
            }
            if (limitDiagnostic !== null || isWasmLimitError(error)) {
                throw new QpdfTooLargeError(
                    `qpdf exceeded WebAssembly memory or single-stream limits: ${limitDiagnostic ?? getErrorMessage(error)}`,
                );
            }
            throw error;
        }
        memory.sample();
        // qpdf reports a refused write or unreadable source as its own failure; the host I/O error is the cause.
        if (fileOutput?.storageError()) {
            throw new QpdfStorageFullError(getErrorMessage(fileOutput.storageError()));
        }
        if (sourceReadError !== null) {
            throw isNotReadableError(sourceReadError)
                ? new QpdfInputUnreadableError(getErrorMessage(sourceReadError))
                : new QpdfInputReadError(getErrorMessage(sourceReadError));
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
        blobMount?.unmount();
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
    if (error instanceof QpdfInputUnreadableError) {
        return BROWSER_QPDF_ENGINE_ERROR_CODES.inputUnreadable;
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
    const memory = new QpdfMemoryProbe();
    const telemetry = new WasmJobCollector();
    telemetry.begin('executeMs');
    try {
        const data = await runQpdf(request.payload, telemetry, memory);
        telemetry.end('executeMs');
        self.postMessage(
            {
                id: request.id,
                ok: true,
                type: request.type,
                data,
                telemetry: telemetry.summary(),
                memory: memory.read(),
            },
            'output' in data && data.output ? [data.output.buffer as ArrayBuffer] : [],
        );
    } catch (error) {
        telemetry.end('executeMs');
        const message = getErrorMessage(error);
        self.postMessage({
            id: request.id,
            ok: false,
            error: message,
            errorEnvelope: {
                code: getErrorCode(error),
                message,
            },
            telemetry: telemetry.summary(),
            memory: memory.read(),
        });
    }
});
