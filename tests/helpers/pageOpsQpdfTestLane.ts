import { EventEmitter } from 'node:events';
import { closeSync, constants as fsConstants, fstatSync, openSync, readSync, unlinkSync, writeSync } from 'node:fs';
import { Worker } from 'node:worker_threads';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS } from '@contracts/nativePdfTextBoxAppearance';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import {
    setDesktopWasmOpenLaneForTests,
    type IDesktopWasmLaneHandle,
    type TDesktopWasmEngineFamily,
    type TDesktopWasmOpenLane,
} from '@electron/native-tools/desktopWasmWorkerPool';
import type { IDesktopEngineLaneStartDescriptor } from '@electron/utils/desktopEngineHostProtocol';
import { getErrorMessage } from '@electron/utils/error';
import { AppendExtentUnsupportedError } from '@node-runtime/pdfAppendExtents';
import { assertPdfPageOpsRasterCapabilities } from '@node-runtime/pdfPageOpsRasterCapabilities';
import { PdfPageOpsNativeError, type IDesktopPageOpsAppendOutcome, type IDesktopPageOpsHostOptions } from '@node-runtime/pdfPageOpsHost';
import { createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest, type IPdfPageOpsWasmRunner } from '@node-runtime/pdfPageOpsWasmRunner';
import {
    executeDesktopQpdfCommand,
    loadQpdfModuleFactory,
    resolveDesktopQpdfMjsPath,
    type IExecuteDesktopQpdfOptions,
} from '@node-runtime/qpdfWasmRunner';
import { loadVerifiedWasmModule } from '@node-runtime/verifiedWasmLoader';
import type { TQpdfCommand } from '@pdf-core/qpdfCommands';
import { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';

const QPDF_INLINE_STREAM_THRESHOLD_BYTES = 64 * 1024;
const QPDF_DEFAULT_MAX_STDOUT_BYTES = 16 * 1024 * 1024;
const QPDF_DEFAULT_MAX_STDERR_BYTES = 1 * 1024 * 1024;
const MAX_PASSWORD_FILE_BYTES = 64 * 1024;
const MAX_REQUEST_JSON_BYTES = 64 * 1024 * 1024;
const VIEWER_DATA_JSON_CHUNK_MAX_CHARS = 256 * 1024;
const NOFOLLOW_FLAG = typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0;

function encodeBoundedUtf8Stream(text: string, maxBytes: number): Buffer {
    const bytes = Buffer.from(text, 'utf8');
    if (bytes.byteLength <= maxBytes) {
        return bytes;
    }
    let end = Math.max(0, maxBytes);
    while (end > 0 && (bytes[end]! & 0xc0) === 0x80) {
        end -= 1;
    }
    return bytes.subarray(0, end);
}

function writeExclusivePrivateFile(filePath: string, bytes: Uint8Array) {
    const fd = openSync(filePath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | NOFOLLOW_FLAG, 0o600);
    try {
        let offset = 0;
        while (offset < bytes.byteLength) {
            const written = writeSync(fd, bytes, offset, bytes.byteLength - offset);
            if (written <= 0) {
                throw new PdfPageOpsNativeError('io', 'Short write while staging worker payload');
            }
            offset += written;
        }
    } catch (error) {
        try {
            unlinkSync(filePath);
        } catch {
            // Best-effort cleanup.
        }
        throw error;
    } finally {
        closeSync(fd);
    }
}

function readAndUnlinkPasswordFile(passwordFilePath: string, expectedByteLength?: number): Uint8Array {
    let fd: number | null = null;
    try {
        fd = openSync(passwordFilePath, fsConstants.O_RDONLY | NOFOLLOW_FLAG);
        const st = fstatSync(fd);
        if (!st.isFile() || st.size <= 0 || st.size > MAX_PASSWORD_FILE_BYTES) {
            throw new PdfPageOpsNativeError('invalid-request', 'Invalid decrypt password carrier file');
        }
        if (expectedByteLength !== undefined && st.size !== expectedByteLength) {
            throw new PdfPageOpsNativeError('invalid-request', 'Decrypt password carrier length mismatch');
        }
        const buffer = new Uint8Array(st.size);
        let offset = 0;
        while (offset < st.size) {
            const bytesRead = readSync(fd, buffer, offset, st.size - offset, offset);
            if (bytesRead <= 0) {
                buffer.fill(0);
                throw new PdfPageOpsNativeError('io', 'Unexpected EOF reading decrypt password carrier file');
            }
            offset += bytesRead;
        }
        return buffer;
    } finally {
        if (fd !== null) {
            try {
                closeSync(fd);
            } catch {
                // Ignore close failure.
            }
        }
        try {
            unlinkSync(passwordFilePath);
        } catch {
            // Best-effort prompt removal.
        }
    }
}

function readSpilledRequestJson(
    requestJsonPath: string,
    expectedByteLength?: number,
    expectedKind?: TDesktopPageOpsRequest['kind'],
): TDesktopPageOpsRequest {
    let fd: number | null = null;
    try {
        fd = openSync(requestJsonPath, fsConstants.O_RDONLY | NOFOLLOW_FLAG);
        const st = fstatSync(fd);
        if (!st.isFile() || st.size <= 0 || st.size > MAX_REQUEST_JSON_BYTES) {
            throw new PdfPageOpsNativeError('too-large', 'Invalid spilled PageOps request file');
        }
        if (expectedByteLength !== undefined && st.size !== expectedByteLength) {
            throw new PdfPageOpsNativeError('invalid-request', 'Spilled PageOps request length mismatch');
        }
        const buffer = Buffer.allocUnsafe(st.size);
        let offset = 0;
        while (offset < st.size) {
            const bytesRead = readSync(fd, buffer, offset, st.size - offset, offset);
            if (bytesRead <= 0) {
                throw new PdfPageOpsNativeError('io', 'Unexpected EOF reading spilled PageOps request file');
            }
            offset += bytesRead;
        }
        const parsed = JSON.parse(buffer.toString('utf8')) as TDesktopPageOpsRequest;
        if (expectedKind !== undefined && parsed.kind !== expectedKind) {
            throw new PdfPageOpsNativeError('invalid-request', 'Spilled PageOps request kind mismatch');
        }
        return parsed;
    } finally {
        if (fd !== null) {
            try {
                closeSync(fd);
            } catch {
                // Ignore close failure.
            }
        }
    }
}

interface IPageOpsWireMessage {
    id: number;
    kind?: TDesktopPageOpsRequest['kind'];
    request?: TDesktopPageOpsRequest;
    requestJsonPath?: string;
    requestJsonByteLength?: number;
    host: IDesktopPageOpsHostOptions & {
        passwordFilePath?: string;
        passwordByteLength?: number;
        passwordEmpty?: boolean;
        textBoxAppearanceOutputPath?: string;
    };
}

interface IQpdfWireMessage {
    id: number;
    command: TQpdfCommand;
    options?: IExecuteDesktopQpdfOptions;
    stagedStdoutPath?: string;
    stagedStderrPath?: string;
}

/**
 * Node-only test lane implementing the `IDesktopWasmLaneHandle` contract in-process
 * for unit and integration tests that exercise real PageOps or QPDF WASM without
 * spawning an Electron `utilityProcess`.
 */
export function createPageOpsQpdfTestLane(): TDesktopWasmOpenLane {
    return (_family: TDesktopWasmEngineFamily, start: IDesktopEngineLaneStartDescriptor): IDesktopWasmLaneHandle => {
        const emitter = new EventEmitter();
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;
        let failure: Error | undefined;
        let disposed = false;

        let compiledModule: WebAssembly.Module | null = null;
        let qpdfMjsPath: string | null = null;
        let pageOpsRunner: IPdfPageOpsWasmRunner | null = null;
        let rasterCapabilitiesMode = false;

        const finishExit = (code: number) => {
            if (exited) {
                return;
            }
            exited = true;
            disposed = true;
            pageOpsRunner?.dispose();
            pageOpsRunner = null;
            exitDeferred.resolve(code);
            emitter.emit('exit', code);
        };

        const ready = (async () => {
            const wasm = start.wasm;
            if (!wasm) {
                throw new Error(`Missing WASM descriptor for test lane kind "${start.kind}"`);
            }
            const compiled = await loadVerifiedWasmModule({
                role: wasm.role,
                filePath: wasm.filePath,
                expectedSha256: wasm.expectedSha256,
                expectedFileIdentity: wasm.expectedFileIdentity,
                cache: wasm.cache ?? true,
            });
            if (disposed) {
                return;
            }
            compiledModule = compiled.module;
            const workerKind = start.workerData?.kind;
            if (workerKind === 'page-ops-raster-capability') {
                rasterCapabilitiesMode = true;
                queueMicrotask(() => {
                    void (async () => {
                        if (exited || !compiledModule) {
                            return;
                        }
                        let probeRunner: IPdfPageOpsWasmRunner | undefined;
                        try {
                            probeRunner = createPdfPageOpsWasmRunner(compiledModule);
                            await assertPdfPageOpsRasterCapabilities(probeRunner);
                            emitter.emit('message', { type: 'result', ok: true, data: true });
                        } catch {
                            emitter.emit('message', { type: 'result', ok: true, data: false });
                        } finally {
                            probeRunner?.dispose();
                            finishExit(0);
                        }
                    })();
                });
                return;
            }
            if (start.kind === 'pdf-qpdf') {
                qpdfMjsPath =
                    typeof start.workerData?.mjsPath === 'string' ? start.workerData.mjsPath : resolveDesktopQpdfMjsPath(wasm.filePath);
                return;
            }
            pageOpsRunner = createPdfPageOpsWasmRunner(compiled.module, { workerOwnsRetirement: true });
        })().catch((error) => {
            failure = error instanceof Error ? error : new Error(String(error));
            if (!exited && emitter.listenerCount('error') > 0) {
                emitter.emit('error', failure);
            }
            finishExit(1);
            throw failure;
        });

        // Prevent unhandled rejection when caller awaits ready later or terminates early.
        void ready.catch(() => {});

        const handle: IDesktopWasmLaneHandle = {
            ready,
            get failure() {
                return failure;
            },
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage(message: unknown) {
                if (exited || rasterCapabilitiesMode) {
                    return;
                }
                queueMicrotask(() => {
                    void (async () => {
                        if (exited) {
                            return;
                        }
                        if (start.kind === 'pdf-qpdf') {
                            const { id, command, options, stagedStdoutPath, stagedStderrPath } = message as IQpdfWireMessage;
                            let memorySample: IWasmLinearMemorySample = {
                                peakLinearBytes: 0,
                                retainedLinearBytes: 0,
                                generation: 0,
                                scope: 'qpdf',
                            };
                            const telemetry = new WasmJobCollector();
                            telemetry.begin('executeMs');
                            try {
                                if (!compiledModule || !qpdfMjsPath) {
                                    throw new Error('QPDF test lane not initialized');
                                }
                                const factory = await loadQpdfModuleFactory(qpdfMjsPath);
                                const rawData = await executeDesktopQpdfCommand(
                                    compiledModule,
                                    factory,
                                    command,
                                    options,
                                    (sample) => {
                                        memorySample = sample;
                                    },
                                    telemetry,
                                );
                                const maxStdoutBytes = options?.maxStdoutBytes ?? QPDF_DEFAULT_MAX_STDOUT_BYTES;
                                const maxStderrBytes = options?.maxStderrBytes ?? QPDF_DEFAULT_MAX_STDERR_BYTES;
                                let stdout = rawData.stdout;
                                let stdoutFilePath: string | undefined;
                                let stdoutByteLength: number | undefined;
                                if (
                                    stagedStdoutPath !== undefined &&
                                    Buffer.byteLength(stdout, 'utf8') > QPDF_INLINE_STREAM_THRESHOLD_BYTES
                                ) {
                                    const stdoutBytes = encodeBoundedUtf8Stream(stdout, maxStdoutBytes);
                                    writeExclusivePrivateFile(stagedStdoutPath, stdoutBytes);
                                    stdout = '';
                                    stdoutFilePath = stagedStdoutPath;
                                    stdoutByteLength = stdoutBytes.byteLength;
                                }
                                let stderr = rawData.stderr;
                                let stderrFilePath: string | undefined;
                                let stderrByteLength: number | undefined;
                                if (
                                    stagedStderrPath !== undefined &&
                                    Buffer.byteLength(stderr, 'utf8') > QPDF_INLINE_STREAM_THRESHOLD_BYTES
                                ) {
                                    const stderrBytes = encodeBoundedUtf8Stream(stderr, maxStderrBytes);
                                    writeExclusivePrivateFile(stagedStderrPath, stderrBytes);
                                    stderr = '';
                                    stderrFilePath = stagedStderrPath;
                                    stderrByteLength = stderrBytes.byteLength;
                                }
                                telemetry.end('executeMs');
                                emitter.emit('message', {
                                    id,
                                    ok: true,
                                    data: {
                                        ...rawData,
                                        stdout,
                                        stderr,
                                        ...(stdoutFilePath === undefined ? {} : { stdoutFilePath, stdoutByteLength }),
                                        ...(stderrFilePath === undefined ? {} : { stderrFilePath, stderrByteLength }),
                                    },
                                    ...memorySample,
                                    telemetry: telemetry.summary(),
                                });
                            } catch (error) {
                                telemetry.end('executeMs');
                                const exitCode =
                                    typeof (error as { exitCode?: unknown })?.exitCode === 'number'
                                        ? (error as { exitCode: number }).exitCode
                                        : undefined;
                                emitter.emit('message', {
                                    id,
                                    ok: false,
                                    error: getErrorMessage(error),
                                    ...memorySample,
                                    telemetry: telemetry.summary(),
                                    ...(hasNativeErrorCode(error) ? { nativeErrorCode: error.code } : {}),
                                    ...(exitCode === undefined ? {} : { exitCode }),
                                });
                            }
                            return;
                        }

                        const {
                            id,
                            kind: wireKind,
                            request: wireRequest,
                            requestJsonPath,
                            requestJsonByteLength,
                            host: wireHost,
                        } = message as IPageOpsWireMessage;
                        let resolvedKind = wireRequest?.kind ?? wireKind;
                        if (!pageOpsRunner) {
                            emitter.emit('message', { id, ok: false, kind: resolvedKind, error: 'PageOps test lane not initialized' });
                            return;
                        }
                        pageOpsRunner.beginRequestMemorySample();
                        const telemetry = new WasmJobCollector();
                        pageOpsRunner.attachRequestTelemetry?.(telemetry);
                        telemetry.begin('executeMs');
                        let passwordBytes: Uint8Array | undefined;
                        const readMemory = () => {
                            telemetry.end('executeMs');
                            return {
                                ...pageOpsRunner!.readWorkerMemoryDisposition(),
                                telemetry: telemetry.summary(),
                            };
                        };
                        try {
                            let effectiveRequest: TDesktopPageOpsRequest;
                            if (typeof requestJsonPath === 'string' && requestJsonPath.length > 0) {
                                effectiveRequest = readSpilledRequestJson(requestJsonPath, requestJsonByteLength, wireKind);
                                resolvedKind = effectiveRequest.kind;
                            } else if (wireRequest !== undefined) {
                                effectiveRequest = wireRequest;
                            } else {
                                throw new PdfPageOpsNativeError('invalid-request', 'Missing PageOps request payload');
                            }
                            if (effectiveRequest.kind === 'decrypt') {
                                if (typeof wireHost.passwordFilePath === 'string' && wireHost.passwordFilePath.length > 0) {
                                    passwordBytes = readAndUnlinkPasswordFile(wireHost.passwordFilePath, wireHost.passwordByteLength);
                                    effectiveRequest = { ...effectiveRequest, passwordBytes };
                                } else if (wireHost.passwordEmpty === true) {
                                    passwordBytes = new Uint8Array(0);
                                    effectiveRequest = { ...effectiveRequest, passwordBytes };
                                }
                            }
                            const appendOutcome: IDesktopPageOpsAppendOutcome = { sealed: null };
                            const rawData = executeDesktopPageOpsRequest(
                                pageOpsRunner,
                                effectiveRequest,
                                { ...wireHost, deferAppendReplay: true },
                                appendOutcome,
                            );
                            const appendExtent = appendOutcome.sealed === null ? {} : { appendExtent: appendOutcome.sealed };
                            let data: unknown = rawData;
                            if (effectiveRequest.kind === 'readViewerData') {
                                // Like pdfPageOpsWorker, send viewer data as bounded JSON text chunks.
                                const serialized = JSON.stringify(rawData);
                                const viewerDataJsonChunks: string[] = [];
                                for (let offset = 0; offset < serialized.length; offset += VIEWER_DATA_JSON_CHUNK_MAX_CHARS) {
                                    viewerDataJsonChunks.push(serialized.slice(offset, offset + VIEWER_DATA_JSON_CHUNK_MAX_CHARS));
                                }
                                data = { viewerDataJsonChunks };
                            }
                            if (effectiveRequest.kind === 'ocrTextVisibility') {
                                // Like pdfPageOpsWorker, send the visibility report as bounded JSON text chunks.
                                const serialized = JSON.stringify(rawData);
                                const reportJsonChunks: string[] = [];
                                for (let offset = 0; offset < serialized.length; offset += VIEWER_DATA_JSON_CHUNK_MAX_CHARS) {
                                    reportJsonChunks.push(serialized.slice(offset, offset + VIEWER_DATA_JSON_CHUNK_MAX_CHARS));
                                }
                                data = { reportJsonChunks };
                            }
                            if (effectiveRequest.kind === 'readCatalog' || effectiveRequest.kind === 'readCatalogWithMutations') {
                                // Like pdfPageOpsWorker, send the catalog as bounded JSON text chunks.
                                const serialized = JSON.stringify(rawData);
                                const catalogJsonChunks: string[] = [];
                                for (let offset = 0; offset < serialized.length; offset += VIEWER_DATA_JSON_CHUNK_MAX_CHARS) {
                                    catalogJsonChunks.push(serialized.slice(offset, offset + VIEWER_DATA_JSON_CHUNK_MAX_CHARS));
                                }
                                data = { catalogJsonChunks };
                            }
                            if (
                                effectiveRequest.kind === 'textBoxAppearance' &&
                                typeof wireHost.textBoxAppearanceOutputPath === 'string' &&
                                wireHost.textBoxAppearanceOutputPath.length > 0
                            ) {
                                const appearance = rawData as { pdfBytes: Uint8Array; metadata: unknown };
                                if (
                                    appearance.pdfBytes.byteLength <= 0 ||
                                    appearance.pdfBytes.byteLength > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes
                                ) {
                                    throw new RangeError('Native text appearance exceeds the output budget');
                                }
                                writeExclusivePrivateFile(wireHost.textBoxAppearanceOutputPath, appearance.pdfBytes);
                                data = {
                                    pdfBytesPath: wireHost.textBoxAppearanceOutputPath,
                                    pdfBytesLength: appearance.pdfBytes.byteLength,
                                    metadata: appearance.metadata,
                                };
                            }
                            emitter.emit('message', {
                                id,
                                kind: effectiveRequest.kind,
                                ok: true,
                                data,
                                ...appendExtent,
                                ...readMemory(),
                            });
                        } catch (error) {
                            const memory = readMemory();
                            emitter.emit('message', {
                                id,
                                kind: resolvedKind,
                                ok: false,
                                error: getErrorMessage(error),
                                ...memory,
                                ...(error instanceof AppendExtentUnsupportedError ? { appendReplayReady: true } : {}),
                                ...(hasNativeErrorCode(error) ? { nativeErrorCode: error.code } : {}),
                                ...(passwordBytes !== undefined && memory.retainedLinearBytes === 0 ? { retireWorker: true } : {}),
                            });
                        } finally {
                            passwordBytes?.fill(0);
                            pageOpsRunner?.attachRequestTelemetry?.(null);
                        }
                    })();
                });
            },
            async terminate() {
                finishExit(0);
                return 0;
            },
            on(event, listener) {
                emitter.on(event, listener);
                return handle;
            },
            once(event, listener) {
                emitter.once(event, listener);
                return handle;
            },
            off(event, listener) {
                emitter.off(event, listener);
                return handle;
            },
            removeAllListeners(event) {
                emitter.removeAllListeners(event);
                return handle;
            },
        };

        return handle;
    };
}

/**
 * Node-only real-worker lane implementing `IDesktopWasmLaneHandle` over a built
 * `pdf-page-ops-worker` bundle without spawning an Electron `utilityProcess`.
 */
export function createBuiltWorkerPageOpsQpdfTestLane(options: {
    workerPath: string;
    onMessage?: (message: unknown) => void;
}): TDesktopWasmOpenLane {
    return (_family: TDesktopWasmEngineFamily, start: IDesktopEngineLaneStartDescriptor): IDesktopWasmLaneHandle => {
        const emitter = new EventEmitter();
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;
        let terminated = false;
        let failure: Error | undefined;
        let worker: Worker | null = null;
        const pendingMessages: unknown[] = [];

        const finishExit = (code: number) => {
            if (exited) {
                return;
            }
            exited = true;
            pendingMessages.length = 0;
            exitDeferred.resolve(code);
            emitter.emit('exit', code);
        };

        const ready = (async () => {
            const wasm = start.wasm;
            if (!wasm) {
                throw new Error(`Missing WASM descriptor for worker lane kind "${start.kind}"`);
            }
            const compiled = await loadVerifiedWasmModule({
                role: wasm.role,
                filePath: wasm.filePath,
                expectedSha256: wasm.expectedSha256,
                expectedFileIdentity: wasm.expectedFileIdentity,
                cache: wasm.cache ?? true,
            });
            if (terminated || exited) {
                finishExit(0);
                return;
            }
            const spawned = new Worker(options.workerPath, {
                workerData: {
                    ...(start.workerData ?? {}),
                    wasmModule: compiled.module,
                },
                ...(start.resourceLimits !== undefined ? { resourceLimits: start.resourceLimits } : {}),
            });
            worker = spawned;
            spawned.on('message', (message: unknown) => {
                if (exited) {
                    return;
                }
                options.onMessage?.(message);
                emitter.emit('message', message);
            });
            spawned.on('error', (error: unknown) => {
                const normalized = error instanceof Error ? error : new Error(String(error));
                failure ??= normalized;
                if (!exited && emitter.listenerCount('error') > 0) {
                    emitter.emit('error', normalized);
                }
            });
            spawned.on('exit', (code: number) => {
                finishExit(code);
            });
            for (const queued of pendingMessages.splice(0)) {
                if (!exited && !terminated) {
                    spawned.postMessage(queued);
                }
            }
        })().catch((error) => {
            failure = error instanceof Error ? error : new Error(String(error));
            if (!exited && emitter.listenerCount('error') > 0) {
                emitter.emit('error', failure);
            }
            finishExit(1);
            throw failure;
        });

        void ready.catch(() => {});

        const handle: IDesktopWasmLaneHandle = {
            ready,
            get failure() {
                return failure;
            },
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage(message: unknown) {
                if (exited || terminated) {
                    return;
                }
                if (worker === null) {
                    pendingMessages.push(message);
                    return;
                }
                worker.postMessage(message);
            },
            async terminate() {
                terminated = true;
                pendingMessages.length = 0;
                if (exited) {
                    return exitDeferred.promise;
                }
                if (worker !== null) {
                    try {
                        await worker.terminate();
                    } catch {
                        // Exit event settles the lane lifecycle.
                    }
                    return exitDeferred.promise;
                }
                finishExit(0);
                return exitDeferred.promise;
            },
            on(event, listener) {
                emitter.on(event, listener);
                return handle;
            },
            once(event, listener) {
                emitter.once(event, listener);
                return handle;
            },
            off(event, listener) {
                emitter.off(event, listener);
                return handle;
            },
            removeAllListeners(event) {
                emitter.removeAllListeners(event);
                return handle;
            },
            ref() {
                worker?.ref();
            },
            unref() {
                worker?.unref();
            },
        };

        return handle;
    };
}

/** Installs the Node in-process test lane for PageOps & QPDF and returns a cleanup callback. */
export function installPageOpsQpdfTestLane(): () => void {
    setDesktopWasmOpenLaneForTests(createPageOpsQpdfTestLane());
    return () => {
        setDesktopWasmOpenLaneForTests(null);
    };
}
