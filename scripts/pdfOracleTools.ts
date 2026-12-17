import { randomUUID } from 'node:crypto';
import { spawn, type ChildProcess } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { open, rename, rm } from 'node:fs/promises';
import { basename, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { readDesktopWasmPins } from './desktopWasmManifest.mjs';
import {
    findExternalExecutableOnPath,
    isBundledPopplerResourcePath,
    isExternalPdfOracleTool,
    resolveExternalPdfOracle,
} from './externalPdfOracle.mjs';
import { assertNever } from '@contracts/assertNever';
import { PDF_PAGE_IMAGE_MAX_PIXELS, type TPdfPageTileRequest } from '@contracts/pdfPageImage';
import type { TPdfRasterLayerPolicy } from '@contracts/pdfRasterJob';
import { PDF_VIEWER_DATA_MAX_JSON_BYTES } from '@contracts/pdfViewerData';
import { SCAN_CLEANUP_MAX_BILEVEL_PIXELS, SCAN_CLEANUP_MAX_DIMENSION_PX } from '@evb/scan-cleanup/core/policy/effectiveOptions';
import { writePngFromPpm } from '@evb/scan-cleanup/core/rasterLayerDimensions';
import { resolvePdfPageOpsWasmPath, resolvePdfTileWasmPath } from '@node-runtime/pdfPageOpsHost';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsRequest,
    loadPdfPageOpsWasmModule,
    loadPdfTileWasmModule,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import { readExpectedDesktopWasmSha256 } from '@node-runtime/verifiedWasmLoader';
import { normalizePdfPageRotation, normalizePdfUserUnit } from '@pdf-core/popplerPageGeometry';
import { buildQpdfCommandArgs } from '@pdf-core/qpdfCommands';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import { runScanCleanupEngineManifest as runElectronScanCleanupEngineManifest } from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {
    setScanCleanupEngineLaneOpenerForTests,
    type TScanCleanupEngineLaneOpener,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import { createScanCleanupEngineHostAdapter } from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import {
    createDesktopEngineHostController,
    type IDesktopEngineHostController,
    type IDesktopEngineUtilityProcess,
} from '@electron/utils/desktopEngineHostClient';
import {
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    serializeDesktopEngineError,
    type IDesktopEngineGroupAdapter,
    type IDesktopEngineGroupLaneInstance,
    type TDesktopEngineHostEvent,
} from '@electron/utils/desktopEngineHostProtocol';
import type {
    IScanCleanupProcessResult,
    TScanCleanupRenderPage,
    IScanCleanupRunCommandOptions,
    TScanCleanupRunPageOps,
    TScanCleanupRunQpdf,
} from '@evb/scan-cleanup/core/types';

class InProcessCliScanCleanupUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    readonly pid = process.pid;
    private readonly adapter: IDesktopEngineGroupAdapter;
    private readonly bundleDir: string;
    private readonly lanes = new Map<number, { controller: IDesktopEngineGroupLaneInstance; exited: boolean }>();
    private exited = false;

    constructor(adapter: IDesktopEngineGroupAdapter, bundleDir: string) {
        super();
        this.adapter = adapter;
        this.bundleDir = bundleDir;
    }

    private emitEvent(event: TDesktopEngineHostEvent): void {
        if (this.exited) {
            return;
        }
        const decoded = decodeDesktopEngineHostEvent(event);
        if (!decoded) {
            throw new Error(`Invalid host event emitted by CLI scan-cleanup adapter: ${JSON.stringify(event)}`);
        }
        this.emit('message', decoded);
    }

    postMessage(rawRequest: unknown): void {
        if (this.exited) {
            return;
        }
        const request = decodeDesktopEngineHostRequest(rawRequest);
        if (!request) {
            throw new Error('Invalid host request sent to CLI scan-cleanup adapter');
        }
        switch (request.type) {
            case 'start': {
                const laneId = request.lane;
                let exited = false;
                try {
                    const instance = this.adapter.startLane({
                        family: 'scan-cleanup',
                        lane: laneId,
                        start: request.start,
                        hostDir: this.bundleDir,
                        resolveWorkerPath: (bundleId) => join(this.bundleDir, WORKER_BUNDLES_BY_ID[bundleId].fileName),
                        callbacks: {
                            emitReady: (details) => {
                                if (!exited) {
                                    this.emitEvent({ type: 'ready', lane: laneId, ...(details !== undefined ? { details } : {}) });
                                }
                            },
                            emitReply: (message, opts) => {
                                if (!exited) {
                                    this.emitEvent({
                                        type: 'reply',
                                        lane: laneId,
                                        ...(opts?.requestId !== undefined ? { requestId: opts.requestId } : {}),
                                        ...(opts?.progress !== undefined ? { progress: opts.progress } : {}),
                                        message,
                                    });
                                }
                            },
                            emitError: (error, opts) => {
                                if (!exited) {
                                    this.emitEvent({
                                        type: 'error',
                                        lane: laneId,
                                        ...(opts?.requestId !== undefined ? { requestId: opts.requestId } : {}),
                                        error: serializeDesktopEngineError(error),
                                    });
                                }
                            },
                            emitExited: (code) => {
                                if (exited) {
                                    return;
                                }
                                exited = true;
                                const registered = this.lanes.get(laneId);
                                if (registered) {
                                    registered.exited = true;
                                    this.lanes.delete(laneId);
                                }
                                this.emitEvent({ type: 'exited', lane: laneId, code });
                            },
                        },
                    });
                    if (instance instanceof Promise) {
                        throw new Error('CLI scan-cleanup adapter startLane should return synchronously');
                    }
                    if (!exited) {
                        this.lanes.set(laneId, {
                            controller: instance,
                            exited: false,
                        });
                    }
                } catch (error) {
                    this.emitEvent({ type: 'error', lane: laneId, error: serializeDesktopEngineError(error) });
                    this.emitEvent({ type: 'exited', lane: laneId, code: 1 });
                }
                return;
            }
            case 'run': {
                const entry = this.lanes.get(request.lane);
                if (entry && !entry.exited) {
                    entry.controller.run(request.message, request.requestId !== undefined ? { requestId: request.requestId } : undefined);
                }
                return;
            }
            case 'cancel': {
                const entry = this.lanes.get(request.lane);
                if (entry && !entry.exited) {
                    entry.controller.cancel?.({
                        ...(request.requestId !== undefined ? { requestId: request.requestId } : {}),
                        ...(request.reason !== undefined ? { reason: request.reason } : {}),
                        ...(request.message !== undefined ? { message: request.message } : {}),
                    });
                }
                return;
            }
            case 'end': {
                const entry = this.lanes.get(request.lane);
                if (!entry) {
                    this.emitEvent({ type: 'exited', lane: request.lane, code: 1 });
                    return;
                }
                void entry.controller.terminate();
                return;
            }
            case 'shutdown': {
                const pending = Array.from(this.lanes.values(), (entry) => entry.controller.terminate());
                void Promise.allSettled(pending).finally(() => this.finishExit(0));
                return;
            }
            default:
                assertNever(request, 'Unexpected desktop engine host request');
        }
    }

    private finishExit(code: number): void {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.lanes.clear();
        this.emit('exit', code);
    }

    kill(): boolean {
        const pending = Array.from(this.lanes.values(), (entry) => entry.controller.terminate());
        void Promise.allSettled(pending).finally(() => this.finishExit(15));
        return true;
    }
}

let cliScanCleanupHostController: IDesktopEngineHostController | null = null;

function getCliScanCleanupHostController() {
    if (cliScanCleanupHostController !== null) {
        return cliScanCleanupHostController;
    }
    const bundleDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist-electron');
    const adapter = createScanCleanupEngineHostAdapter();
    const controller = createDesktopEngineHostController({
        family: 'scan-cleanup',
        hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
        fork() {
            const child = new InProcessCliScanCleanupUtilityChild(adapter, bundleDir);
            queueMicrotask(() => child.emit('spawn'));
            return child;
        },
    });
    cliScanCleanupHostController = controller;
    return controller;
}

/** Also used by the standalone OCR quality runner, which bundles its own copy of the engine client. */
export const openCliScanCleanupLane: TScanCleanupEngineLaneOpener = (start, options) =>
    getCliScanCleanupHostController().openLane(start, options);

/**
 * Node CLI wrapper for Scan Cleanup manifest execution. Explicitly installs an
 * in-process adapter host controller because standalone Node lacks
 * `electron.utilityProcess`.
 */
export const runScanCleanupEngineManifest: typeof runElectronScanCleanupEngineManifest = (...args) => {
    setScanCleanupEngineLaneOpenerForTests(openCliScanCleanupLane);
    return runElectronScanCleanupEngineManifest(...args);
};

function terminateCliChild(child: ChildProcess) {
    const pid = child.pid;
    if (typeof pid !== 'number' || pid < 1) {
        child.kill('SIGTERM');
        return;
    }
    try {
        if (process.platform === 'win32') {
            child.kill('SIGTERM');
        } else {
            process.kill(-pid, 'SIGTERM');
        }
    } catch {
        child.kill('SIGTERM');
    }
    setTimeout(() => {
        if (child.exitCode === null && child.signalCode === null) {
            try {
                if (process.platform === 'win32') {
                    child.kill('SIGKILL');
                } else {
                    process.kill(-pid, 'SIGKILL');
                }
            } catch {
                child.kill('SIGKILL');
            }
        }
    }, 1_500).unref();
}

const cliPageOpsRunners = new Map<string, Promise<IPdfPageOpsWasmRunner>>();

async function loadCliVerifiedPageOpsWasmModule(wasmPath: string, expectedSha256?: string): Promise<WebAssembly.Module> {
    const verifiedSha256 = readExpectedDesktopWasmSha256('page-ops', {
        explicit: expectedSha256,
        stagedArtifactId: 'pdf-page-ops',
    });
    return loadPdfPageOpsWasmModule(wasmPath, undefined, verifiedSha256);
}

function getCliPageOpsRunner(wasmPath: string) {
    let runnerPromise = cliPageOpsRunners.get(wasmPath);
    if (!runnerPromise) {
        runnerPromise = loadCliVerifiedPageOpsWasmModule(wasmPath).then((mod) => createPdfPageOpsWasmRunner(mod));
        const pending = runnerPromise;
        void pending.catch(() => {
            if (cliPageOpsRunners.get(wasmPath) === pending) {
                cliPageOpsRunners.delete(wasmPath);
            }
        });
        cliPageOpsRunners.set(wasmPath, runnerPromise);
    }
    return runnerPromise;
}

/** The CLI's PageOps port: one typed request on an in-process runner for the PageOps WASM at `wasmPath`. */
export const runCliPageOps: TScanCleanupRunPageOps = async (wasmPath, request, options) => {
    options?.signal?.throwIfAborted();
    const runner = await getCliPageOpsRunner(wasmPath);
    options?.signal?.throwIfAborted();
    const result = executeDesktopPageOpsRequest(runner, request);
    options?.signal?.throwIfAborted();
    return result;
};

/** The CLI's qpdf port: the named command becomes argv for the OS qpdf at `qpdfBinary`. */
export const runCliQpdf: TScanCleanupRunQpdf = (qpdfBinary, command, options) =>
    runCliNativeToolCommand(
        qpdfBinary,
        buildQpdfCommandArgs(command, { input: (path) => path, output: 'outputPath' in command ? command.outputPath : '' }),
        options,
    );

export async function runCliNativeToolCommand(
    command: string,
    args: string[],
    options: IScanCleanupRunCommandOptions = {},
): Promise<IScanCleanupProcessResult> {
    if (options.signal?.aborted) {
        throw options.signal.reason;
    }
    return new Promise<IScanCleanupProcessResult>((resolve, reject) => {
        const child = spawn(command, args, {
            cwd: options.cwd,
            detached: process.platform !== 'win32',
            env: options.env ?? process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        let stdout = '';
        let stderr = '';
        let settled = false;
        let timedOut = false;
        const stdoutLimit = options.maxStdoutBytes ?? Number.POSITIVE_INFINITY;
        const stderrLimit = options.maxStderrBytes ?? 64 * 1024;
        const append = (current: string, chunk: string, limit: number) => {
            const next = `${current}${chunk}`;
            return next.length > limit ? next.slice(-limit) : next;
        };
        const cleanup = () => {
            if (timer !== undefined) {
                clearTimeout(timer);
            }
            options.signal?.removeEventListener('abort', onAbort);
        };
        const finish = (error: Error | null, result?: IScanCleanupProcessResult) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            if (error === null && result !== undefined) {
                resolve(result);
            } else {
                reject(error ?? new Error('Native command failed without a result'));
            }
        };
        const onAbort = () => {
            terminateCliChild(child);
        };
        child.stdout.setEncoding('utf8');
        child.stderr.setEncoding('utf8');
        child.stdout.on('data', (chunk: string) => {
            stdout = append(stdout, chunk, stdoutLimit);
            options.onStdout?.(chunk);
        });
        child.stderr.on('data', (chunk: string) => {
            stderr = append(stderr, chunk, stderrLimit);
        });
        child.once('error', (error) => finish(error));
        child.once('close', (code, signal) => {
            if (options.signal?.aborted) {
                finish(options.signal.reason instanceof Error ? options.signal.reason : new Error('Native command aborted'));
                return;
            }
            if (timedOut) {
                finish(new Error(`${options.commandLabel ?? command} timed out`));
                return;
            }
            const exitCode = code ?? -1;
            const allowedExitCodes = options.allowedExitCodes ?? [0];
            if (!allowedExitCodes.includes(exitCode)) {
                finish(
                    new Error(
                        `${options.commandLabel ?? command} exited with code ${String(exitCode)}${
                            signal === null ? '' : ` (${signal})`
                        }: ${stderr.trim()}`,
                    ),
                );
                return;
            }
            if (options.rejectOnStdoutTruncation && stdout.length >= stdoutLimit) {
                finish(new Error(`${options.commandLabel ?? command} stdout exceeded its limit`));
                return;
            }
            finish(null, {
                exitCode,
                stdout,
                stderr,
            });
        });
        const timer =
            options.timeoutMs === undefined
                ? undefined
                : setTimeout(() => {
                      timedOut = true;
                      terminateCliChild(child);
                  }, options.timeoutMs);
        options.signal?.addEventListener('abort', onAbort, { once: true });
    });
}

function platformArchTag() {
    const architecture = process.arch === 'arm64' ? 'arm64' : 'x64';
    return `${process.platform}-${architecture}`;
}

function rustTargetTag() {
    const targets: Partial<Record<NodeJS.Platform, Partial<Record<'arm64' | 'x64', string>>>> = {
        darwin: {
            arm64: 'aarch64-apple-darwin',
            x64: 'x86_64-apple-darwin',
        },
        linux: {
            arm64: 'aarch64-unknown-linux-gnu',
            x64: 'x86_64-unknown-linux-gnu',
        },
        win32: {
            arm64: 'aarch64-pc-windows-msvc',
            x64: 'x86_64-pc-windows-msvc',
        },
    };
    const architecture = process.arch === 'arm64' ? 'arm64' : 'x64';
    return targets[process.platform]?.[architecture];
}

export function resolveCliNativeToolPath(binaryName: string, crateName: string, currentDir: string, envOverride?: string) {
    if (crateName === 'pdf-page-ops' || binaryName === 'evb-pdf-page-ops') {
        return resolvePdfPageOpsWasmPath({
            currentDir,
            ...(envOverride === undefined ? {} : { envOverridePath: envOverride }),
            isPackaged: false,
        });
    }
    if (isExternalPdfOracleTool(binaryName)) {
        return resolveExternalPdfOracle(binaryName, {
            ...(envOverride === undefined ? {} : { override: envOverride }),
            required: false,
        });
    }
    if (crateName === 'poppler') {
        const rawOverride = envOverride?.trim();
        if (rawOverride) {
            if (isBundledPopplerResourcePath(rawOverride)) {
                throw new Error(`External PDF oracle '${binaryName}' must not point into app-bundled resources: ${rawOverride}`);
            }
            return existsSync(rawOverride) ? rawOverride : null;
        }
        return findExternalExecutableOnPath(binaryName);
    }

    const executableName = process.platform === 'win32' && !binaryName.toLowerCase().endsWith('.exe') ? `${binaryName}.exe` : binaryName;
    const candidates = [
        envOverride,
        join(currentDir, '.tmp', crateName, platformArchTag(), 'bin', executableName),
        ...(crateName === 'scan-cleanup' ? [] : [join(currentDir, 'resources', crateName, platformArchTag(), 'bin', executableName)]),
        ...(rustTargetTag() === undefined ? [] : [join(currentDir, 'native', 'target', rustTargetTag()!, 'release', executableName)]),
        join(currentDir, 'native', 'target', 'release', executableName),
    ];
    const direct = candidates.find(
        (candidate) => candidate !== undefined && !isBundledPopplerResourcePath(candidate) && existsSync(candidate),
    );
    return direct ?? findExternalExecutableOnPath(binaryName);
}

const CLI_RUST_MAX_TILE_EDGE_PX = 32_768;

function normalizeZero(value: number): number {
    return value === 0 ? 0 : value;
}

function normalizeCliPdfBox(raw: readonly [number, number, number, number]): readonly [number, number, number, number] {
    const x0 = Math.min(raw[0], raw[2]);
    const y0 = Math.min(raw[1], raw[3]);
    const x1 = Math.max(raw[0], raw[2]);
    const y1 = Math.max(raw[1], raw[3]);
    if (!Number.isFinite(x0) || !Number.isFinite(y0) || !Number.isFinite(x1) || !Number.isFinite(y1) || x1 <= x0 || y1 <= y0) {
        throw new RangeError('CLI Rust raster resolved an empty or non-finite PDF page box');
    }
    return [x0, y0, x1, y1];
}

function computeCliRustViewport(
    viewBox: readonly [number, number, number, number],
    rotation: 0 | 90 | 180 | 270,
    userUnit: number,
    scale: number,
): { width: number; height: number; transform: readonly [number, number, number, number, number, number] } {
    const [x0, y0, x1, y1] = viewBox;
    const totalScale = scale * userUnit;
    const pageWidth = x1 - x0;
    const pageHeight = y1 - y0;
    const swapsAxes = rotation === 90 || rotation === 270;
    const width = normalizeZero((swapsAxes ? pageHeight : pageWidth) * totalScale);
    const height = normalizeZero((swapsAxes ? pageWidth : pageHeight) * totalScale);
    let a: number;
    let b: number;
    let c: number;
    let d: number;
    switch (rotation) {
        case 0:
            a = totalScale;
            b = 0;
            c = 0;
            d = -totalScale;
            break;
        case 90:
            a = 0;
            b = totalScale;
            c = totalScale;
            d = 0;
            break;
        case 180:
            a = -totalScale;
            b = 0;
            c = 0;
            d = totalScale;
            break;
        case 270:
            a = 0;
            b = -totalScale;
            c = -totalScale;
            d = 0;
            break;
        default:
            assertNever(rotation, 'Unexpected PDF page rotation');
    }
    const corner0X = a * x0 + c * y0;
    const corner0Y = b * x0 + d * y0;
    const corner1X = a * x1 + c * y1;
    const corner1Y = b * x1 + d * y1;
    const e = normalizeZero(-Math.min(corner0X, corner1X));
    const f = normalizeZero(-Math.min(corner0Y, corner1Y));
    return {
        width,
        height,
        transform: [normalizeZero(a), normalizeZero(b), normalizeZero(c), normalizeZero(d), e, f],
    };
}

function validateCliRustRenderInputs(
    pageNumber: number,
    dpi: number,
    crop: Parameters<TScanCleanupRenderPage>[8],
    limits: Parameters<TScanCleanupRenderPage>[9],
) {
    if (!Number.isSafeInteger(pageNumber) || pageNumber < 1) {
        throw new RangeError(`CLI Rust raster page number must be a positive safe integer (received ${String(pageNumber)})`);
    }
    if (!Number.isFinite(dpi) || dpi <= 0) {
        throw new RangeError(`CLI Rust raster DPI must be a positive finite number (received ${String(dpi)})`);
    }
    if (crop !== undefined) {
        for (const field of ['x', 'y', 'width', 'height'] as const) {
            const value = crop[field];
            const minimum = field === 'x' || field === 'y' ? 0 : 1;
            if (!Number.isSafeInteger(value) || value < minimum) {
                throw new TypeError(`CLI Rust pixel crop ${field} must be a ${minimum === 0 ? 'non-negative' : 'positive'} safe integer`);
            }
        }
    }
    if (limits !== undefined) {
        for (const [label, value] of Object.entries(limits)) {
            if (value !== undefined && (!Number.isSafeInteger(value) || value < 1)) {
                throw new TypeError(`CLI Rust raster ${label} must be a positive safe integer`);
            }
        }
        if (
            limits.expectedWidthPx > limits.maxDimensionPx ||
            limits.expectedHeightPx > limits.maxDimensionPx ||
            limits.expectedWidthPx * limits.expectedHeightPx > limits.maxPixels
        ) {
            throw new RangeError(`CLI Rust raster ${String(limits.expectedWidthPx)}x${String(limits.expectedHeightPx)} exceeds limits`);
        }
    }
}

interface ICliRustPageGeometry {
    viewBox: readonly [number, number, number, number];
    rotation: 0 | 90 | 180 | 270;
    userUnit: number;
    hasAnnotations: boolean;
}

function resolveCliRustPageGeometry(
    runner: IPdfPageOpsWasmRunner,
    sourcePdfPath: string,
    pageNumber: number,
    tileBox: 'media' | 'view',
): ICliRustPageGeometry {
    if (tileBox === 'media') {
        const geometry = executeDesktopPageOpsRequest(runner, {
            kind: 'pageGeometry',
            inputPath: sourcePdfPath,
            pageNumber,
        });
        const { x, y, width, height } = geometry.mediaBox;
        return {
            viewBox: normalizeCliPdfBox([x, y, x + width, y + height]),
            rotation: normalizePdfPageRotation(geometry.rotation),
            userUnit: normalizePdfUserUnit(geometry.userUnit),
            hasAnnotations: true,
        };
    }
    const pageData = executeDesktopPageOpsRequest(
        runner,
        {
            kind: 'readViewerData',
            inputPath: sourcePdfPath,
            query: { kind: 'page', pageNumber },
        },
        { maxResponseBytes: PDF_VIEWER_DATA_MAX_JSON_BYTES },
    );
    if (pageData.kind !== 'page') {
        throw new Error(`CLI Rust viewer metadata query is unsupported for page ${String(pageNumber)}`);
    }
    return {
        viewBox: normalizeCliPdfBox(pageData.view),
        rotation: normalizePdfPageRotation(pageData.rotation),
        userUnit: normalizePdfUserUnit(pageData.userUnit),
        hasAnnotations: pageData.hasAnnotations,
    };
}

function packRgbaToRgb(rgba: Uint8Array, rgb: Uint8Array, pixelCount: number): void {
    let src = 0;
    let dst = 0;
    for (let i = 0; i < pixelCount; i += 1) {
        rgb[dst] = rgba[src]!;
        rgb[dst + 1] = rgba[src + 1]!;
        rgb[dst + 2] = rgba[src + 2]!;
        src += 4;
        dst += 3;
    }
}

async function writeFullBuffer(
    handle: Awaited<ReturnType<typeof open>>,
    buffer: Uint8Array,
    position: number,
    signal?: AbortSignal,
): Promise<void> {
    let offset = 0;
    while (offset < buffer.byteLength) {
        signal?.throwIfAborted();
        const { bytesWritten } = await handle.write(buffer, offset, buffer.byteLength - offset, position + offset);
        if (bytesWritten <= 0) {
            throw new Error('Short write while staging CLI Rust raster');
        }
        offset += bytesWritten;
    }
}

interface ICliRustRendererRuntime {
    runner: IPdfPageOpsWasmRunner;
    tileWasmModule: WebAssembly.Module;
}

export interface ICreateCliRustRenderersOptions {
    pdfPageOpsBinary?: string | undefined;
    pdfTileBinary?: string | undefined;
    expectedPageOpsSha256?: string | undefined;
    expectedTileSha256?: string | undefined;
    layerPolicy?: TPdfRasterLayerPolicy | undefined;
}

/**
 * Default Poppler-free Rust (`evb-pdf-page-ops.wasm` + `evb-pdf-tile.wasm`)
 * renderer for standalone CLI Scan Cleanup runs. Uses native range requests
 * (`readViewerData` op54 / `pageGeometry` op8 for metadata and `decodePageImage`
 * op55 tile rendering with `box: 'media' | 'view'`), avoiding full-file reads
 * and derived remove-crop PDFs while honoring `/UserUnit`, `scaleToFitPx`,
 * pixel ROI crops, page rotation, dimension/pixel ceilings, layer policy, and
 * annotation visibility.
 */
export function createCliRustRenderers(
    repoRoot: string,
    options: ICreateCliRustRenderersOptions = {},
): {
    renderPage: TScanCleanupRenderPage;
    renderPagePpm: TScanCleanupRenderPage;
    dispose: () => Promise<void>;
} {
    let runtimePromise: Promise<ICliRustRendererRuntime> | null = null;

    const ensureRuntime = (): Promise<ICliRustRendererRuntime> => {
        if (runtimePromise === null) {
            const pending = (async () => {
                const pageOpsWasmPath =
                    options.pdfPageOpsBinary ??
                    resolvePdfPageOpsWasmPath({
                        currentDir: repoRoot,
                        isPackaged: false,
                    });
                if (!pageOpsWasmPath) {
                    throw new Error('CLI Rust PDF renderer requires evb-pdf-page-ops.wasm');
                }
                const tileWasmPath =
                    options.pdfTileBinary ??
                    resolvePdfTileWasmPath({
                        pageOpsWasmPath,
                        currentDir: repoRoot,
                        isPackaged: false,
                    });
                if (!tileWasmPath) {
                    throw new Error('CLI Rust PDF renderer requires evb-pdf-tile.wasm');
                }
                const [pageOpsModule, tileWasmModule] = await Promise.all([
                    loadCliVerifiedPageOpsWasmModule(pageOpsWasmPath, options.expectedPageOpsSha256),
                    loadPdfTileWasmModule({
                        wasmPath: tileWasmPath,
                        pageOpsWasmPath,
                        expectedSha256: options.expectedTileSha256 ?? readDesktopWasmPins(repoRoot)['pdf-tile'],
                    }),
                ]);
                return {
                    runner: createPdfPageOpsWasmRunner(pageOpsModule),
                    tileWasmModule,
                };
            })();
            runtimePromise = pending;
            void pending.catch(() => {
                if (runtimePromise === pending) {
                    runtimePromise = null;
                }
            });
        }
        return runtimePromise;
    };

    const render =
        (format: 'png' | 'ppm'): TScanCleanupRenderPage =>
        async (_paths, _log, pageNumber, sourcePdfPath, outputPath, dpi, _popplerEnv, signal, crop, limits, renderBox, annotations) => {
            signal?.throwIfAborted();
            validateCliRustRenderInputs(pageNumber, dpi, crop, limits);
            const maxDimensionPx = limits?.maxDimensionPx ?? SCAN_CLEANUP_MAX_DIMENSION_PX;
            const maxPixels = limits?.maxPixels ?? SCAN_CLEANUP_MAX_BILEVEL_PIXELS;
            const tileBox: 'media' | 'view' = renderBox === 'mediabox' ? 'media' : 'view';
            const runtime = await ensureRuntime();
            signal?.throwIfAborted();

            const pageMeta = resolveCliRustPageGeometry(runtime.runner, sourcePdfPath, pageNumber, tileBox);
            signal?.throwIfAborted();

            // Detection/conversion pass a Poppler-scaled DPI (already multiplied
            // by /UserUnit), while viewport scaling multiplies by page userUnit.
            let scale = dpi / (72 * pageMeta.userUnit);
            let viewport = computeCliRustViewport(pageMeta.viewBox, pageMeta.rotation, pageMeta.userUnit, scale);
            if (limits?.scaleToFitPx !== undefined) {
                const maxSide = Math.max(viewport.width, viewport.height);
                if (maxSide > limits.scaleToFitPx && maxSide > 0) {
                    scale *= limits.scaleToFitPx / maxSide;
                    viewport = computeCliRustViewport(pageMeta.viewBox, pageMeta.rotation, pageMeta.userUnit, scale);
                }
            }
            const fullWidth = Math.max(1, Math.round(viewport.width));
            const fullHeight = Math.max(1, Math.round(viewport.height));
            const targetWidth = crop === undefined ? fullWidth : crop.width;
            const targetHeight = crop === undefined ? fullHeight : crop.height;
            if (
                !Number.isSafeInteger(targetWidth) ||
                !Number.isSafeInteger(targetHeight) ||
                targetWidth < 1 ||
                targetHeight < 1 ||
                targetWidth > maxDimensionPx ||
                targetHeight > maxDimensionPx ||
                targetWidth * targetHeight > maxPixels ||
                !Number.isSafeInteger(targetWidth * targetHeight * 3 + 64)
            ) {
                throw new RangeError(`${format.toUpperCase()} raster ${String(targetWidth)}x${String(targetHeight)} exceeds limits`);
            }

            const stagingPrefix = `.${basename(outputPath)}.${randomUUID()}`;
            const stagedPpmPath = join(dirname(outputPath), `${stagingPrefix}.ppm.tmp`);
            const stagedPngPath = format === 'png' ? join(dirname(outputPath), `${stagingPrefix}.png.tmp`) : undefined;
            const maxTileWidth = Math.min(targetWidth, CLI_RUST_MAX_TILE_EDGE_PX);
            const maxTileHeight = Math.max(
                1,
                Math.min(targetHeight, CLI_RUST_MAX_TILE_EDGE_PX, Math.floor(PDF_PAGE_IMAGE_MAX_PIXELS / maxTileWidth)),
            );
            const fullWidthBands = maxTileWidth === targetWidth;
            const [a, b, c, d, e, f] = viewport.transform;
            const originX = crop === undefined ? 0 : crop.x;
            const originY = crop === undefined ? 0 : crop.y;
            const intent: TPdfPageTileRequest['intent'] = annotations === 'exclude' || !pageMeta.hasAnnotations ? 'none' : 'display';
            const layerPolicy = options.layerPolicy;

            try {
                const header = Buffer.from(`P6\n${String(targetWidth)} ${String(targetHeight)}\n255\n`, 'ascii');
                const headerBytes = header.byteLength;
                const rowStrideBytes = targetWidth * 3;
                const handle = await open(stagedPpmPath, 'w');
                try {
                    await writeFullBuffer(handle, header, 0, signal);
                    let reusableRgb = new Uint8Array(fullWidthBands ? maxTileWidth * maxTileHeight * 3 : maxTileWidth * 3);
                    for (let top = 0; top < targetHeight; top += maxTileHeight) {
                        const tileHeight = Math.min(maxTileHeight, targetHeight - top);
                        for (let left = 0; left < targetWidth; left += maxTileWidth) {
                            signal?.throwIfAborted();
                            const tileWidth = Math.min(maxTileWidth, targetWidth - left);
                            const tileRequest: TPdfPageTileRequest = {
                                pageNumber,
                                width: tileWidth,
                                height: tileHeight,
                                matrix: [a, b, c, d, normalizeZero(e - (originX + left)), normalizeZero(f - (originY + top))],
                                opaque: true,
                                intent,
                                box: tileBox,
                                ...(layerPolicy === undefined ? {} : { layerPolicy }),
                            };
                            const { pixels } = executeDesktopPageOpsRequest(
                                runtime.runner,
                                {
                                    kind: 'decodePageImage',
                                    inputPath: sourcePdfPath,
                                    request: tileRequest,
                                },
                                { tileWasmModule: runtime.tileWasmModule },
                            );
                            signal?.throwIfAborted();
                            const expectedBytes = tileWidth * tileHeight * 4;
                            if (pixels === null || pixels.byteLength !== expectedBytes) {
                                throw new Error(
                                    `CLI Rust tile render for page ${String(pageNumber)} returned ${
                                        pixels === null ? 'null' : String(pixels.byteLength)
                                    } bytes (expected ${String(expectedBytes)})`,
                                );
                            }
                            if (fullWidthBands) {
                                const rgbByteLength = tileWidth * tileHeight * 3;
                                if (reusableRgb.byteLength < rgbByteLength) {
                                    reusableRgb = new Uint8Array(rgbByteLength);
                                }
                                const rgbSlice = reusableRgb.subarray(0, rgbByteLength);
                                packRgbaToRgb(pixels, rgbSlice, tileWidth * tileHeight);
                                await writeFullBuffer(handle, rgbSlice, headerBytes + top * rowStrideBytes, signal);
                            } else {
                                const tileRowBytes = tileWidth * 3;
                                const rowSlice = reusableRgb.subarray(0, tileRowBytes);
                                for (let row = 0; row < tileHeight; row += 1) {
                                    const rgbaRow = pixels.subarray(row * tileWidth * 4, (row + 1) * tileWidth * 4);
                                    packRgbaToRgb(rgbaRow, rowSlice, tileWidth);
                                    await writeFullBuffer(handle, rowSlice, headerBytes + (top + row) * rowStrideBytes + left * 3, signal);
                                }
                            }
                        }
                    }
                } finally {
                    await handle.close();
                }

                if (format === 'ppm') {
                    signal?.throwIfAborted();
                    await rename(stagedPpmPath, outputPath);
                } else {
                    signal?.throwIfAborted();
                    await writePngFromPpm(stagedPpmPath, stagedPngPath!, {
                        maxPixels,
                        maxDimensionPx,
                        ...(signal === undefined ? {} : { signal }),
                    });
                    signal?.throwIfAborted();
                    await rename(stagedPngPath!, outputPath);
                    await rm(stagedPpmPath, { force: true }).catch(() => undefined);
                }
            } catch (error) {
                await Promise.all([
                    rm(stagedPpmPath, { force: true }).catch(() => undefined),
                    ...(stagedPngPath === undefined ? [] : [rm(stagedPngPath, { force: true }).catch(() => undefined)]),
                    rm(outputPath, { force: true }).catch(() => undefined),
                ]);
                throw error;
            }
        };

    return {
        renderPage: render('png'),
        renderPagePpm: render('ppm'),
        dispose: async () => {
            const pending = runtimePromise;
            runtimePromise = null;
            if (pending !== null) {
                const runtime = await pending.catch(() => null);
                runtime?.runner.dispose();
            }
        },
    };
}
