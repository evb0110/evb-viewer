import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { copyFile, mkdtemp, readFile, rename, rm, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Worker } from 'node:worker_threads';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest';
import { createOcrScanCleanupOptions } from '@contracts/scan-cleanup/ocrPreprocessing';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    getScanCleanupEngineStatsForTests,
    resetScanCleanupEngineStatsForTests,
    runScanCleanupEngineCall,
    setScanCleanupEngineLaneOpenerForTests,
    setScanCleanupEngineThreadsTestOptionsForTests,
    shutdownScanCleanupEngineClient,
    withScanCleanupEngineSession,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import { createScanCleanupEngineHostAdapter } from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import {
    clearScanCleanupEngineIdentityCacheForTests,
    resolveScanCleanupSingleWasmPath,
    resolveScanCleanupThreadsWasmPath,
    setScanCleanupEngineThreadsWasmPathOverrideForTests,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {
    isScanCleanupEngineError,
    type IScanCleanupEngineRequest,
    type IScanCleanupEngineResult,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadWorkerData,
    type IScanCleanupEngineWorkerData,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import { prepareOcrPageRasterFile } from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';
import { JobBroker, type IJobBrokerRunContext } from '@electron/resources/jobBroker';
import { isAbortError } from '@electron/utils/abort';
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
import { hashFileSha256 } from '@electron/utils/hashFileSha256';
import { isWasmIntegrityError, readExpectedDesktopWasmSha256, readWasmFileIdentity } from '@node-runtime/verifiedWasmLoader';

// Count the verified loader's reads: each read is hashed once before compile.
const fsSpies = vi.hoisted(() => ({ readFile: null as unknown as ReturnType<typeof vi.fn> }));
vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
    fsSpies.readFile = vi.fn(actual.readFile);
    return { ...actual, default: { ...actual, readFile: fsSpies.readFile }, readFile: fsSpies.readFile };
});
vi.mock('@electron/utils/hashFileSha256', { spy: true });
vi.mock('@node-runtime/verifiedWasmLoader', { spy: true });

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;
const FIXED_MTIME = new Date('2026-01-02T03:04:05.000Z');
const originalCompile = WebAssembly.compile.bind(WebAssembly);

function createSyntheticTextPpm(width: number, height: number): Buffer {
    const header = Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii');
    const pixels = Buffer.alloc(width * height * 3, 245);
    for (let y = Math.floor(height * 0.15); y < Math.floor(height * 0.85); y += 1) {
        if (y % 28 >= 4 && y % 28 <= 14) {
            for (let x = Math.floor(width * 0.1); x < Math.floor(width * 0.9); x += 1) {
                if (x % 12 < 7) {
                    pixels.fill(24, (y * width + x) * 3, (y * width + x) * 3 + 3);
                }
            }
        }
    }
    return Buffer.concat([header, pixels]);
}

