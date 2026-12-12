import * as fs from 'node:fs';
import {parentPort, workerData, type Transferable} from 'node:worker_threads';
import * as v from 'valibot';
import {hasNativeErrorCode} from '@contracts/nativeErrors';
import {PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS} from '@contracts/nativePdfTextBoxAppearance';
import {PDF_PAGE_IMAGE_REQUEST_SCHEMA} from '@contracts/pdfPageImage';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {assertPdfPageOpsRasterCapabilities} from '@node-runtime/pdfPageOpsRasterCapabilities';
import {
    PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES,
    type IDesktopPageOpsReplyMap,
    type TDesktopPageOpsRequest,
} from '@contracts/desktopPdfPageOps';
import {PDF_VIEWER_DATA_MAX_JSON_BYTES} from '@contracts/pdfViewerData';
import {AppendExtentUnsupportedError} from '@node-runtime/pdfAppendExtents';
import {PdfPageOpsNativeError, type IDesktopPageOpsAppendOutcome, type IDesktopPageOpsHostOptions} from '@node-runtime/pdfPageOpsHost';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsDecodePageImageStaged,
    executeDesktopPageOpsReadPageDisplayListRawJson,
    executeDesktopPageOpsReadViewerDataRawJson,
    executeDesktopPageOpsRenderPageToNetpbm,
    executeDesktopPageOpsRequest,
    loadPdfTileWasmModule,
    type IPdfPageOpsWasmRunner,
    type IRenderPageToNetpbmRequest,
} from '@node-runtime/pdfPageOpsWasmRunner';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {executeDesktopQpdfCommand, loadQpdfModuleFactory, type IExecuteDesktopQpdfOptions} from '@node-runtime/qpdfWasmRunner';
import {getErrorMessage} from '@electron/utils/error';
import {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';

const MAX_PASSWORD_CARRIER_BYTES = 64 * 1024;
const MAX_REQUEST_JSON_BYTES = 64 * 1024 * 1024;
const BOUNDED_JSON_CHUNK_MAX_CHARS = 256 * 1024;
const DISPLAY_LIST_JSON_MAX_CHARS = PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES * 2;
const VIEWER_DATA_JSON_MAX_CHARS = PDF_VIEWER_DATA_MAX_JSON_BYTES * 2;
const QPDF_INLINE_STREAM_THRESHOLD_BYTES = 64 * 1024;
const QPDF_DEFAULT_MAX_STDOUT_BYTES = 16 * 1024 * 1024;
const QPDF_DEFAULT_MAX_STDERR_BYTES = 1 * 1024 * 1024;

function readFsConstants(): typeof fs.constants {
    const constants = (fs as {constants?: typeof fs.constants}).constants;
    if (!constants) {
        throw new Error('node:fs constants are unavailable');
    }
    return constants;
}

function getNoFollowFlag(constants: typeof fs.constants): number {
    return typeof constants.O_NOFOLLOW === 'number' ? constants.O_NOFOLLOW : 0;
}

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

interface IPdfPageOpsWorkerData {
    kind?: 'page-ops';
    wasmModule: WebAssembly.Module;
    wasmPath?: string;
}

function isValidPdfPageTileRequest(raw: unknown): boolean {
    const parsed = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, raw, {abortEarly: true});
    return parsed.success && !('resource' in parsed.output);
}

interface IQpdfWorkerData {
    kind: 'qpdf';
    wasmModule: WebAssembly.Module;
    mjsPath: string;
}

interface IPageOpsRasterCapabilityWorkerData {
    kind: 'page-ops-raster-capability';
    wasmModule: WebAssembly.Module;
}

type TWorkerData = IPdfPageOpsWorkerData | IQpdfWorkerData | IPageOpsRasterCapabilityWorkerData;

interface IQpdfWorkerRequest {
    id: number;
    command: TQpdfCommand;
    options?: IExecuteDesktopQpdfOptions;
    stagedStdoutPath?: string;
    stagedStderrPath?: string;
}

interface IPageOpsWorkerHostOptions extends IDesktopPageOpsHostOptions {
    passwordFilePath?: string;
    passwordByteLength?: number;
    passwordEmpty?: boolean;
    textBoxAppearanceOutputPath?: string;
    pageImageOutputPath?: string;
}

const SCIENTIFIC_NOTATION_EXPANSION_RE = /\d[eE]\+?(\d{2,})/g;

