import type { EventEmitter as TEventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, mkdtemp, readdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { PDF_PAGE_SIZE_SIDECAR_FORMAT, PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION } from '@evb/scan-cleanup/core/pdfPageSizes';
import { createPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import {
    assertExclusiveRendererPid,
    createBoundedPdfRangeReader,
    createStagedNetpbmTileWriter,
    estimatePdfRasterScratchBytes,
    getPdfRasterHostFlightSnapshot,
    openPdfRasterJob,
    PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES,
    PdfRasterFlightGate,
    PdfRasterHostError,
    proveExclusiveRendererExit,
    rasterizePdfPagesWithHost,
    resolveRasterAsset,
    verifyStagedNetpbmFile,
} from '@electron/pdf/pdfRasterHost';
import { JobBroker } from '@electron/resources/jobBroker';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { computePnmByteLength, createPpmRaster, encodePnm, packRgbaRowToPnm, writePpmTile } from '@ocr-core/ppmRaster';
import type { TPdfRasterMainToRendererMessage, TPdfRasterRendererToMainMessage } from '@contracts/pdfRasterJob';

vi.mock('@electron/engine', () => ({
    runDesktopEngine: async (
        job: { kind: string; options: { operation: string } },
        inputs: string[],
        options?: { outputPath?: string },
    ) => {
        const outputPath = options?.outputPath;
        if (job.options.operation === 'readPageSizesSidecar' && outputPath) {
            const isStaged = inputs[0]?.includes('uncropped.pdf');
            const page = isStaged
                ? {
                      pageNumber: 1,
                      xPoints: 0,
                      yPoints: 0,
                      widthPoints: 96,
                      heightPoints: 80,
                      mediaXPoints: 0,
                      mediaYPoints: 0,
                      mediaWidthPoints: 96,
                      mediaHeightPoints: 80,
                      widthInches: 96 / 72,
                      heightInches: 80 / 72,
                      rotation: 0,
                      userUnit: 1,
                  }
                : {
                      pageNumber: 1,
                      xPoints: 16,
                      yPoints: 10,
                      widthPoints: 64,
                      heightPoints: 60,
                      mediaXPoints: 0,
                      mediaYPoints: 0,
                      mediaWidthPoints: 96,
                      mediaHeightPoints: 80,
                      widthInches: 64 / 72,
                      heightInches: 60 / 72,
                      rotation: 0,
                      userUnit: 1,
                  };
            await writeFile(
                outputPath,
                `${JSON.stringify({
                    format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
                    schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
                    pageCount: 1,
                    declaredPageCount: 1,
                    reachablePageCount: 1,
                    chunkBytes: 512,
                })}\n${JSON.stringify({ chunkIndex: 0, firstPageNumber: 1, pages: [page] })}\n`,
                'utf8',
            );
            return { output: outputPath, report: { pageCount: 1, bytes: 128, data: null, appended: false } };
        }
        if (job.options.operation === 'removeCropFile' && outputPath && inputs[0]) {
            await copyFile(inputs[0], outputPath);
            return { output: outputPath, report: { pageCount: 1, bytes: 1024, data: null, appended: false } };
        }
        throw new Error(`Unexpected mocked engine operation: ${job.options.operation}`);
    },
}));

interface IMockDownloadBehavior {
    bytes: Uint8Array;
    delayMs?: number;
}

interface IMockRendererPort {
    sendToMain(message: TPdfRasterRendererToMainMessage): void;
}

interface IMockElectronState {
    appReady: boolean;
    nextWebContentsId: number;
    nextPid: number;
    windowSessions: Array<{ partitionName: string; cache: boolean }>;
    sessionProxyConfigs: Array<{ mode?: string }>;
    storageClear?: Promise<void>;
    browserWindowCalls: number;
    destroyedWindows: number;
    loadUrlImpl: ((url: string) => Promise<void>) | null;
    onMainMessage: ((message: TPdfRasterMainToRendererMessage, port: IMockRendererPort) => void) | null;
    downloadPayloads: Map<string, IMockDownloadBehavior>;
    downloadCancelCount: number;
    receivedMainMessages: TPdfRasterMainToRendererMessage[];
    failRmPredicate: ((targetPath: string) => boolean) | null;
}

const mockState = vi.hoisted<IMockElectronState>(() => ({
    appReady: false,
    nextWebContentsId: 100,
    nextPid: process.pid + 1,
    windowSessions: [],
    sessionProxyConfigs: [],
    browserWindowCalls: 0,
    destroyedWindows: 0,
    loadUrlImpl: null,
    onMainMessage: null,
    downloadPayloads: new Map(),
    downloadCancelCount: 0,
    receivedMainMessages: [],
    failRmPredicate: null,
}));

vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
    return {
        ...actual,
        rm: (async (targetPath: Parameters<typeof actual.rm>[0], options?: Parameters<typeof actual.rm>[1]) => {
            if (mockState.failRmPredicate?.(String(targetPath))) {
                throw new Error(`EACCES: simulated rm failure for ${String(targetPath)}`);
            }
            return actual.rm(targetPath, options);
        }) as typeof actual.rm,
    };
});