function renderRequest(inputPath: string, outputPath: string): IScanCleanupEngineRequest {
    return {
        operation: 'render-page',
        planesMode: 'raw',
        requestJson: JSON.stringify({
            options: createOcrScanCleanupOptions('clean', 300),
            sourcePageIndex: 0,
            canvasScope: 'page',
            renderMode: 'preview',
        }),
        attachments: [{ role: 'input', path: inputPath }],
        outputs: [{ outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm' }],
    };
}

function withBrokerRun<T>(fn: (brokerRun: IJobBrokerRunContext) => Promise<T>): Promise<T> {
    const broker = new JobBroker({ cpuTokens: 4, estimatedResidentBytes: 8 * GIB, nativeProcesses: 2, ioWeight: 4 });
    return broker.run(
        {
            ownerId: 'test:scan-cleanup-module-sharing',
            kind: 'ocr-preprocess',
            priority: 'user',
            memoryAdmissionTimeoutMs: null,
            resources: { cpuTokens: 4, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1 },
        },
        fn,
    );
}

function wasmReads(path: string) {
    return fsSpies.readFile.mock.calls.filter(([candidate]) => candidate === resolve(path)).length;
}

// Appends a well-formed custom section that changes no behavior.
function appendInertCustomSection(bytes: Buffer): Buffer {
    const name = Buffer.from('evb-tamper', 'utf8');
    const payload = Buffer.from([0x2a]);
    return Buffer.concat([bytes, Buffer.from([0, 1 + name.length + payload.length, name.length]), name, payload]);
}

class InProcessScanCleanupUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    readonly pid = 43_000;
    private readonly lanes = new Map<number, { controller: IDesktopEngineGroupLaneInstance; exited: boolean }>();
    private exited = false;
    private readonly adapter: IDesktopEngineGroupAdapter;
    private readonly bundleDir: string;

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
            throw new Error(`Invalid host event emitted by scan-cleanup adapter: ${JSON.stringify(event)}`);
        }
        this.emit('message', decoded);
    }

    postMessage(rawRequest: unknown): void {
        if (this.exited) {
            return;
        }
        const request = decodeDesktopEngineHostRequest(rawRequest);
        if (!request) {
            throw new Error('Invalid host request sent to scan-cleanup adapter');
        }
        switch (request.type) {
            case 'start': {
                const laneId = request.lane;
                const entry = {
                    controller: null as unknown as IDesktopEngineGroupLaneInstance,
                    exited: false,
                };
                try {
                    const instance = this.adapter.startLane({
                        family: 'scan-cleanup',
                        lane: laneId,
                        start: request.start,
                        hostDir: this.bundleDir,
                        resolveWorkerPath: (bundleId) => join(this.bundleDir, WORKER_BUNDLES_BY_ID[bundleId].fileName),
                        callbacks: {
                            emitReady: (details) => {
                                if (!entry.exited) {
                                    this.emitEvent({ type: 'ready', lane: laneId, ...(details !== undefined ? { details } : {}) });
                                }
                            },
                            emitReply: (message, opts) => {
                                if (!entry.exited) {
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
                                if (!entry.exited) {
                                    this.emitEvent({
                                        type: 'error',
                                        lane: laneId,
                                        ...(opts?.requestId !== undefined ? { requestId: opts.requestId } : {}),
                                        error: serializeDesktopEngineError(error),
                                    });
                                }
                            },
                            emitExited: (code) => {
                                if (entry.exited) {
                                    return;
                                }
                                entry.exited = true;
                                this.lanes.delete(laneId);
                                this.emitEvent({ type: 'exited', lane: laneId, code });
                            },
                        },
                    });
                    if (instance instanceof Promise) {
                        throw new Error('Scan-cleanup adapter startLane should return synchronously');
                    }
                    entry.controller = instance;
                    this.lanes.set(laneId, entry);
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
        }
    }

    finishExit(code: number): void {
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

describe('scan-cleanup verified module sharing (PW-01b)', () => {
    const tempDirs: string[] = [];
    let activeController: IDesktopEngineHostController | null = null;
    let stagedSinglePath: string;
    let stagedThreadsPath: string;
    let singleWorkerData: IScanCleanupEngineWorkerData[];
    let controllerWorkerData: IScanCleanupEngineThreadsControllerWorkerData[];
    let threadWorkerData: IScanCleanupEngineThreadWorkerData[];
    let singleWorkers: Worker[];
    let compileSpy: MockInstance<typeof WebAssembly.compile>;

    async function makeTempDir() {
        const dir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-sharing-'));
        tempDirs.push(dir);
        return dir;
    }

    // A fresh copy gives each test its own loader cache key and file witness.
    async function stageCopies(dir: string) {
        const singlePath = join(dir, 'evb-scan-cleanup.wasm');
        const threadsPath = join(dir, 'evb-scan-cleanup-threads.wasm');
        await copyFile(stagedSinglePath, singlePath);
        await copyFile(stagedThreadsPath, threadsPath);
        await utimes(singlePath, FIXED_MTIME, FIXED_MTIME);
        setScanCleanupEngineWasmPathOverrideForTests(singlePath);
        setScanCleanupEngineThreadsWasmPathOverrideForTests(threadsPath);
        const inputPath = join(dir, 'scan.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(160, 120));
        return { singlePath, threadsPath, inputPath };
    }

    function gateNextCompile() {
        const gate = Promise.withResolvers<void>();
        compileSpy.mockImplementationOnce(async (bytes) => {
            await gate.promise;
            return originalCompile(bytes);
        });
        return gate;
    }

    function singleCall(
        brokerRun: IJobBrokerRunContext,
        inputPath: string,
        outputPath: string,
        extra: { signal?: AbortSignal; timeoutMs?: number } = {},
    ) {
        return runScanCleanupEngineCall(renderRequest(inputPath, outputPath), {
            brokerRun,
            cpuTokens: 4,
            exclusivePage: false,
            signal: extra.signal ?? new AbortController().signal,
            ...(extra.timeoutMs === undefined ? {} : { timeoutMs: extra.timeoutMs }),
        });
    }

    beforeAll(() => {
        stagedSinglePath = resolveScanCleanupSingleWasmPath()!;
        stagedThreadsPath = resolveScanCleanupThreadsWasmPath()!;
        expect(stagedSinglePath).not.toBeNull();
        expect(stagedThreadsPath).not.toBeNull();
    });

    beforeEach(() => {
        singleWorkerData = [];
        controllerWorkerData = [];
        threadWorkerData = [];
        singleWorkers = [];
        fsSpies.readFile.mockClear();
        compileSpy = vi.spyOn(WebAssembly, 'compile');
        clearScanCleanupEngineIdentityCacheForTests();
        resetScanCleanupEngineStatsForTests();
        const bundleDir = join(process.cwd(), 'dist-electron');
        const adapter = createScanCleanupEngineHostAdapter({
            workerFactories: {
                single: (workerPath, workerData) => {
                    singleWorkerData.push(workerData);
                    const worker = new Worker(workerPath, { workerData });
                    singleWorkers.push(worker);
                    return worker;
                },
                controller: (workerPath, workerData) => {
                    controllerWorkerData.push(workerData);
                    return new Worker(workerPath, { workerData });
                },
                thread: (workerPath, workerData) => {
                    threadWorkerData.push(workerData);
                    return new Worker(workerPath, { workerData });
                },
            },
        });
        activeController = createDesktopEngineHostController({
            family: 'scan-cleanup',
            hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
            fork() {
                const child = new InProcessScanCleanupUtilityChild(adapter, bundleDir);
                queueMicrotask(() => child.emit('spawn'));
                return child;
            },
        });
        setScanCleanupEngineLaneOpenerForTests((start, options) => activeController!.openLane(start, options));
    });

    afterEach(async () => {
        vi.unstubAllGlobals();
        compileSpy.mockRestore();
        await shutdownScanCleanupEngineClient();
        await activeController?.shutdown();
        activeController = null;
        setScanCleanupEngineLaneOpenerForTests(null);
        setScanCleanupEngineThreadsTestOptionsForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        setScanCleanupEngineThreadsWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
    });

    it('uses the staged pin only without an embedded manifest and rejects changed WASM bytes', async () => {
        const dir = await makeTempDir();
        const { singlePath, inputPath } = await stageCopies(dir);
        await withBrokerRun((brokerRun) =>
            withScanCleanupEngineSession(brokerRun, async (sessionBrokerRun) => {
                for (const manifest of [{}, { 'scan-cleanup': 'invalid' }]) {
                    vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', manifest);
                    await expect(singleCall(sessionBrokerRun, inputPath, join(dir, 'blocked.pnm'))).rejects.toMatchObject({
                        code: 'wasm-integrity',
                        message: 'WASM integrity check failed for scan-cleanup: missing or invalid expected SHA-256',
                    });
                }

                vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', undefined);
                const outputPath = join(dir, 'healthy.pnm');
                await singleCall(sessionBrokerRun, inputPath, outputPath);
                expect(existsSync(outputPath)).toBe(true);

                await writeFile(singlePath, appendInertCustomSection(await readFile(singlePath)));
                const tamperedOutputPath = join(dir, 'tampered.pnm');
                await expect(singleCall(sessionBrokerRun, inputPath, tamperedOutputPath)).rejects.toMatchObject({
                    code: 'wasm-integrity',
                    message: 'WASM integrity check failed for scan-cleanup: SHA-256 mismatch',
                });
                expect(existsSync(tamperedOutputPath)).toBe(false);
            }),
        );
    });

    it('verifies and compiles each variant once across concurrent and repeated worker spawns without cross-variant reuse', async () => {
        vi.mocked(hashFileSha256).mockClear();
        const dir = await makeTempDir();
        const { singlePath, threadsPath, inputPath } = await stageCopies(dir);
        const singlePin = readExpectedDesktopWasmSha256('scan-cleanup');
        const threadsPin = readExpectedDesktopWasmSha256('scan-cleanup-threads');

        const results = await withBrokerRun(async (brokerRun) => {
            const burst = await Promise.all([0, 1, 2].map((index) => singleCall(brokerRun, inputPath, join(dir, `single-${index}.pnm`))));
            const repeat = await singleCall(brokerRun, inputPath, join(dir, 'single-3.pnm'));
            setScanCleanupEngineThreadsTestOptionsForTests({ forceThreads: 2 });
            const threaded = await Promise.all(
                [0, 1].map((index) =>
                    runScanCleanupEngineCall(renderRequest(inputPath, join(dir, `threads-${index}.pnm`)), {
                        brokerRun,
                        cpuTokens: 4,
                        exclusivePage: true,
                        signal: new AbortController().signal,
                    }),
                ),
            );
            return { single: [...burst, repeat], threaded };
        });

        expect(wasmReads(singlePath)).toBe(1);
        expect(wasmReads(threadsPath)).toBe(1);
        expect(hashFileSha256).not.toHaveBeenCalled();
        expect(compileSpy).toHaveBeenCalledTimes(2);

        // Four serial groups each instantiated the one shared serial module.
        expect(singleWorkerData).toHaveLength(4);
        expect(new Set(singleWorkerData.map(({ module }) => module)).size).toBe(1);
        expect(singleWorkerData.every(({ moduleSha256 }) => moduleSha256 === singlePin)).toBe(true);
        // Two threaded controllers shared one threaded module, never the serial one. Each controller
        // forwards a structured clone of it to its Rayon children, so no child compiled either.
        expect(controllerWorkerData).toHaveLength(2);
        expect(threadWorkerData).toHaveLength(4);
        expect(controllerWorkerData[1]!.module).toBe(controllerWorkerData[0]!.module);
        expect(controllerWorkerData[0]!.module).not.toBe(singleWorkerData[0]!.module);
        expect(threadWorkerData.every(({ module }) => module instanceof WebAssembly.Module)).toBe(true);
        expect(controllerWorkerData.every(({ moduleSha256 }) => moduleSha256 === threadsPin)).toBe(true);
        // Each threaded group still owns its own shared linear memory.
        expect(threadWorkerData[0]!.memory).not.toBe(threadWorkerData[2]!.memory);

        const check = (result: IScanCleanupEngineResult, variant: string, sha256: string) => {
            expect(result.variant).toBe(variant);
            expect(result.moduleSha256).toBe(sha256);
        };
        results.single.forEach((result) => check(result, 'single', singlePin));
        results.threaded.forEach((result) => check(result, 'threads', threadsPin));
        const reference = await readFile(join(dir, 'single-0.pnm'));
        for (const name of ['single-1', 'single-2', 'single-3', 'threads-0', 'threads-1']) {
            expect((await readFile(join(dir, `${name}.pnm`))).equals(reference), name).toBe(true);
        }
        expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(4 + 2 + 4);
    });

    it('re-instantiates a restarted worker from the shared module and re-verifies a replaced binary before warm reuse', async () => {
        const dir = await makeTempDir();
        const { singlePath, inputPath } = await stageCopies(dir);

        await withBrokerRun((brokerRun) =>
            withScanCleanupEngineSession(brokerRun, async (sessionBrokerRun) => {
                await singleCall(sessionBrokerRun, inputPath, join(dir, 'first.pnm'));
                expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);

                // A worker that dies between calls is replaced by a fresh instance of the same module.
                await singleWorkers[0]!.terminate();
                await singleCall(sessionBrokerRun, inputPath, join(dir, 'restarted.pnm'));
                expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(2);
                expect(singleWorkerData[1]!.module).toBe(singleWorkerData[0]!.module);
                expect(compileSpy).toHaveBeenCalledTimes(1);
                expect(wasmReads(singlePath)).toBe(1);

                // A healthy warm group is reused without any load.
                await singleCall(sessionBrokerRun, inputPath, join(dir, 'warm.pnm'));
                expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(2);

                // Same bytes under a new inode: the witness misses the warm group and the loader re-verifies.
                const replacement = join(dir, 'replacement.wasm');
                await copyFile(stagedSinglePath, replacement);
                await rename(replacement, singlePath);
                await singleCall(sessionBrokerRun, inputPath, join(dir, 'replaced.pnm'));
                expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(3);
                expect(wasmReads(singlePath)).toBe(2);
                expect(compileSpy).toHaveBeenCalledTimes(2);
                expect(singleWorkerData[2]!.module).not.toBe(singleWorkerData[0]!.module);
            }),
        );

        const first = await readFile(join(dir, 'first.pnm'));
        for (const name of ['restarted', 'warm', 'replaced']) {
            expect((await readFile(join(dir, `${name}.pnm`))).equals(first), name).toBe(true);
        }
    });

    it('fails closed on a tampered binary before compile or spawn, caches nothing, and recovers on the next healthy call', async () => {
        const dir = await makeTempDir();
        const { singlePath, threadsPath, inputPath } = await stageCopies(dir);
        const original = await readFile(stagedSinglePath);

        await withBrokerRun(async (brokerRun) => {
            await singleCall(brokerRun, inputPath, join(dir, 'healthy.pnm'));
            expect(compileSpy).toHaveBeenCalledTimes(1);

            // Equal size and mtime keep the identity probe's digest cache stale; the loader's own hash rejects the bytes.
            const flipped = Buffer.from(original);
            flipped[flipped.length - 1] = flipped[flipped.length - 1]! ^ 0xff;
            await writeFile(singlePath, flipped);
            await utimes(singlePath, FIXED_MTIME, FIXED_MTIME);
            const equalSizeOutput = join(dir, 'equal-size.pnm');
            const equalSizeError = await singleCall(brokerRun, inputPath, equalSizeOutput).catch((error: unknown) => error);
            expect(isWasmIntegrityError(equalSizeError)).toBe(true);
            expect(equalSizeError).toMatchObject({ code: 'wasm-integrity', message: expect.stringContaining('SHA-256 mismatch') });
            expect(wasmReads(singlePath)).toBe(2);

            // A valid module with an inert custom section is still not the pinned module.
            const extended = appendInertCustomSection(original);
            expect(WebAssembly.validate(new Uint8Array(extended))).toBe(true);
            await writeFile(singlePath, extended);
            const extendedOutput = join(dir, 'extended.pnm');
            const extendedError = await singleCall(brokerRun, inputPath, extendedOutput).catch((error: unknown) => error);
            expect(isWasmIntegrityError(extendedError)).toBe(true);
            expect(isScanCleanupEngineError(extendedError)).toBe(false);

            expect(compileSpy).toHaveBeenCalledTimes(1);
            expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);
            expect(existsSync(equalSizeOutput)).toBe(false);
            expect(existsSync(extendedOutput)).toBe(false);

            // Restoring the pinned bytes verifies and compiles afresh; no failed entry was cached.
            await writeFile(singlePath, original);
            const recovered = await singleCall(brokerRun, inputPath, join(dir, 'recovered.pnm'));
            expect(recovered.moduleSha256).toBe(readExpectedDesktopWasmSha256('scan-cleanup'));
            expect(compileSpy).toHaveBeenCalledTimes(2);
            expect((await readFile(join(dir, 'recovered.pnm'))).equals(await readFile(join(dir, 'healthy.pnm')))).toBe(true);
        });

        // OCR preprocessing surfaces the integrity failure instead of degrading to the raw render.
        await writeFile(threadsPath, appendInertCustomSection(await readFile(stagedThreadsPath)));
        const renderedPath = join(dir, 'ocr-page.ppm');
        await writeFile(renderedPath, createSyntheticTextPpm(160, 120));
        const ocrError = await prepareOcrPageRasterFile({
            renderedPath,
            pageNumber: 1,
            dpi: 300,
            cleanupMode: 'clean',
            cleanupThreads: 4,
            broker: new JobBroker({ cpuTokens: 4, estimatedResidentBytes: 8 * GIB, nativeProcesses: 2, ioWeight: 4 }),
            brokerOwnerId: 'ocr:tampered',
            log: () => undefined,
            signal: new AbortController().signal,
        }).catch((error: unknown) => error);
        expect(isWasmIntegrityError(ocrError)).toBe(true);
    });

    it('settles an aborted waiter promptly while another waiter finishes from the same load', async () => {
        const dir = await makeTempDir();
        const { singlePath, inputPath } = await stageCopies(dir);
        const gate = gateNextCompile();

        await withBrokerRun(async (brokerRun) => {
            const abortController = new AbortController();
            const aborted = singleCall(brokerRun, inputPath, join(dir, 'aborted.pnm'), { signal: abortController.signal });
            const survivor = singleCall(brokerRun, inputPath, join(dir, 'survivor.pnm'));
            await vi.waitFor(() => expect(compileSpy).toHaveBeenCalledTimes(1));

            abortController.abort();
            expect(isAbortError(await aborted.catch((error: unknown) => error))).toBe(true);
            expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(0);

            gate.resolve();
            expect((await survivor).moduleSha256).toBe(readExpectedDesktopWasmSha256('scan-cleanup'));
        });
        expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);
        expect(existsSync(join(dir, 'aborted.pnm'))).toBe(false);
        expect(compileSpy).toHaveBeenCalledTimes(1);
        expect(wasmReads(singlePath)).toBe(1);
    });

    it('lets the last waiter time out and a shutdown cancel startup, while the late compile still fills the cache', async () => {
        const dir = await makeTempDir();
        const { singlePath, inputPath } = await stageCopies(dir);

        await withBrokerRun(async (brokerRun) => {
            const timeoutGate = gateNextCompile();
            const timedOut = await singleCall(brokerRun, inputPath, join(dir, 'timeout.pnm'), { timeoutMs: 50 }).catch(
                (error: unknown) => error,
            );
            expect(timedOut).toBeInstanceOf(Error);
            expect((timedOut as Error).message).toMatch(/timed out after 50ms/u);
            timeoutGate.resolve();
            await singleCall(brokerRun, inputPath, join(dir, 'after-timeout.pnm'));
            expect(compileSpy).toHaveBeenCalledTimes(1);
            expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);

            // A new witness forces a fresh load, held while the client shuts down.
            const replacement = join(dir, 'replacement.wasm');
            await copyFile(stagedSinglePath, replacement);
            await rename(replacement, singlePath);
            const shutdownGate = gateNextCompile();
            const superseded = singleCall(brokerRun, inputPath, join(dir, 'superseded.pnm'));
            await vi.waitFor(() => expect(compileSpy).toHaveBeenCalledTimes(2));
            await shutdownScanCleanupEngineClient();
            shutdownGate.resolve();
            const supersededError = await superseded.catch((error: unknown) => error);
            expect(isScanCleanupEngineError(supersededError) && supersededError.code === 'ENGINE_UNAVAILABLE').toBe(true);
            expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);

            await singleCall(brokerRun, inputPath, join(dir, 'after-shutdown.pnm'));
            expect(compileSpy).toHaveBeenCalledTimes(2);
            expect(wasmReads(singlePath)).toBe(2);
            expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(2);
        });
        expect(existsSync(join(dir, 'timeout.pnm'))).toBe(false);
        expect(existsSync(join(dir, 'superseded.pnm'))).toBe(false);
    });

    it('releases the dispatch on timeout while the WASM file identity check is still pending', async () => {
        const dir = await makeTempDir();
        const { singlePath, inputPath } = await stageCopies(dir);
        const identity = await readWasmFileIdentity(singlePath);
        const witness = Promise.withResolvers<string | null>();
        vi.mocked(readWasmFileIdentity).mockReturnValueOnce(witness.promise);
        let error: unknown;
        const outputPath = join(dir, 'witness-timeout.pnm');
        const call = withBrokerRun((brokerRun) => singleCall(brokerRun, inputPath, outputPath, { timeoutMs: 50 })).catch(
            (reason: unknown) => {
                error = reason;
            },
        );
        try {
            await vi.waitFor(() => expect(error).toMatchObject({ message: expect.stringContaining('timed out after 50ms') }));
            expect(compileSpy).not.toHaveBeenCalled();
            expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(0);
            expect(existsSync(outputPath)).toBe(false);
        } finally {
            witness.resolve(identity);
            await call;
        }
    });
});