function chunkBoundedRawJson(rawJson: string, maxChars: number, label: string): string[] {
    if (rawJson.length === 0) {
        throw new PdfPageOpsNativeError('native-failure', `evb-pdf-page-ops ${label} reply was empty`);
    }
    if (rawJson.length > maxChars) {
        throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops ${label} reply exceeded ${maxChars} characters`);
    }
    if (rawJson.length >= 64 * 1024) {
        let expandedLength = rawJson.length;
        SCIENTIFIC_NOTATION_EXPANSION_RE.lastIndex = 0;
        let match = SCIENTIFIC_NOTATION_EXPANSION_RE.exec(rawJson);
        while (match !== null) {
            const exponent = Number(match[1]);
            if (exponent >= 10 && exponent <= 20) {
                expandedLength += exponent + 1 - match[0].length;
                if (expandedLength > maxChars) {
                    throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops ${label} reply exceeded ${maxChars} characters`);
                }
            }
            match = SCIENTIFIC_NOTATION_EXPANSION_RE.exec(rawJson);
        }
    }
    const chunks: string[] = [];
    for (let offset = 0; offset < rawJson.length; offset += BOUNDED_JSON_CHUNK_MAX_CHARS) {
        chunks.push(rawJson.slice(offset, offset + BOUNDED_JSON_CHUNK_MAX_CHARS));
    }
    return chunks;
}

interface IPageOpsWorkerMessage {
    id: number;
    kind?: TDesktopPageOpsRequest['kind'] | 'renderPageToNetpbm';
    request?: TDesktopPageOpsRequest;
    renderPageToNetpbm?: IRenderPageToNetpbmRequest;
    requestJsonPath?: string;
    requestJsonByteLength?: number;
    host: IPageOpsWorkerHostOptions;
}

function writeExclusivePrivateFileSync(filePath: string, bytes: Uint8Array): void {
    const fsConstants = readFsConstants();
    const fd = fs.openSync(filePath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | getNoFollowFlag(fsConstants), 0o600);
    try {
        let offset = 0;
        while (offset < bytes.byteLength) {
            const written = fs.writeSync(fd, bytes, offset, bytes.byteLength - offset);
            if (written <= 0) {
                throw new PdfPageOpsNativeError('io', `Short write while staging worker output: ${filePath}`);
            }
            offset += written;
        }
    } catch (error) {
        try {
            fs.unlinkSync(filePath);
        } catch {
            // Best-effort cleanup of partially written staged file.
        }
        throw error;
    } finally {
        try {
            fs.closeSync(fd);
        } catch {
            // Best-effort close on unwind.
        }
    }
}

function readSpilledPageOpsRequestSync(
    filePath: string,
    expectedLength?: number,
    expectedKind?: TDesktopPageOpsRequest['kind'],
): TDesktopPageOpsRequest {
    const fsConstants = readFsConstants();
    let fd: number | null = null;
    try {
        fd = fs.openSync(filePath, fsConstants.O_RDONLY | getNoFollowFlag(fsConstants));
        const st = fs.fstatSync(fd);
        if (!st.isFile()) {
            throw new PdfPageOpsNativeError('invalid-request', 'PageOps request carrier is not a regular file');
        }
        if (st.size <= 0 || st.size > MAX_REQUEST_JSON_BYTES) {
            throw new PdfPageOpsNativeError('too-large', 'PageOps request carrier size is out of bounds');
        }
        if (expectedLength !== undefined && st.size !== expectedLength) {
            throw new PdfPageOpsNativeError('invalid-request', 'PageOps request carrier length does not match request metadata');
        }
        const bytes = Buffer.allocUnsafe(st.size);
        let offset = 0;
        while (offset < bytes.byteLength) {
            const read = fs.readSync(fd, bytes, offset, bytes.byteLength - offset, offset);
            if (read <= 0) {
                throw new PdfPageOpsNativeError('io', 'Short read while reading PageOps request carrier');
            }
            offset += read;
        }
        const parsed: unknown = JSON.parse(bytes.toString('utf8'));
        if (typeof parsed !== 'object' || parsed === null || typeof (parsed as {kind?: unknown}).kind !== 'string') {
            throw new PdfPageOpsNativeError('invalid-request', 'PageOps request carrier contained an invalid request object');
        }
        const request = parsed as TDesktopPageOpsRequest;
        if (expectedKind !== undefined && request.kind !== expectedKind) {
            throw new PdfPageOpsNativeError('invalid-request', 'PageOps request carrier kind does not match request metadata');
        }
        return request;
    } finally {
        if (fd !== null) {
            try {
                fs.closeSync(fd);
            } catch {
                // Best-effort close.
            }
        }
    }
}