vi.mock('electron', async () => {
    const { EventEmitter } = await import('node:events');
    const { writeFile: mockWriteFile } = await import('node:fs/promises');
    const { tmpdir: mockTmpdir } = await import('node:os');

    class MockPort extends EventEmitter {
        peer: MockPort | null = null;
        closed = false;

        start() {
            // No-op in mock port.
        }

        close() {
            this.closed = true;
        }

        postMessage(data: unknown) {
            if (this.closed || !this.peer || this.peer.closed) {
                return;
            }
            const target = this.peer;
            queueMicrotask(() => {
                if (!target.closed) {
                    target.emit('message', { data });
                }
            });
        }
    }

    class MockMessageChannelMain {
        port1: MockPort;
        port2: MockPort;

        constructor() {
            this.port1 = new MockPort();
            this.port2 = new MockPort();
            this.port1.peer = this.port2;
            this.port2.peer = this.port1;
        }
    }

    class MockSession extends EventEmitter {
        readonly partitionName: string;
        readonly cache: boolean;
        constructor(partitionName = '', cache = true) {
            super();
            this.partitionName = partitionName;
            this.cache = cache;
        }
        async setProxy(config: { mode?: string }) {
            mockState.sessionProxyConfigs.push(config);
        }
        setPermissionCheckHandler() {}
        setPermissionRequestHandler() {}
        webRequest = {
            onBeforeRequest: () => {},
        };
        protocol = {
            handle: () => {},
        };
        clearStorageData() {
            return mockState.storageClear ?? Promise.resolve();
        }
        async closeAllConnections() {}
    }

    class MockBrowserWindow extends EventEmitter {
        private destroyed = false;
        private readonly sessionRef: MockSession;
        readonly webContents: TEventEmitter & {
            id: number;
            session: MockSession;
            isDestroyed: () => boolean;
            getOSProcessId: () => number;
            setWindowOpenHandler: () => void;
            postMessage: (channel: string, message: { job: string; nonce: string }, ports: MockPort[]) => void;
            downloadURL: (url: string) => void;
        };

        constructor(options: { webPreferences?: { session?: MockSession } } = {}) {
            super();
            mockState.browserWindowCalls += 1;
            const wcId = mockState.nextWebContentsId++;
            const pid = mockState.nextPid++;
            this.sessionRef = options.webPreferences?.session ?? new MockSession();
            mockState.windowSessions.push(this.sessionRef);
            const wc = new EventEmitter() as MockBrowserWindow['webContents'];
            wc.id = wcId;
            wc.session = this.sessionRef;
            wc.isDestroyed = () => this.destroyed;
            wc.getOSProcessId = () => pid;
            wc.setWindowOpenHandler = () => {};
            wc.postMessage = (_channel, handshake, ports) => {
                const rendererPort = ports[0]!;
                const rendererApi: IMockRendererPort = {
                    sendToMain: (msg) => rendererPort.postMessage(msg),
                };
                rendererPort.on('message', (event: { data: TPdfRasterMainToRendererMessage }) => {
                    mockState.receivedMainMessages.push(event.data);
                    if (mockState.onMainMessage) {
                        mockState.onMainMessage(event.data, rendererApi);
                        return;
                    }
                    if (event.data.type === 'open') {
                        rendererApi.sendToMain({ type: 'opened', job: event.data.job, numPages: 2 });
                    } else if (event.data.type === 'close' || event.data.type === 'cancel') {
                        rendererApi.sendToMain({ type: 'closed', job: event.data.job });
                    }
                });
                rendererPort.start();
                rendererApi.sendToMain({
                    type: 'ready',
                    job: handshake.job,
                    nonce: handshake.nonce,
                    engineIdentity: 'evb-pdf-tile-mock',
                });
            };
            wc.downloadURL = (url: string) => {
                const payload = mockState.downloadPayloads.get(url);
                let savePath = '';
                let state: 'progressing' | 'completed' | 'cancelled' | 'interrupted' = 'progressing';
                let finishTimer: ReturnType<typeof setTimeout> | null = null;
                const item = new EventEmitter() as TEventEmitter & {
                    getURL: () => string;
                    setSavePath: (path: string) => void;
                    getReceivedBytes: () => number;
                    getState: () => string;
                    cancel: () => void;
                };
                item.getURL = () => url;
                item.setSavePath = (path: string) => {
                    savePath = path;
                };
                item.getReceivedBytes = () => payload?.bytes.byteLength ?? 0;
                item.getState = () => state;
                item.cancel = () => {
                    if (state !== 'progressing') {
                        return;
                    }
                    mockState.downloadCancelCount += 1;
                    state = 'cancelled';
                    if (finishTimer !== null) {
                        clearTimeout(finishTimer);
                        finishTimer = null;
                    }
                    queueMicrotask(() => {
                        item.emit('done', {}, 'cancelled');
                    });
                };

                const event = { preventDefault: () => {} };
                this.sessionRef.emit('will-download', event, item, wc);
                if (state !== 'progressing' || !payload || !savePath) {
                    return;
                }
                const finishDownload = () => {
                    finishTimer = null;
                    if (state !== 'progressing') {
                        return;
                    }
                    void mockWriteFile(savePath, payload.bytes).then(() => {
                        if (state !== 'progressing') {
                            return;
                        }
                        state = 'completed';
                        item.emit('done', {}, 'completed');
                    });
                };
                if ((payload.delayMs ?? 0) > 0) {
                    finishTimer = setTimeout(finishDownload, payload.delayMs);
                } else {
                    queueMicrotask(finishDownload);
                }
            };
            this.webContents = wc;
        }

        async loadURL(url: string) {
            if (mockState.loadUrlImpl) {
                return mockState.loadUrlImpl(url);
            }
        }

        isDestroyed() {
            return this.destroyed;
        }

        destroy() {
            if (!this.destroyed) {
                this.destroyed = true;
                mockState.destroyedWindows += 1;
            }
        }
    }

    return {
        app: {
            isPackaged: false,
            isReady: () => mockState.appReady,
            getPath: () => mockTmpdir(),
            getAppMetrics: () => [],
        },
        BrowserWindow: MockBrowserWindow,
        MessageChannelMain: MockMessageChannelMain,
        session: {
            fromPartition: (name: string, options: { cache: boolean }) => {
                return new MockSession(name, options.cache);
            },
        },
        webContents: { getAllWebContents: () => [] },
    };
});

const tempDirs: string[] = [];

async function makeTempDir() {
    const dir = await mkdtemp(join(tmpdir(), 'pdf-raster-host-unit-'));
    tempDirs.push(dir);
    return dir;
}

async function makeMockHostFixtures() {
    const root = await makeTempDir();
    const assetsDir = join(root, 'assets');
    const scratchRoot = join(root, 'scratch');
    const pdfPath = join(root, 'sample.pdf');
    await writeFile(pdfPath, new Uint8Array(2048).fill(0x25));
    await mkdir(assetsDir, { recursive: true });
    await mkdir(scratchRoot, { recursive: true });
    await writeFile(join(assetsDir, 'preload.cjs'), '// mock preload\n', 'utf8');
    return { root, assetsDir, scratchRoot, pdfPath };
}

function createTestBroker() {
    return new JobBroker({
        cpuTokens: 2,
        estimatedResidentBytes: 1024 * 1024 * 1024,
        nativeProcesses: 2,
        ioWeight: 8,
    });
}

function resetMockState() {
    mockState.appReady = false;
    mockState.windowSessions.length = 0;
    delete mockState.storageClear;
    mockState.browserWindowCalls = 0;
    mockState.destroyedWindows = 0;
    mockState.loadUrlImpl = null;
    mockState.onMainMessage = null;
    mockState.downloadPayloads.clear();
    mockState.downloadCancelCount = 0;
    mockState.receivedMainMessages.length = 0;
    mockState.failRmPredicate = null;
}

afterEach(async () => {
    resetMockState();
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop()!;
        await rm(dir, { recursive: true, force: true });
    }
});

describe('pdfRasterHost bounded range reader, verification, accounting, and K1 exit proofs', () => {
    it('enforces <=1 MiB range reads, aggregate/unique byte budgets, and source witness replacement detection', async () => {
        const dir = await makeTempDir();
        const pdfPath = join(dir, 'sample.pdf');
        const payload = new Uint8Array(4096);
        for (let i = 0; i < payload.length; i += 1) {
            payload[i] = i & 0xff;
        }
        await writeFile(pdfPath, payload);

        const reader = await createBoundedPdfRangeReader({
            sourcePath: pdfPath,
            limits: {
                maxRangeReadBytes: 1024,
                maxAggregateReadBytes: 2500,
                maxUniqueRangeBytes: 2048,
            },
        });
        try {
            const first = await reader.readRange(0, 1024);
            expect(first).toEqual(payload.subarray(0, 1024));
            // Re-reading the same bytes charges aggregate, not unique.
            const repeat = await reader.readRange(0, 1024);
            expect(repeat).toEqual(payload.subarray(0, 1024));
            expect(reader.getStats()).toEqual({
                rangeRequests: 2,
                aggregateReadBytes: 2048,
                uniqueReadBytes: 1024,
            });
            // Exceeding maxRangeReadBytes fails closed.
            await expect(reader.readRange(0, 1025)).rejects.toMatchObject({ code: 'RANGE_OUT_OF_BOUNDS' });
            // Exceeding aggregate cap fails closed.
            await expect(reader.readRange(1024, 512)).rejects.toMatchObject({ code: 'RANGE_LIMIT_EXCEEDED' });

            // Replacing the file at sourcePath atomically triggers SOURCE_REPLACED!
            const replacementPath = join(dir, 'replacement.pdf');
            await writeFile(replacementPath, payload);
            await rename(replacementPath, pdfPath);
            await expect(reader.assertSourceCurrent()).rejects.toMatchObject({ code: 'SOURCE_REPLACED' });
            await expect(reader.readRange(0, 100)).rejects.toMatchObject({ code: 'SOURCE_REPLACED' });
        } finally {
            await reader.close();
        }
    });

    it('verifies valid staged P5/P6 Netpbm files and rejects truncated, oversized, or header-mismatched files', async () => {
        const dir = await makeTempDir();
        const p6Path = join(dir, 'page.ppm');
        const pixels = new Uint8Array(4 * 3 * 3).fill(128);
        const validP6 = encodePnm(4, 3, 3, pixels);
        await writeFile(p6Path, validP6);

        const info = await verifyStagedNetpbmFile(p6Path, { width: 4, height: 3, channels: 3 });
        expect(info.format).toBe('P6');
        expect(info.expectedTotalBytes).toBe(validP6.byteLength);

        // Wrong channel expectation fails.
        await expect(verifyStagedNetpbmFile(p6Path, { width: 4, height: 3, channels: 1 })).rejects.toMatchObject({
            code: 'VERIFICATION_FAILED',
        });
        // Truncated file fails.
        const shortPath = join(dir, 'short.ppm');
        await writeFile(shortPath, validP6.subarray(0, validP6.byteLength - 1));
        await expect(verifyStagedNetpbmFile(shortPath, { width: 4, height: 3, channels: 3 })).rejects.toMatchObject({
            code: 'VERIFICATION_FAILED',
        });
        // Garbage header with matching total byte length fails.
        const corruptPath = join(dir, 'corrupt.ppm');
        const corrupt = new Uint8Array(validP6.byteLength).fill(0x41);
        await writeFile(corruptPath, corrupt);
        await expect(verifyStagedNetpbmFile(corruptPath, { width: 4, height: 3, channels: 3 })).rejects.toMatchObject({
            code: 'VERIFICATION_FAILED',
        });
    });

    it('refuses a shared renderer PID (viewer exclusivity) and proves K1 exit escalation without signaling a recycled PID', async () => {
        expect(() =>
            assertExclusiveRendererPid(2, 4242, [
                { id: 1, isDestroyed: () => false, getOSProcessId: () => 4242 },
                { id: 2, isDestroyed: () => false, getOSProcessId: () => 4242 },
            ]),
        ).toThrow(PdfRasterHostError);

        expect(() =>
            assertExclusiveRendererPid(2, 4242, [
                { id: 1, isDestroyed: () => false, getOSProcessId: () => 1111 },
                { id: 2, isDestroyed: () => false, getOSProcessId: () => 4242 },
            ]),
        ).not.toThrow();

        // Scenario 1: hangs on cooperative close, dies on SIGTERM.
        let alive = true;
        let nowMs = 0;
        const signals: NodeJS.Signals[] = [];
        const provenSigterm = await proveExclusiveRendererExit(2, 4242, '1000.000001', {
            graceExitMs: 50,
            sigtermWaitMs: 50,
            sigkillWaitMs: 50,
            processOps: {
                getAllWebContents: () => [{ id: 1, isDestroyed: () => false, getOSProcessId: () => 1111 }],
                readProcessStartTime: async () => (alive ? '1000.000001' : ''),
                isRecordedProcessRunning: async () => alive,
                killPid: (_pid, signal) => {
                    signals.push(signal);
                    if (signal === 'SIGTERM') {
                        alive = false;
                    }
                },
                delay: async (ms) => {
                    nowMs += ms;
                },
                now: () => nowMs,
            },
        });
        expect(provenSigterm).toBe(true);
        expect(signals).toEqual(['SIGTERM']);

        // Scenario 2: PID recycled to a DIFFERENT process startTime before signaling — MUST NOT kill recycled PID, and reports proven exit!
        const recycledSignals: NodeJS.Signals[] = [];
        let recycledNow = 0;
        const provenRecycled = await proveExclusiveRendererExit(2, 4242, '1000.000001', {
            graceExitMs: 50,
            sigtermWaitMs: 50,
            sigkillWaitMs: 50,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '2000.000002',
                isRecordedProcessRunning: async () => false,
                killPid: (_pid, signal) => {
                    recycledSignals.push(signal);
                },
                delay: async (ms) => {
                    recycledNow += ms;
                },
                now: () => recycledNow,
            },
        });
        expect(provenRecycled).toBe(true);
        expect(recycledSignals).toEqual([]);

        // Scenario 3: wedged process survives SIGTERM and SIGKILL — returns false (K1 unproven termination!).
        const wedgedSignals: NodeJS.Signals[] = [];
        let wedgedNow = 0;
        const provenWedged = await proveExclusiveRendererExit(2, 4242, '1000.000001', {
            graceExitMs: 30,
            sigtermWaitMs: 30,
            sigkillWaitMs: 30,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.000001',
                isRecordedProcessRunning: async () => true,
                killPid: (_pid, signal) => {
                    wedgedSignals.push(signal);
                },
                delay: async (ms) => {
                    wedgedNow += ms;
                },
                now: () => wedgedNow,
            },
        });
        expect(provenWedged).toBe(false);
        expect(wedgedSignals).toEqual(['SIGTERM', 'SIGKILL']);
    });
});