function readAndUnlinkPasswordCarrierSync(filePath: string, expectedLength?: number): Uint8Array {
    const fsConstants = readFsConstants();
    let fd: number | null = null;
    try {
        fd = fs.openSync(filePath, fsConstants.O_RDONLY | getNoFollowFlag(fsConstants));
        const st = fs.fstatSync(fd);
        if (!st.isFile()) {
            throw new PdfPageOpsNativeError('invalid-request', 'Password carrier is not a regular file');
        }
        if (st.size <= 0 || st.size > MAX_PASSWORD_CARRIER_BYTES) {
            throw new PdfPageOpsNativeError('invalid-request', 'Password carrier size is out of bounds');
        }
        if (expectedLength !== undefined && st.size !== expectedLength) {
            throw new PdfPageOpsNativeError('invalid-request', 'Password carrier length does not match request metadata');
        }
        const bytes = new Uint8Array(st.size);
        let offset = 0;
        while (offset < bytes.byteLength) {
            const read = fs.readSync(fd, bytes, offset, bytes.byteLength - offset, offset);
            if (read <= 0) {
                bytes.fill(0);
                throw new PdfPageOpsNativeError('io', 'Short read while reading password carrier');
            }
            offset += read;
        }
        return bytes;
    } finally {
        if (fd !== null) {
            try {
                fs.closeSync(fd);
            } catch {
                // Best-effort close.
            }
        }
        try {
            fs.unlinkSync(filePath);
        } catch {
            // Best-effort prompt unlink after consumption.
        }
    }
}

async function probeRasterCapabilities(wasmModule: WebAssembly.Module): Promise<boolean> {
    let runner: IPdfPageOpsWasmRunner | undefined;
    try {
        runner = createPdfPageOpsWasmRunner(wasmModule);
        await assertPdfPageOpsRasterCapabilities(runner);
        return true;
    } catch {
        return false;
    } finally {
        runner?.dispose();
    }
}

const port = parentPort;
if (!port || !workerData || typeof workerData !== 'object' || !('wasmModule' in workerData)) {
    throw new Error('Invalid PDF WASM worker startup payload');
}

const startupData = workerData as TWorkerData;