describe('pdfRasterHost S1-S9 lifecycle, containment, broker, and verification regressions', () => {
    it('S3: rejects Windows cross-drive, UNC, backslash, traversal, and absolute-relative paths in static file containment', () => {
        const assetsDir = join('local', 'pdf-raster');
        const paths = { pageOps: '/wasm/by-content/page-ops/evb-pdf-page-ops.wasm', tile: '/wasm/by-content/tile/evb-pdf-tile.wasm' };
        for (const file of ['entry.js', 'sink.worker.js', 'rangePdf.worker.js', 'index.html']) {
            expect(resolveRasterAsset('/' + file, assetsDir, paths)).toBe(join(assetsDir, file));
        }
        expect(resolveRasterAsset(paths.pageOps, assetsDir, paths)).toMatch(/evb-pdf-page-ops\.wasm$/u);
        expect(resolveRasterAsset(paths.tile, assetsDir, paths)).toMatch(/evb-pdf-tile\.wasm$/u);

        expect(resolveRasterAsset('/', assetsDir, paths)).toBe(join(assetsDir, 'index.html'));
        expect(resolveRasterAsset('', assetsDir, paths)).toBeNull();
        // Traversal, null bytes, backslashes, UNC, and cross-drive escapes are all refused.
        for (const bad of [
            '.',
            '..',
            '../secret.txt',
            'cmaps/../../secret.txt',
            '%2e%2e/secret.txt',
            'assets.json%00.txt',
            'D:/Windows/win.ini',
            'D:\\Windows\\win.ini',
            'D:secret.txt',
            '//server/share/secret.txt',
            '\\\\server\\share\\secret.txt',
            'cmaps\\..\\..\\secret.txt',
        ]) {
            expect(resolveRasterAsset(bad, assetsDir, paths)).toBeNull();
            expect(resolveRasterAsset('/' + bad, assetsDir, paths)).toBeNull();
        }
        for (const unknown of ['/pdf/assets.json', '/wasm/evb-pdf-tile.wasm', paths.tile.replace('/tile/', '/other/'), '/preload.cjs']) {
            expect(resolveRasterAsset(unknown, assetsDir, paths)).toBeNull();
        }
    });

    it('S2: marks termination unproven under K1 when navigation fails or readProcessStartTime returns null after window launch', async () => {
        mockState.appReady = true;

        // Case A: BrowserWindow launched, loadURL rejects before PID/startTime are established.
        {
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            mockState.loadUrlImpl = async () => {
                throw new Error('ERR_FAILED during loadURL');
            };

            let caught: unknown;
            try {
                await openPdfRasterJob({
                    sourcePath: fixtures.pdfPath,
                    scratchRoot: fixtures.scratchRoot,
                    assetsDir: fixtures.assetsDir,
                    broker,
                    processOps: {
                        getAllWebContents: () => [],
                        readProcessStartTime: async () => null,
                    },
                });
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(PdfRasterHostError);
            expect((caught as PdfRasterHostError).code).toBe('TERMINATION_UNPROVEN');
            expect(getUnprovenNativeTerminationDetail(caught)).toBeTruthy();
            expect(broker.getSnapshot().active).toBe(1);
            expect((await readdir(fixtures.scratchRoot)).length).toBe(1);
        }

        // Case B: loadURL succeeds, PID captured, readProcessStartTime returns null -> unproven K1 termination.
        {
            mockState.loadUrlImpl = null;
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();

            let caught: unknown;
            try {
                await openPdfRasterJob({
                    sourcePath: fixtures.pdfPath,
                    scratchRoot: fixtures.scratchRoot,
                    assetsDir: fixtures.assetsDir,
                    broker,
                    processOps: {
                        getAllWebContents: () => [],
                        readProcessStartTime: async () => null,
                    },
                });
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(PdfRasterHostError);
            expect((caught as PdfRasterHostError).code).toBe('TERMINATION_UNPROVEN');
            expect(getUnprovenNativeTerminationDetail(caught)).toBeTruthy();
            expect(broker.getSnapshot().active).toBe(1);
            expect((await readdir(fixtures.scratchRoot)).length).toBe(1);
        }
    });

    it('S5: canceling renderPage after dispatch completes full K1 teardown before rejecting', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();

        let renderDispatched!: () => void;
        const renderDispatchedPromise = new Promise<void>((resolve) => {
            renderDispatched = resolve;
        });

        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({ type: 'opened', job: msg.job, numPages: 2 });
            } else if (msg.type === 'render') {
                // Hold pageReady to simulate an active page render in the hidden renderer.
                renderDispatched();
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({ type: 'closed', job: msg.job });
            }
        };

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0002',
                isRecordedProcessRunning: async () => false,
            },
        });
        const stagedDir = job.stagedDir;
        const pageController = new AbortController();
        const renderPromise = job.renderPage({
            page: 1,
            box: { xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100 },
            rotation: 0,
            userUnit: 1,
            dpi: 72,
            signal: pageController.signal,
        });

        await renderDispatchedPromise;
        pageController.abort(new DOMException('Page canceled after dispatch', 'AbortError'));

        await expect(renderPromise).rejects.toMatchObject({ name: 'AbortError' });
        // Full K1 teardown MUST already be complete before renderPage rejected!
        expect(mockState.receivedMainMessages.some((m) => m.type === 'cancel')).toBe(true);
        expect(mockState.destroyedWindows).toBe(1);
        expect(job.getMetrics().terminationProven).toBe(true);
        expect(broker.getSnapshot().active).toBe(0);
        expect(existsSync(stagedDir)).toBe(false);

        // Subsequent renderPage fails cleanly with CANCELED (never renderer INVALID_STATE on orphaned spool).
        await expect(
            job.renderPage({
                page: 2,
                box: { xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
            }),
        ).rejects.toMatchObject({ code: 'CANCELED' });
    });

    it('S7: cleanupStagedOutputs refuses deletion while terminationProven is null or false and deletes only when true', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();

        // Live job: terminationProven === null -> refuses and keeps scratch intact.
        const liveJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0005',
                isRecordedProcessRunning: async () => false,
            },
        });
        expect(liveJob.getMetrics().terminationProven).toBeNull();
        await expect(liveJob.cleanupStagedOutputs()).rejects.toMatchObject({ code: 'INVALID_STATE' });
        expect(existsSync(liveJob.stagedDir)).toBe(true);

        // Chromium's storage wipe can stall indefinitely after the renderer exits.
        // OCR still needs the verified page, and the job keeps no profile directory.
        mockState.storageClear = new Promise<void>(() => {});
        const output = join(liveJob.stagedDir, 'page.ppm');
        await writeFile(output, 'P6\n1 1\n255\nabc');
        const closed = await liveJob.close({ keepStagedOutputs: true });
        expect(closed.terminationProven).toBe(true);
        expect(broker.getSnapshot().active).toBe(0);
        expect(existsSync(join(liveJob.stagedDir, '..', 'session'))).toBe(false);
        expect(await readFile(output, 'utf8')).toBe('P6\n1 1\n255\nabc');
        await liveJob.cleanupStagedOutputs();
        expect(existsSync(liveJob.stagedDir)).toBe(false);

        // Unproven termination: terminationProven === false -> refuses with TERMINATION_UNPROVEN and keeps scratch.
        const unprovenBroker = createTestBroker();
        const unprovenJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker: unprovenBroker,
            graceExitMs: 5,
            sigtermWaitMs: 5,
            sigkillWaitMs: 5,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0006',
                isRecordedProcessRunning: async () => true,
                killPid: () => {},
                delay: async () => {},
                now: (() => {
                    let t = 0;
                    return () => {
                        t += 10;
                        return t;
                    };
                })(),
            },
        });
        await expect(unprovenJob.close({ keepStagedOutputs: false })).rejects.toMatchObject({ code: 'TERMINATION_UNPROVEN' });
        expect(unprovenJob.getMetrics().terminationProven).toBe(false);
        await expect(unprovenJob.cleanupStagedOutputs()).rejects.toMatchObject({ code: 'TERMINATION_UNPROVEN' });
        expect(existsSync(unprovenJob.stagedDir)).toBe(true);
    });

    it('S7b: removes stagedDir and resolves cleanly even when jobDir removal fails', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0007',
                isRecordedProcessRunning: async () => false,
            },
        });
        const jobDir = join(job.stagedDir, '..');
        await writeFile(join(job.stagedDir, 'page-1.ppm'), 'P6\n1 1\n255\n\x00\x00\x00');

        // Simulate a locked job directory while stagedDir itself can be removed.
        mockState.failRmPredicate = (targetPath) => targetPath === jobDir;

        const closed = await job.close({ keepStagedOutputs: true });
        expect(closed.terminationProven).toBe(true);
        expect(existsSync(job.stagedDir)).toBe(true);

        await expect(job.cleanupStagedOutputs()).resolves.toBeUndefined();
        expect(existsSync(job.stagedDir)).toBe(false);
        expect(existsSync(jobDir)).toBe(true);

        // Also verify direct close({keepStagedOutputs: false}) still deletes stagedDir when jobDir is locked.
        const secondBroker = createTestBroker();
        const secondJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker: secondBroker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0008',
                isRecordedProcessRunning: async () => false,
            },
        });
        const secondJobDir = join(secondJob.stagedDir, '..');
        await writeFile(join(secondJob.stagedDir, 'page-1.ppm'), 'P6\n1 1\n255\n\x00\x00\x00');
        mockState.failRmPredicate = (targetPath) => targetPath === secondJobDir;

        const secondClosed = await secondJob.close({ keepStagedOutputs: false });
        expect(secondClosed.terminationProven).toBe(true);
        expect(secondClosed.scratchRemoved).toBe(false);
        expect(existsSync(secondJob.stagedDir)).toBe(false);
    });
});

describe('P2-05 raster host layer policy, complexity admission, caller presets, and geometry probe', () => {
    const MIB = 1024 * 1024;

    it('S2: enforces per-page conservative D21 admission and exclusive flight on omitted complexity and mixed batches', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const tileBytes = new Uint8Array(4 * 4 * 3).fill(195);
        const totalPnmBytes = computePnmByteLength(4, 4, 3).totalBytes;
        const cheapKnownComplexity = {
            pagePixels: 16,
            hasTransparencyGroup: false,
            inventoryComplete: true,
            largestImagesDecodedBytes: [0, 0] as const,
        };

        // 1. Mixed batch (page 1 cheap known + page 2 omitted complexity): standalone lease sizes to max (~398 MiB),
        //    page 1 runs in shared flight, page 2 runs in exclusive flight (never inheriting page 1's cheap inventory!).
        const observedFlightByPage = new Map<number, { sharedActive: number; exclusiveActive: boolean }>();
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({ type: 'opened', job: msg.job, numPages: 2 });
            } else if (msg.type === 'render') {
                const snap = getPdfRasterHostFlightSnapshot();
                observedFlightByPage.set(msg.page, {
                    sharedActive: snap.sharedActive,
                    exclusiveActive: snap.exclusiveActive,
                });
                port.sendToMain({
                    type: 'tile',
                    job: msg.job,
                    seq: msg.seq,
                    tileIndex: 0,
                    left: 0,
                    top: 0,
                    tileWidth: 4,
                    tileHeight: 4,
                    bytes: tileBytes,
                });
            } else if (msg.type === 'tileAck') {
                port.sendToMain({ type: 'pageComplete', job: msg.job, seq: msg.seq, bytes: totalPnmBytes });
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({ type: 'closed', job: msg.job });
            }
        };

        const broker = createTestBroker();
        const acquireSpy = vi.spyOn(broker, 'acquire');
        const batch = await rasterizePdfPagesWithHost({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0010',
                isRecordedProcessRunning: async () => false,
            },
            pages: [
                {
                    page: 1,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    complexity: cheapKnownComplexity,
                },
                {
                    page: 2,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                },
            ],
        });
        try {
            expect(acquireSpy).toHaveBeenCalledTimes(1);
            const reservedBytes = acquireSpy.mock.calls[0]![0].resources.estimatedResidentBytes;
            expect(reservedBytes).toBeGreaterThan(PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES);
            expect(observedFlightByPage.get(1)).toEqual({ sharedActive: 1, exclusiveActive: false });
            expect(observedFlightByPage.get(2)).toEqual({ sharedActive: 0, exclusiveActive: true });
        } finally {
            await batch.cleanupStagedOutputs();
        }

        // 2. Under a 256 MiB enclosing lease, a mixed batch renders the cheap known page 1 (shared flight)
        //    and rejects page 2 (omitted complexity -> ~398 MiB) with COMPLEXITY_BUDGET_EXCEEDED before painting page 2!
        observedFlightByPage.clear();
        await broker.run(
            {
                ownerId: 'test:mixed-tight-lease',
                kind: 'test-parent',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 1, ioWeight: 2 },
            },
            async (brokerRun) => {
                await expect(
                    rasterizePdfPagesWithHost({
                        sourcePath: fixtures.pdfPath,
                        scratchRoot: fixtures.scratchRoot,
                        assetsDir: fixtures.assetsDir,
                        brokerRun,
                        processOps: {
                            getAllWebContents: () => [],
                            readProcessStartTime: async () => '3000.0011',
                            isRecordedProcessRunning: async () => false,
                        },
                        pages: [
                            {
                                page: 1,
                                box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
                                rotation: 0,
                                userUnit: 1,
                                dpi: 72,
                                complexity: cheapKnownComplexity,
                            },
                            {
                                page: 2,
                                box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
                                rotation: 0,
                                userUnit: 1,
                                dpi: 72,
                            },
                        ],
                    }),
                ).rejects.toMatchObject({ code: 'COMPLEXITY_BUDGET_EXCEEDED' });
            },
        );
        expect(observedFlightByPage.has(1)).toBe(true);
        expect(observedFlightByPage.has(2)).toBe(false);

        // 3. Providing a cheap top-level options.complexity must NOT short-circuit standalone batch lease sizing
        //    when a page in the batch omits per-page complexity (S2 R2)!
        observedFlightByPage.clear();
        const topLevelBroker = createTestBroker();
        const topLevelAcquireSpy = vi.spyOn(topLevelBroker, 'acquire');
        const mixedWithTopLevelCheap = await rasterizePdfPagesWithHost({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker: topLevelBroker,
            complexity: cheapKnownComplexity,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0012',
                isRecordedProcessRunning: async () => false,
            },
            pages: [
                {
                    page: 1,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    complexity: cheapKnownComplexity,
                },
                {
                    page: 2,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                },
            ],
        });
        try {
            expect(topLevelAcquireSpy).toHaveBeenCalledTimes(1);
            const reservedBytes = topLevelAcquireSpy.mock.calls[0]![0].resources.estimatedResidentBytes;
            expect(reservedBytes).toBeGreaterThan(PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES);
            expect(observedFlightByPage.get(1)).toEqual({ sharedActive: 1, exclusiveActive: false });
            expect(observedFlightByPage.get(2)).toEqual({ sharedActive: 0, exclusiveActive: true });
        } finally {
            await mixedWithTopLevelCheap.cleanupStagedOutputs();
        }
        expect(topLevelBroker.getSnapshot().active).toBe(0);
    });

    it('S5: preserves SOURCE_REPLACED during an active range read on a derived view after renderPage is dispatched', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        const cropFixturePath = join(import.meta.dirname, '..', '..', 'fixtures', 'pdf-raster', 'crop.pdf');
        const mutableSource = join(fixtures.root, 'mutable-crop.pdf');
        const replacementSource = join(fixtures.root, 'replacement-crop.pdf');
        await copyFile(cropFixturePath, mutableSource);
        await copyFile(cropFixturePath, replacementSource);

        const view = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: mutableSource,
            pages: [1],
            scratchRoot: fixtures.scratchRoot,
            broker,
        });

        let openRevision = '';
        let renderPort!: IMockRendererPort;
        let renderJobId = '';
        let renderDispatched!: () => void;
        const renderDispatchedPromise = new Promise<void>((res) => {
            renderDispatched = res;
        });
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                openRevision = msg.revision;
                port.sendToMain({ type: 'opened', job: msg.job, numPages: 1 });
            } else if (msg.type === 'render') {
                renderPort = port;
                renderJobId = msg.job;
                renderDispatched();
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({ type: 'closed', job: msg.job });
            }
        };

        try {
            const job = await openPdfRasterJob({
                sourcePath: view.path,
                derivedView: view,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                broker,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async () => '3000.0040',
                    isRecordedProcessRunning: async () => false,
                },
            });

            const renderPromise = job.renderPage({
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
            });
            await renderDispatchedPromise;

            // Replace the ORIGINAL PDF AFTER renderPage has been dispatched, then trigger a range read!
            await rename(replacementSource, mutableSource);
            renderPort.sendToMain({
                type: 'read',
                job: renderJobId,
                revision: openRevision,
                requestId: 1,
                offset: 0,
                length: 64,
            });

            await expect(renderPromise).rejects.toMatchObject({
                name: 'PdfRasterHostError',
                code: 'SOURCE_REPLACED',
            });
            const rangeErrorFrame = mockState.receivedMainMessages.find((m) => m.type === 'rangeError');
            expect(rangeErrorFrame).toMatchObject({ code: 'SOURCE_REPLACED' });
            await job.close({ keepStagedOutputs: false });
        } finally {
            await view.dispose();
        }
    });

    it('S1-R2: rejects a second consumer opening during in-flight derivedView dispose() without leaking broker leases or deleting stage while consumer A is live', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 2 * 1024 * MIB,
            nativeProcesses: 4,
            ioWeight: 16,
        });
        const cropFixturePath = join(import.meta.dirname, '..', '..', 'fixtures', 'pdf-raster', 'crop.pdf');
        const view = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: cropFixturePath,
            pages: [1],
            scratchRoot: fixtures.scratchRoot,
            broker,
        });
        // Creating the view releases its standalone broker lease cleanly with no parked worker pool.
        const parkedSnapshot = broker.getSnapshot();
        expect(parkedSnapshot.active).toBe(0);

        const jobA = await openPdfRasterJob({
            sourcePath: view.path,
            derivedView: view,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0050',
                isRecordedProcessRunning: async () => false,
            },
        });
        onTestFinished(async () => {
            await jobA.close({ keepStagedOutputs: false });
            await view.dispose();
        });
        const withLiveConsumer = broker.getSnapshot();
        expect(withLiveConsumer.active).toBe(parkedSnapshot.active + 1);
        const windowsBeforeB = mockState.browserWindowCalls;

        // Start disposing while consumer A is still live.
        const disposePromise = view.dispose();
        await Promise.resolve();
        expect(existsSync(view.stageDir)).toBe(true);

        // Consumer B attempting standalone open during in-flight disposal MUST fail with DISPOSED,
        // launch zero BrowserWindow, and release its standalone broker lease cleanly!
        await expect(
            openPdfRasterJob({
                sourcePath: view.path,
                derivedView: view,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                broker,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async () => '3000.0051',
                    isRecordedProcessRunning: async () => false,
                },
            }),
        ).rejects.toMatchObject({
            name: 'PdfDerivedViewError',
            code: 'DISPOSED',
        });
        expect(mockState.browserWindowCalls).toBe(windowsBeforeB);
        // Only consumer A's lease remains active; consumer B did not leak a lease!
        expect(broker.getSnapshot()).toEqual(withLiveConsumer);
        expect(existsSync(view.stageDir)).toBe(true);

        // Also verify enclosing brokerRun settles its termination proof cleanly when rejected on disposal.
        await broker.run(
            {
                ownerId: 'test:s1-enclosing-consumer-b',
                kind: 'test-parent',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 1, ioWeight: 2 },
            },
            async (brokerRun) => {
                await expect(
                    openPdfRasterJob({
                        sourcePath: view.path,
                        derivedView: view,
                        scratchRoot: fixtures.scratchRoot,
                        assetsDir: fixtures.assetsDir,
                        brokerRun,
                        processOps: {
                            getAllWebContents: () => [],
                            readProcessStartTime: async () => '3000.0052',
                            isRecordedProcessRunning: async () => false,
                        },
                    }),
                ).rejects.toMatchObject({
                    name: 'PdfDerivedViewError',
                    code: 'DISPOSED',
                });
            },
        );
        expect(broker.getSnapshot()).toEqual(withLiveConsumer);
        expect(existsSync(view.stageDir)).toBe(true);

        // Closing consumer A lets dispose() complete and remove the stage cleanly.
        await jobA.close({ keepStagedOutputs: false });
        const disposed = await disposePromise;
        expect(disposed).toEqual({ removed: true, terminationProven: true });
        expect(existsSync(view.stageDir)).toBe(false);
        expect(broker.getSnapshot()).toEqual(parkedSnapshot);
    });

    it('S9: poisons PdfRasterFlightGate on unproven exclusive hold, rejects queued & subsequent acquires promptly, and recovers when late exit proves true', async () => {
        const gate = new PdfRasterFlightGate();
        const releaseExclusive = await gate.acquireExclusive();
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: true,
            queued: 0,
            unprovenExclusiveHold: false,
        });

        // Queue both a shared waiter and an exclusive waiter behind the held exclusive slot.
        const queuedShared = gate.acquireShared();
        const queuedExclusive = gate.acquireExclusive();
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: true,
            queued: 2,
            unprovenExclusiveHold: false,
        });

        // Poison the held exclusive slot with a deferred late-exit proof.
        const lateExitProof = Promise.withResolvers<boolean>();
        gate.markExclusiveHoldUnproven(
            new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'PID 9999 still alive'),
            lateExitProof.promise,
        );

        // Currently queued waiters reject promptly with TERMINATION_UNPROVEN while the hold remains active.
        await expect(queuedShared).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN' });
        await expect(queuedExclusive).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN' });
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: true,
            queued: 0,
            unprovenExclusiveHold: true,
        });

        // Future acquisitions also reject promptly instead of hanging.
        await expect(gate.acquireShared()).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN' });
        await expect(gate.acquireExclusive()).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN' });

        // Once the late exit proof resolves true, the held slot releases and the gate recovers cleanly!
        lateExitProof.resolve(true);
        await Promise.resolve();
        await Promise.resolve();
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: false,
            queued: 0,
            unprovenExclusiveHold: false,
        });

        // Calling the original release is now a safe no-op and new shared/exclusive acquisitions succeed.
        releaseExclusive();
        const releaseSharedAfter = await gate.acquireShared();
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 1,
            exclusiveActive: false,
            queued: 0,
            unprovenExclusiveHold: false,
        });
        releaseSharedAfter();
        const releaseExclusiveAfter = await gate.acquireExclusive();
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: true,
            queued: 0,
            unprovenExclusiveHold: false,
        });
        releaseExclusiveAfter();
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: false,
            queued: 0,
            unprovenExclusiveHold: false,
        });
    });

    it('S10: RANGE_LIMIT_EXCEEDED triggers K1 teardown before releasing flight slot while preserving earlier staged pages', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        const flightGate = new PdfRasterFlightGate();
        const tileBytes = new Uint8Array(4 * 4 * 3).fill(175);
        const totalPnmBytes = computePnmByteLength(4, 4, 3).totalBytes;

        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({ type: 'opened', job: msg.job, numPages: 2 });
            } else if (msg.type === 'render') {
                if (msg.page === 1) {
                    port.sendToMain({
                        type: 'tile',
                        job: msg.job,
                        seq: msg.seq,
                        tileIndex: 0,
                        left: 0,
                        top: 0,
                        tileWidth: 4,
                        tileHeight: 4,
                        bytes: tileBytes,
                    });
                } else {
                    port.sendToMain({
                        type: 'failed',
                        job: msg.job,
                        seq: msg.seq,
                        stage: 'range',
                        code: 'RANGE_LIMIT_EXCEEDED',
                        reason: 'Aggregate PDF range reads exceeded limit',
                    });
                }
            } else if (msg.type === 'tileAck') {
                port.sendToMain({ type: 'pageComplete', job: msg.job, seq: msg.seq, bytes: totalPnmBytes });
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({ type: 'closed', job: msg.job });
            }
        };

        const exitCheckEntered = Promise.withResolvers<void>();
        const releaseExitCheck = Promise.withResolvers<void>();
        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            flightGate,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0060',
                isRecordedProcessRunning: async () => {
                    exitCheckEntered.resolve();
                    await releaseExitCheck.promise;
                    return false;
                },
            },
        });

        // Page 1 stages cleanly on disk.
        const page1 = await job.renderPage({
            page: 1,
            box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
            rotation: 0,
            userUnit: 1,
            dpi: 72,
        });
        expect(existsSync(page1.outputPath)).toBe(true);

        // Page 2 (exclusive, omitted complexity) hits RANGE_LIMIT_EXCEEDED -> must run K1 teardown
        // BEFORE releasing the flight slot, while preserving page 1's staged file on disk!
        const page2Promise = job.renderPage({
            page: 2,
            box: { xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4 },
            rotation: 0,
            userUnit: 1,
            dpi: 72,
        });

        await exitCheckEntered.promise;
        expect(flightGate.getSnapshot()).toMatchObject({ exclusiveActive: true, sharedActive: 0 });
        expect(mockState.destroyedWindows).toBe(1);

        releaseExitCheck.resolve();
        await expect(page2Promise).rejects.toMatchObject({
            name: 'PdfRasterHostError',
            code: 'RANGE_LIMIT_EXCEEDED',
        });
        expect(flightGate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: false,
            queued: 0,
            unprovenExclusiveHold: false,
        });
        expect(job.getMetrics().terminationProven).toBe(true);
        expect(broker.getSnapshot().active).toBe(0);
        // Earlier staged page 1 output MUST still be preserved for fallback callers!
        expect(existsSync(page1.outputPath)).toBe(true);

        // Explicit close({keepStagedOutputs: false}) still cleans up the job scratch directory cleanly.
        const closed = await job.close({ keepStagedOutputs: false });
        expect(closed.terminationProven).toBe(true);
        expect(closed.scratchRemoved).toBe(true);
        expect(existsSync(page1.outputPath)).toBe(false);
    });
});