if (startupData.kind === 'page-ops-raster-capability') {
    port.postMessage({type: 'result', ok: true, data: await probeRasterCapabilities(startupData.wasmModule)});
    port.close();
} else if (startupData.kind === 'qpdf') {
    port.on('message', async ({id, command, options, stagedStdoutPath, stagedStderrPath}: IQpdfWorkerRequest) => {
        // A factory import that fails before execution leaves no instance to sample.
        let memorySample: IWasmLinearMemorySample = {peakLinearBytes: 0, retainedLinearBytes: 0, generation: 0, scope: 'qpdf'};
        const telemetry = new WasmJobCollector();
        telemetry.begin('executeMs');
        try {
            // The loader evicts a rejected import, so the next request retries it.
            const factory = await loadQpdfModuleFactory(startupData.mjsPath);
            const rawData = await executeDesktopQpdfCommand(
                startupData.wasmModule,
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
            if (stagedStdoutPath !== undefined && Buffer.byteLength(stdout, 'utf8') > QPDF_INLINE_STREAM_THRESHOLD_BYTES) {
                const stdoutBytes = encodeBoundedUtf8Stream(stdout, maxStdoutBytes);
                writeExclusivePrivateFileSync(stagedStdoutPath, stdoutBytes);
                stdout = '';
                stdoutFilePath = stagedStdoutPath;
                stdoutByteLength = stdoutBytes.byteLength;
            }
            let stderr = rawData.stderr;
            let stderrFilePath: string | undefined;
            let stderrByteLength: number | undefined;
            if (stagedStderrPath !== undefined && Buffer.byteLength(stderr, 'utf8') > QPDF_INLINE_STREAM_THRESHOLD_BYTES) {
                const stderrBytes = encodeBoundedUtf8Stream(stderr, maxStderrBytes);
                writeExclusivePrivateFileSync(stagedStderrPath, stderrBytes);
                stderr = '';
                stderrFilePath = stagedStderrPath;
                stderrByteLength = stderrBytes.byteLength;
            }
            const data = {
                ...rawData,
                stdout,
                stderr,
                ...(stdoutFilePath === undefined ? {} : {stdoutFilePath, stdoutByteLength}),
                ...(stderrFilePath === undefined ? {} : {stderrFilePath, stderrByteLength}),
            };
            telemetry.end('executeMs');
            port.postMessage({
                id,
                ok: true,
                data,
                ...memorySample,
                telemetry: telemetry.summary(),
            });
        } catch (error) {
            telemetry.end('executeMs');
            const exitCode =
                typeof (error as {exitCode?: unknown})?.exitCode === 'number' ? (error as {exitCode: number}).exitCode : undefined;
            port.postMessage({
                id,
                ok: false,
                error: getErrorMessage(error),
                ...memorySample,
                telemetry: telemetry.summary(),
                ...(hasNativeErrorCode(error) ? {nativeErrorCode: error.code} : {}),
                ...(exitCode === undefined ? {} : {exitCode}),
            });
        }
    });
} else {
    const runner = createPdfPageOpsWasmRunner(startupData.wasmModule, {workerOwnsRetirement: true});
    let cachedTileModulePromise: Promise<WebAssembly.Module> | null = null;
    const loadTileModule = () => {
        if (cachedTileModulePromise === null) {
            const pending = loadPdfTileWasmModule({pageOpsWasmPath: startupData.wasmPath});
            cachedTileModulePromise = pending;
            void pending.catch(() => {
                if (cachedTileModulePromise === pending) {
                    cachedTileModulePromise = null;
                }
            });
        }
        return cachedTileModulePromise;
    };

    port.on(
        'message',
        async ({id, kind, request, renderPageToNetpbm, requestJsonPath, requestJsonByteLength, host}: IPageOpsWorkerMessage) => {
            runner.beginRequestMemorySample();
            const telemetry = new WasmJobCollector();
            runner.attachRequestTelemetry?.(telemetry);
            telemetry.begin('executeMs');
            let resolvedKind = request?.kind ?? kind;
            let passwordBytes: Uint8Array | undefined = request?.kind === 'decrypt' ? request.passwordBytes : undefined;
            const readMemory = () => {
                telemetry.end('executeMs');
                return {
                    ...runner.readWorkerMemoryDisposition(),
                    telemetry: telemetry.summary(),
                };
            };
            try {
                if (kind === 'renderPageToNetpbm' && renderPageToNetpbm !== undefined) {
                    const tileWasmModule = await loadTileModule();
                    const netpbmResult = executeDesktopPageOpsRenderPageToNetpbm(runner, renderPageToNetpbm, {
                        ...host,
                        tileWasmModule,
                    });
                    port.postMessage({
                        id,
                        kind: 'renderPageToNetpbm',
                        ok: true,
                        data: netpbmResult,
                        ...readMemory(),
                    });
                    return;
                }
                let effectiveRequest: TDesktopPageOpsRequest;
                if (typeof requestJsonPath === 'string' && requestJsonPath.length > 0) {
                    effectiveRequest = readSpilledPageOpsRequestSync(
                        requestJsonPath,
                        requestJsonByteLength,
                        kind === 'renderPageToNetpbm' ? undefined : kind,
                    );
                    resolvedKind = effectiveRequest.kind;
                } else if (request !== undefined) {
                    effectiveRequest = request;
                } else {
                    throw new PdfPageOpsNativeError('invalid-request', 'Missing PageOps request payload');
                }
                if (effectiveRequest.kind === 'decrypt') {
                    if (typeof host.passwordFilePath === 'string' && host.passwordFilePath.length > 0) {
                        passwordBytes = readAndUnlinkPasswordCarrierSync(host.passwordFilePath, host.passwordByteLength);
                        effectiveRequest = {...effectiveRequest, passwordBytes};
                    } else if (host.passwordEmpty === true) {
                        passwordBytes = new Uint8Array(0);
                        effectiveRequest = {...effectiveRequest, passwordBytes};
                    }
                }
                let effectiveHost: IPageOpsWorkerHostOptions = host;
                if (effectiveRequest.kind === 'decodePageImage' && isValidPdfPageTileRequest(effectiveRequest.request)) {
                    const tileWasmModule = await loadTileModule();
                    effectiveHost = {...host, tileWasmModule};
                }
                if (effectiveRequest.kind === 'readViewerData') {
                    const rawJson = executeDesktopPageOpsReadViewerDataRawJson(runner, effectiveRequest, effectiveHost);
                    const viewerDataJsonChunks = chunkBoundedRawJson(rawJson, VIEWER_DATA_JSON_MAX_CHARS, 'read-viewer-data');
                    port.postMessage({
                        id,
                        kind: effectiveRequest.kind,
                        ok: true,
                        data: {viewerDataJsonChunks},
                        ...readMemory(),
                    });
                    return;
                }
                if (effectiveRequest.kind === 'readPageDisplayList') {
                    const rawJson = executeDesktopPageOpsReadPageDisplayListRawJson(runner, effectiveRequest, effectiveHost);
                    const displayListJsonChunks = chunkBoundedRawJson(rawJson, DISPLAY_LIST_JSON_MAX_CHARS, 'read-page-display-list');
                    port.postMessage({
                        id,
                        kind: effectiveRequest.kind,
                        ok: true,
                        data: {displayListJsonChunks},
                        ...readMemory(),
                    });
                    return;
                }
                if (
                    effectiveRequest.kind === 'decodePageImage' &&
                    typeof effectiveHost.pageImageOutputPath === 'string' &&
                    effectiveHost.pageImageOutputPath.length > 0
                ) {
                    const staged = executeDesktopPageOpsDecodePageImageStaged(
                        runner,
                        effectiveRequest,
                        effectiveHost,
                        effectiveHost.pageImageOutputPath,
                    );
                    port.postMessage({
                        id,
                        kind: effectiveRequest.kind,
                        ok: true,
                        data: {
                            pixelsPath: staged.written ? effectiveHost.pageImageOutputPath : null,
                            byteLength: staged.byteLength,
                        },
                        ...readMemory(),
                    });
                    return;
                }
                const appendOutcome: IDesktopPageOpsAppendOutcome = {sealed: null};
                const rawData = executeDesktopPageOpsRequest(
                    runner,
                    effectiveRequest,
                    {...effectiveHost, deferAppendReplay: true},
                    appendOutcome,
                );
                // The sealed tail is posted only after the request settled and closed every handle it opened.
                const appendExtent = appendOutcome.sealed === null ? {} : {appendExtent: appendOutcome.sealed};
                if (effectiveRequest.kind === 'textBoxAppearance') {
                    const appearance = rawData as {pdfBytes: Uint8Array<ArrayBuffer>; metadata: unknown};
                    if (typeof host.textBoxAppearanceOutputPath === 'string' && host.textBoxAppearanceOutputPath.length > 0) {
                        if (
                            appearance.pdfBytes.byteLength <= 0 ||
                            appearance.pdfBytes.byteLength > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes
                        ) {
                            throw new RangeError('Native text appearance exceeds the output budget');
                        }
                        writeExclusivePrivateFileSync(host.textBoxAppearanceOutputPath, appearance.pdfBytes);
                        port.postMessage({
                            id,
                            kind: effectiveRequest.kind,
                            ok: true,
                            data: {
                                pdfBytesPath: host.textBoxAppearanceOutputPath,
                                pdfBytesLength: appearance.pdfBytes.byteLength,
                                metadata: appearance.metadata,
                            },
                            ...appendExtent,
                            ...readMemory(),
                        });
                    } else {
                        const transfer: Transferable[] = [appearance.pdfBytes.buffer];
                        port.postMessage(
                            {id, kind: effectiveRequest.kind, ok: true, data: rawData, ...appendExtent, ...readMemory()},
                            transfer,
                        );
                    }
                } else if (effectiveRequest.kind === 'decodePageImage') {
                    const imageResult = rawData as IDesktopPageOpsReplyMap['decodePageImage'];
                    if (imageResult.pixels !== null && imageResult.pixels.buffer instanceof ArrayBuffer) {
                        const transfer: Transferable[] = [imageResult.pixels.buffer];
                        port.postMessage(
                            {id, kind: effectiveRequest.kind, ok: true, data: imageResult, ...appendExtent, ...readMemory()},
                            transfer,
                        );
                    } else {
                        port.postMessage({id, kind: effectiveRequest.kind, ok: true, data: imageResult, ...appendExtent, ...readMemory()});
                    }
                } else {
                    port.postMessage({id, kind: effectiveRequest.kind, ok: true, data: rawData, ...appendExtent, ...readMemory()});
                }
            } catch (error) {
                const memory = readMemory();
                port.postMessage({
                    id,
                    kind: resolvedKind,
                    ok: false,
                    error: getErrorMessage(error),
                    ...memory,
                    ...(error instanceof AppendExtentUnsupportedError ? {appendReplayReady: true} : {}),
                    ...(hasNativeErrorCode(error) ? {nativeErrorCode: error.code} : {}),
                    // A trap discards the instance that held the password without wiping it; retire the worker too.
                    ...(passwordBytes !== undefined && memory.retainedLinearBytes === 0 ? {retireWorker: true} : {}),
                });
            } finally {
                passwordBytes?.fill(0);
                runner.attachRequestTelemetry?.(null);
            }
        },
    );
}