describe('single-write staged Netpbm tile stream (issue #2160)', () => {
    it('writes multi-tile P6 and P5 files byte-identically to full-buffer Netpbm output and enforces 1x scratch admission', async () => {
        const dir = await makeTempDir();
        const width = 135;
        const height = 99;
        const tileCapPx = 64;
        const fullRgba = new Uint8ClampedArray(width * height * 4);
        for (let y = 0; y < height; y += 1) {
            for (let x = 0; x < width; x += 1) {
                const idx = (y * width + x) * 4;
                fullRgba[idx] = (x * 7 + y * 3) & 0xff;
                fullRgba[idx + 1] = (x * 11 + y * 5) & 0xff;
                fullRgba[idx + 2] = (x * 13 + y * 17) & 0xff;
                fullRgba[idx + 3] = 255;
            }
        }

        for (const channels of [3, 1] as const) {
            const targetPath = join(dir, `page-ch${channels}.${channels === 3 ? 'ppm' : 'pgm'}`);
            const writer = await createStagedNetpbmTileWriter({ targetPath, width, height, channels, tileCapPx });
            let tileIndex = 0;
            for (let top = 0; top < height; top += tileCapPx) {
                for (let left = 0; left < width; left += tileCapPx) {
                    const tileWidth = Math.min(tileCapPx, width - left);
                    const tileHeight = Math.min(tileCapPx, height - top);
                    const packed = new Uint8Array(tileWidth * tileHeight * channels);
                    for (let row = 0; row < tileHeight; row += 1) {
                        const srcOffset = ((top + row) * width + left) * 4;
                        packRgbaRowToPnm(fullRgba, srcOffset, tileWidth, channels, packed, row * tileWidth * channels);
                    }
                    await writer.writeTile({ tileIndex, left, top, tileWidth, tileHeight, bytes: packed });
                    tileIndex += 1;
                }
            }
            const finished = await writer.finish();
            const expected = createPpmRaster(width, height, channels);
            writePpmTile(expected, width, fullRgba, 0, 0, width, height);
            expect(finished.bytes).toBe(expected.image.byteLength);

            const actualBytes = new Uint8Array(await readFile(targetPath));
            expect(actualBytes).toEqual(expected.image);
            const verified = await verifyStagedNetpbmFile(targetPath, { width, height, channels });
            expect(verified.format).toBe(channels === 3 ? 'P6' : 'P5');
            expect(verified.expectedTotalBytes).toBe(expected.image.byteLength);
        }

        // Single-write scratch accounting charges 1x page bytes + 16 MiB session overhead + retained bytes.
        const pageBytes = 25 * 1024 * 1024;
        const retainedBytes = 50 * 1024 * 1024;
        expect(estimatePdfRasterScratchBytes(pageBytes, retainedBytes)).toBe(pageBytes + 16 * 1024 * 1024 + retainedBytes);
    });

    it('rejects incomplete coverage, out-of-order tiles, short writes, and ENOSPC while deleting partial staged files', async () => {
        const dir = await makeTempDir();

        // 1. Incomplete tile coverage on finish deletes the partial file.
        const incompletePath = join(dir, 'incomplete.ppm');
        const incompleteWriter = await createStagedNetpbmTileWriter({
            targetPath: incompletePath,
            width: 100,
            height: 100,
            channels: 3,
            tileCapPx: 64,
        });
        expect(existsSync(incompletePath)).toBe(true);
        await expect(incompleteWriter.finish()).rejects.toMatchObject({ code: 'VERIFICATION_FAILED' });
        expect(existsSync(incompletePath)).toBe(false);

        // 2. Out-of-order / mismatched tile geometry deletes the partial file.
        const badTilePath = join(dir, 'bad-tile.ppm');
        const badTileWriter = await createStagedNetpbmTileWriter({
            targetPath: badTilePath,
            width: 100,
            height: 100,
            channels: 3,
            tileCapPx: 64,
        });
        await expect(
            badTileWriter.writeTile({
                tileIndex: 0,
                left: 1,
                top: 0,
                tileWidth: 64,
                tileHeight: 64,
                bytes: new Uint8Array(64 * 64 * 3),
            }),
        ).rejects.toMatchObject({ code: 'INVALID_MESSAGE' });
        expect(existsSync(badTilePath)).toBe(false);

        // 3. Short write (bytesWritten === 0) fails with SHORT_WRITE and cleans up the partial file.
        const shortPath = join(dir, 'short.ppm');
        await writeFile(shortPath, new Uint8Array(0));
        await rm(shortPath, { force: true });
        let shortWrites = 0;
        let shortClosed = false;
        const shortWriter = await createStagedNetpbmTileWriter({
            targetPath: shortPath,
            width: 16,
            height: 16,
            channels: 3,
            tileCapPx: 64,
            openFile: async (path) => {
                await writeFile(path, new Uint8Array(0));
                return {
                    write: async (_buf, _off, len) => {
                        shortWrites += 1;
                        return { bytesWritten: shortWrites === 1 ? len : 0 };
                    },
                    stat: async () => ({ size: 0 }),
                    close: async () => {
                        shortClosed = true;
                    },
                };
            },
        });
        await expect(
            shortWriter.writeTile({
                tileIndex: 0,
                left: 0,
                top: 0,
                tileWidth: 16,
                tileHeight: 16,
                bytes: new Uint8Array(16 * 16 * 3),
            }),
        ).rejects.toMatchObject({ code: 'SHORT_WRITE' });
        expect(shortClosed).toBe(true);
        expect(existsSync(shortPath)).toBe(false);

        // 4. ENOSPC during tile write maps to SCRATCH_BUDGET_EXCEEDED and cleans up the partial file.
        const enospcPath = join(dir, 'enospc.ppm');
        let enospcWrites = 0;
        let enospcClosed = false;
        const enospcWriter = await createStagedNetpbmTileWriter({
            targetPath: enospcPath,
            width: 16,
            height: 16,
            channels: 3,
            tileCapPx: 64,
            openFile: async (path) => {
                await writeFile(path, new Uint8Array(0));
                return {
                    write: async (_buf, _off, len) => {
                        enospcWrites += 1;
                        if (enospcWrites > 1) {
                            const err = new Error('no space left on device') as NodeJS.ErrnoException;
                            err.code = 'ENOSPC';
                            throw err;
                        }
                        return { bytesWritten: len };
                    },
                    stat: async () => ({ size: 0 }),
                    close: async () => {
                        enospcClosed = true;
                    },
                };
            },
        });
        await expect(
            enospcWriter.writeTile({
                tileIndex: 0,
                left: 0,
                top: 0,
                tileWidth: 16,
                tileHeight: 16,
                bytes: new Uint8Array(16 * 16 * 3),
            }),
        ).rejects.toMatchObject({ code: 'SCRATCH_BUDGET_EXCEEDED' });
        expect(enospcClosed).toBe(true);
        expect(existsSync(enospcPath)).toBe(false);
    });

    it.each(['cancel', 'disk full'] as const)('drains outstanding rows before closing a partial tile on %s', async (reason) => {
        const targetPath = join(await makeTempDir(), 'partial.ppm');
        const release = Promise.withResolvers<void>();
        let pending = 0;
        let closedWithPending: number | undefined;
        let writes = 0;
        const writer = await createStagedNetpbmTileWriter({
            targetPath,
            width: 128,
            height: 64,
            channels: 3,
            tileCapPx: 64,
            openFile: async (path) => {
                await writeFile(path, new Uint8Array(0));
                return {
                    write: async (_buffer, offset, length, position) => {
                        if (position === 0) {
                            return { bytesWritten: length };
                        }
                        writes += 1;
                        if (reason === 'disk full' && offset === 0) {
                            throw Object.assign(new Error('Disk full'), { code: 'ENOSPC' });
                        }
                        pending += 1;
                        await release.promise;
                        pending -= 1;
                        return { bytesWritten: length };
                    },
                    stat: async () => ({ size: 0 }),
                    close: async () => {
                        closedWithPending = pending;
                    },
                };
            },
        });
        const writing = writer.writeTile({
            tileIndex: 0,
            left: 0,
            top: 0,
            tileWidth: 64,
            tileHeight: 64,
            bytes: new Uint8Array(64 * 64 * 3),
        });
        const rejected = expect(writing).rejects.toMatchObject({ code: reason === 'cancel' ? 'CANCELED' : 'SCRATCH_BUDGET_EXCEEDED' });
        const cleanup = reason === 'cancel' ? writer.abortAndCleanup() : undefined;
        const initialWrites = writes;
        await new Promise<void>((resolve) => setImmediate(resolve));
        release.resolve();
        await Promise.all([rejected, cleanup]);
        expect(initialWrites).toBeGreaterThan(1);
        expect(initialWrites).toBeLessThan(64);
        expect(writes).toBe(initialWrites);
        expect(closedWithPending).toBe(0);
        expect(existsSync(targetPath)).toBe(false);
    });

    it('enforces strict 1-tile ACK backpressure, cleans up partial staged file on mid-stream cancellation, and handles renderer crash', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        const width = 100;
        const height = 100;
        const tileCapPx = 64;
        const expectedTileCount = 4;
        const totalBytes = computePnmByteLength(width, height, 3).totalBytes;

        // 1. Multi-tile ACK-gated stream completes with exact P6 bytes and strictly sequential tileAcks.
        const ackedIndices: number[] = [];
        const sentTiles: number[] = [];
        const tilePayloads = [
            { tileIndex: 0, left: 0, top: 0, tileWidth: 64, tileHeight: 64, bytes: new Uint8Array(64 * 64 * 3).fill(10) },
            { tileIndex: 1, left: 64, top: 0, tileWidth: 36, tileHeight: 64, bytes: new Uint8Array(36 * 64 * 3).fill(20) },
            { tileIndex: 2, left: 0, top: 64, tileWidth: 64, tileHeight: 36, bytes: new Uint8Array(64 * 36 * 3).fill(30) },
            { tileIndex: 3, left: 64, top: 64, tileWidth: 36, tileHeight: 36, bytes: new Uint8Array(36 * 36 * 3).fill(40) },
        ];
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({ type: 'opened', job: msg.job, numPages: 1 });
            } else if (msg.type === 'render') {
                sentTiles.push(0);
                port.sendToMain({ type: 'tile', job: msg.job, seq: msg.seq, ...tilePayloads[0]! });
            } else if (msg.type === 'tileAck') {
                ackedIndices.push(msg.tileIndex);
                const nextIndex = msg.tileIndex + 1;
                if (nextIndex < expectedTileCount) {
                    sentTiles.push(nextIndex);
                    port.sendToMain({ type: 'tile', job: msg.job, seq: msg.seq, ...tilePayloads[nextIndex]! });
                } else {
                    port.sendToMain({ type: 'pageComplete', job: msg.job, seq: msg.seq, bytes: totalBytes });
                }
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({ type: 'closed', job: msg.job });
            }
        };

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            limits: { maxTilePx: tileCapPx },
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '4000.0001',
                isRecordedProcessRunning: async () => false,
            },
        });
        const rendered = await job.renderPage({
            page: 1,
            box: { xPoints: 0, yPoints: 0, widthPoints: width, heightPoints: height },
            rotation: 0,
            userUnit: 1,
            dpi: 72,
        });
        expect(sentTiles).toEqual([0, 1, 2, 3]);
        expect(ackedIndices).toEqual([0, 1, 2, 3]);
        expect(rendered.bytes).toBe(totalBytes);
        expect(existsSync(rendered.outputPath)).toBe(true);
        await job.close({ keepStagedOutputs: false });
        expect(existsSync(rendered.outputPath)).toBe(false);

        // 2. Mid-stream cancellation after tile 0 removes partial staged file and completes K1 teardown.
        const cancelController = new AbortController();
        let observedTargetPath = '';
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({ type: 'opened', job: msg.job, numPages: 1 });
            } else if (msg.type === 'render') {
                port.sendToMain({ type: 'tile', job: msg.job, seq: msg.seq, ...tilePayloads[0]! });
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({ type: 'closed', job: msg.job });
            }
        };
        const cancelJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            limits: { maxTilePx: tileCapPx },
            onPageTileWritten: ({ targetPath }) => {
                observedTargetPath = targetPath;
                cancelController.abort(new DOMException('Cancel mid-tile-stream', 'AbortError'));
            },
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '4000.0002',
                isRecordedProcessRunning: async () => false,
            },
        });
        await expect(
            cancelJob.renderPage({
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: width, heightPoints: height },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                signal: cancelController.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(observedTargetPath).not.toBe('');
        expect(existsSync(observedTargetPath)).toBe(false);
        expect(cancelJob.getMetrics().terminationProven).toBe(true);
        expect(broker.getSnapshot().active).toBe(0);

        // 3. Renderer crash mid-tile-stream rejects with RENDERER_CRASHED and cleans up partial staged file.
        let crashWebContents: { emit: (event: string, ...args: unknown[]) => boolean } | null = null;
        let crashTargetPath = '';
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({ type: 'opened', job: msg.job, numPages: 1 });
            } else if (msg.type === 'render') {
                port.sendToMain({ type: 'tile', job: msg.job, seq: msg.seq, ...tilePayloads[0]! });
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({ type: 'closed', job: msg.job });
            }
        };
        const crashJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            limits: { maxTilePx: tileCapPx },
            onRendererReady: ({ webContents }) => {
                crashWebContents = webContents as unknown as { emit: (event: string, ...args: unknown[]) => boolean };
            },
            onPageTileWritten: ({ targetPath }) => {
                crashTargetPath = targetPath;
                queueMicrotask(() => {
                    crashWebContents?.emit('render-process-gone', {}, { reason: 'crashed', exitCode: 139 });
                });
            },
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '4000.0003',
                isRecordedProcessRunning: async () => false,
            },
        });
        await expect(
            crashJob.renderPage({
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: width, heightPoints: height },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
            }),
        ).rejects.toMatchObject({ code: 'RENDERER_CRASHED' });
        expect(crashTargetPath).not.toBe('');
        expect(existsSync(crashTargetPath)).toBe(false);
        await crashJob.close({ keepStagedOutputs: false });
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('gives each job a distinct nonpersistent session used by its renderer', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const options = {
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker: createTestBroker(),
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '5000.0001',
                isRecordedProcessRunning: async () => false,
            },
        };
        const first = await openPdfRasterJob(options);
        await first.close({ keepStagedOutputs: false });
        const second = await openPdfRasterJob(options);
        await second.close({ keepStagedOutputs: false });
        expect(mockState.windowSessions).toHaveLength(2);
        for (const observed of mockState.windowSessions) {
            expect(observed.partitionName).not.toBe('');
            expect(observed.partitionName.startsWith('persist:')).toBe(false);
            expect(observed.cache).toBe(false);
        }
        expect(mockState.windowSessions[0]!.partitionName).not.toBe(mockState.windowSessions[1]!.partitionName);
        expect(mockState.windowSessions[0]).not.toBe(mockState.windowSessions[1]);
    });

    it('sets direct proxy mode on the isolated raster session before loading the entry URL', async () => {
        mockState.appReady = true;
        mockState.sessionProxyConfigs = [];
        const events: string[] = [];
        mockState.loadUrlImpl = async (url) => {
            events.push(`loadURL:${url}`);
            expect(mockState.sessionProxyConfigs).toEqual([{ mode: 'direct' }]);
        };
        const fixtures = await makeMockHostFixtures();
        const broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 2 * 1024 * 1024 * 1024,
            nativeProcesses: 4,
            ioWeight: 16,
        });

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '5000.0001',
                isRecordedProcessRunning: async () => false,
            },
        });

        expect(mockState.sessionProxyConfigs).toEqual([{ mode: 'direct' }]);
        expect(events).toEqual(['loadURL:https://pdf-raster.invalid/index.html']);
        await job.close({ keepStagedOutputs: false });
    });
});
