import type {EventEmitter as TEventEmitter} from 'node:events';
import {existsSync} from 'node:fs';
import {copyFile, mkdir, mkdtemp, readdir, rename, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, win32} from 'node:path';
import {afterEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {createPdfDerivedView, PdfDerivedViewError} from '@electron/pdf/pdfDerivedView';
import {
    assertExclusiveRendererPid,
    createBoundedPdfRangeReader,
    estimatePdfRasterPageResources,
    estimatePdfRasterResources,
    estimatePdfRasterScratchBytes,
    getPdfRasterHostFlightSnapshot,
    openPdfRasterJob,
    PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES,
    PDF_RASTER_HOST_ORIGIN,
    PDF_RASTER_LIMIT_PRESETS,
    PdfRasterFlightGate,
    PdfRasterHostError,
    proveExclusiveRendererExit,
    rasterizePdfPagesWithHost,
    resolvePdfRasterLimitPreset,
    resolvePdfRasterOpenLimits,
    resolvePdfRasterTileCapPx,
    resolveSafeStaticFile,
    verifyStagedNetpbmFile,
} from '@electron/pdf/pdfRasterHost';
import {PdfRasterLayerPolicyUnavailableError, resolvePdfDefaultOptionalContentConfig} from '@app/platform/pdf-raster/layerPolicy';
import {JobBroker, mainJobBroker} from '@electron/resources/jobBroker';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {encodePnm} from '@ocr-core/ppmRaster';
import {
    PDF_RASTER_MAX_RANGE_READ_BYTES,
    PDF_RASTER_PILOT_TILE_CAP_PX,
    PDF_RASTER_PROTOCOL_VERSION,
    parsePdfRasterMainToRendererMessage,
    parsePdfRasterRendererToMainMessage,
    type TPdfRasterMainToRendererMessage,
    type TPdfRasterRendererToMainMessage,
} from '@contracts/pdfRasterJob';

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
    sessionFromPathCalls: number;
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
    nextPid: 50_000,
    sessionFromPathCalls: 0,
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
    const {EventEmitter} = await import('node:events');
    const {writeFile: mockWriteFile} = await import('node:fs/promises');
    const {tmpdir: mockTmpdir} = await import('node:os');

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
                    target.emit('message', {data});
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
        setPermissionCheckHandler() {}
        setPermissionRequestHandler() {}
        webRequest = {
            onBeforeRequest: () => {},
        };
        protocol = {
            handle: () => {},
        };
        async clearStorageData() {}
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
            postMessage: (channel: string, message: {job: string; nonce: string}, ports: MockPort[]) => void;
            downloadURL: (url: string) => void;
        };

        constructor(options: {webPreferences?: {session?: MockSession}} = {}) {
            super();
            mockState.browserWindowCalls += 1;
            const wcId = mockState.nextWebContentsId++;
            const pid = mockState.nextPid++;
            this.sessionRef = options.webPreferences?.session ?? new MockSession();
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
                rendererPort.on('message', (event: {data: TPdfRasterMainToRendererMessage}) => {
                    mockState.receivedMainMessages.push(event.data);
                    if (mockState.onMainMessage) {
                        mockState.onMainMessage(event.data, rendererApi);
                        return;
                    }
                    if (event.data.type === 'open') {
                        rendererApi.sendToMain({type: 'opened', job: event.data.job, numPages: 2});
                    } else if (event.data.type === 'pageAck') {
                        rendererApi.sendToMain({type: 'pageReleased', job: event.data.job, seq: event.data.seq});
                    } else if (event.data.type === 'close' || event.data.type === 'cancel') {
                        rendererApi.sendToMain({type: 'closed', job: event.data.job});
                    }
                });
                rendererPort.start();
                rendererApi.sendToMain({
                    type: 'ready',
                    job: handshake.job,
                    nonce: handshake.nonce,
                    engineIdentity: 'pdfjs-mock',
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

                const event = {preventDefault: () => {}};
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
            fromPath: () => {
                mockState.sessionFromPathCalls += 1;
                return new MockSession();
            },
        },
        webContents: {getAllWebContents: () => []},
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
    const pdfjsAssetsDir = join(root, 'pdfjs');
    const scratchRoot = join(root, 'scratch');
    const pdfPath = join(root, 'sample.pdf');
    await writeFile(pdfPath, new Uint8Array(2048).fill(0x25));
    await mkdir(assetsDir, {recursive: true});
    await mkdir(pdfjsAssetsDir, {recursive: true});
    await mkdir(scratchRoot, {recursive: true});
    await writeFile(join(assetsDir, 'preload.cjs'), '// mock preload\n', 'utf8');
    await writeFile(join(pdfjsAssetsDir, 'assets.json'), '{}', 'utf8');
    return {root, assetsDir, pdfjsAssetsDir, scratchRoot, pdfPath};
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
    mockState.sessionFromPathCalls = 0;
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
        await rm(dir, {recursive: true, force: true});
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
            await expect(reader.readRange(0, 1025)).rejects.toMatchObject({code: 'RANGE_OUT_OF_BOUNDS'});
            // Exceeding aggregate cap fails closed.
            await expect(reader.readRange(1024, 512)).rejects.toMatchObject({code: 'RANGE_LIMIT_EXCEEDED'});

            // Replacing the file at sourcePath atomically triggers SOURCE_REPLACED!
            const replacementPath = join(dir, 'replacement.pdf');
            await writeFile(replacementPath, payload);
            await rename(replacementPath, pdfPath);
            await expect(reader.assertSourceCurrent()).rejects.toMatchObject({code: 'SOURCE_REPLACED'});
            await expect(reader.readRange(0, 100)).rejects.toMatchObject({code: 'SOURCE_REPLACED'});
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

        const info = await verifyStagedNetpbmFile(p6Path, {width: 4, height: 3, channels: 3});
        expect(info.format).toBe('P6');
        expect(info.expectedTotalBytes).toBe(validP6.byteLength);

        // Wrong channel expectation fails.
        await expect(verifyStagedNetpbmFile(p6Path, {width: 4, height: 3, channels: 1})).rejects.toMatchObject({
            code: 'VERIFICATION_FAILED',
        });
        // Truncated file fails.
        const shortPath = join(dir, 'short.ppm');
        await writeFile(shortPath, validP6.subarray(0, validP6.byteLength - 1));
        await expect(verifyStagedNetpbmFile(shortPath, {width: 4, height: 3, channels: 3})).rejects.toMatchObject({
            code: 'VERIFICATION_FAILED',
        });
        // Garbage header with matching total byte length fails.
        const corruptPath = join(dir, 'corrupt.ppm');
        const corrupt = new Uint8Array(validP6.byteLength).fill(0x41);
        await writeFile(corruptPath, corrupt);
        await expect(verifyStagedNetpbmFile(corruptPath, {width: 4, height: 3, channels: 3})).rejects.toMatchObject({
            code: 'VERIFICATION_FAILED',
        });
    });

    it('shrinks pilot tile cap under tighter memory allowance and charges double-copy scratch plus retained pages', () => {
        expect(resolvePdfRasterTileCapPx(2048)).toBe(PDF_RASTER_PILOT_TILE_CAP_PX);
        expect(resolvePdfRasterTileCapPx(1024, 132 * 1024 * 1024)).toBeLessThan(1024);

        const limits = resolvePdfRasterOpenLimits({});
        expect(limits.maxRangeReadBytes).toBe(PDF_RASTER_MAX_RANGE_READ_BYTES);
        expect(limits.maxOutstandingRangeRequests).toBe(1);
        expect(limits.maxTilePx).toBe(1024);

        const resources = estimatePdfRasterResources(limits);
        expect(resources.cpuTokens).toBe(1);
        expect(resources.nativeProcesses).toBe(1);
        expect(resources.estimatedResidentBytes).toBeGreaterThanOrEqual(140 * 1024 * 1024);

        // 45M-pixel P6 (~135 MB) charges BOTH OPFS spool and staged download (~270 MB + overhead + retained).
        const pageBytes = 135 * 1024 * 1024;
        const scratch = estimatePdfRasterScratchBytes(pageBytes, 50 * 1024 * 1024);
        expect(scratch).toBeGreaterThanOrEqual(pageBytes * 2 + 50 * 1024 * 1024);
    });

    it('refuses a shared renderer PID (viewer exclusivity) and proves K1 exit escalation without signaling a recycled PID', async () => {
        expect(() =>
            assertExclusiveRendererPid(2, 4242, [
                {id: 1, isDestroyed: () => false, getOSProcessId: () => 4242},
                {id: 2, isDestroyed: () => false, getOSProcessId: () => 4242},
            ]),
        ).toThrow(PdfRasterHostError);

        expect(() =>
            assertExclusiveRendererPid(2, 4242, [
                {id: 1, isDestroyed: () => false, getOSProcessId: () => 1111},
                {id: 2, isDestroyed: () => false, getOSProcessId: () => 4242},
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
                getAllWebContents: () => [{id: 1, isDestroyed: () => false, getOSProcessId: () => 1111}],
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
        // Valid POSIX and Windows nested asset paths are allowed.
        expect(resolveSafeStaticFile('/app/public/pdf', 'assets.json')).toBe('/app/public/pdf/assets.json');
        expect(resolveSafeStaticFile('/app/public/pdf', 'cmaps/78-EUC-H.bcmap')).toBe('/app/public/pdf/cmaps/78-EUC-H.bcmap');
        expect(resolveSafeStaticFile('C:\\app\\public\\pdf', 'cmaps/78-EUC-H.bcmap', win32)).toBe(
            'C:\\app\\public\\pdf\\cmaps\\78-EUC-H.bcmap',
        );

        // Traversal, null bytes, backslashes, UNC, and cross-drive escapes are all refused.
        for (const bad of [
            '',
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
            expect(resolveSafeStaticFile('/app/public/pdf', bad)).toBeNull();
            expect(resolveSafeStaticFile('C:\\app\\public\\pdf', bad, win32)).toBeNull();
        }

        // Directly exercise the post-resolve `isAbsolute(rel)` containment guard.
        expect(
            resolveSafeStaticFile('C:\\app\\public\\pdf', 'innocent.js', {
                ...win32,
                resolve: (_base, target) => (target ? 'D:\\escaped\\innocent.js' : 'C:\\app\\public\\pdf'),
            }),
        ).toBeNull();
    });

    it('S1: canceling during pending assertRevisionCurrent never allocates dir/session/window or caches premature close', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        const controller = new AbortController();

        let revisionEntered!: () => void;
        const revisionEnteredPromise = new Promise<void>((resolve) => {
            revisionEntered = resolve;
        });
        let releaseRevision!: () => void;
        const revisionGate = new Promise<void>((resolve) => {
            releaseRevision = resolve;
        });

        const openPromise = openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            signal: controller.signal,
            assertRevisionCurrent: async () => {
                revisionEntered();
                await revisionGate;
            },
        });

        await revisionEnteredPromise;
        // Broker lease is held while startup awaits assertRevisionCurrent.
        expect(broker.getSnapshot().active).toBe(1);

        // Abort while assertRevisionCurrent is still pending, then resume startup.
        controller.abort(new DOMException('Aborted during assertRevisionCurrent', 'AbortError'));
        releaseRevision();

        await expect(openPromise).rejects.toMatchObject({name: 'AbortError'});
        expect(mockState.sessionFromPathCalls).toBe(0);
        expect(mockState.browserWindowCalls).toBe(0);
        expect(await readdir(fixtures.scratchRoot)).toEqual([]);
        expect(broker.getSnapshot().active).toBe(0);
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
                    pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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
                    pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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

    it('S4: clears page download deadline timer in finally so page 1 deadline never cancels page 2 download', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();

        const pnmBytes = encodePnm(4, 3, 3, new Uint8Array(4 * 3 * 3).fill(200));
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({type: 'opened', job: msg.job, numPages: 2});
            } else if (msg.type === 'render') {
                const blobUrl = `blob:${PDF_RASTER_HOST_ORIGIN}/page-${msg.seq}`;
                // Page 1 downloads immediately; page 2 takes 80ms (well past page 1's 25ms deadline).
                mockState.downloadPayloads.set(blobUrl, {
                    bytes: pnmBytes,
                    delayMs: msg.seq === 1 ? 0 : 80,
                });
                port.sendToMain({type: 'pageReady', job: msg.job, seq: msg.seq, bytes: pnmBytes.byteLength, blobUrl});
            } else if (msg.type === 'pageAck') {
                port.sendToMain({type: 'pageReleased', job: msg.job, seq: msg.seq});
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({type: 'closed', job: msg.job});
            }
        };

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0001',
                isRecordedProcessRunning: async () => false,
            },
        });
        try {
            const page1 = await job.renderPage({
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 3},
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                timeoutMs: 25,
            });
            expect(page1.width).toBe(4);

            // Page 2 spans past page 1's expired 25ms deadline and must NOT be canceled!
            const page2 = await job.renderPage({
                page: 2,
                box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 3},
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                timeoutMs: 5_000,
            });
            expect(page2.width).toBe(4);
            expect(mockState.downloadCancelCount).toBe(0);
        } finally {
            await job.close({keepStagedOutputs: false});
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
                port.sendToMain({type: 'opened', job: msg.job, numPages: 2});
            } else if (msg.type === 'render') {
                // Hold pageReady to simulate an active page render in the hidden renderer.
                renderDispatched();
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({type: 'closed', job: msg.job});
            }
        };

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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
            box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
            rotation: 0,
            userUnit: 1,
            dpi: 72,
            signal: pageController.signal,
        });

        await renderDispatchedPromise;
        pageController.abort(new DOMException('Page canceled after dispatch', 'AbortError'));

        await expect(renderPromise).rejects.toMatchObject({name: 'AbortError'});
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
                box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
                rotation: 0,
                userUnit: 1,
                dpi: 72,
            }),
        ).rejects.toMatchObject({code: 'CANCELED'});
    });

    it('S6: defaults standalone openPdfRasterJob admission to mainJobBroker when broker and brokerRun are omitted', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();

        // Saturate mainJobBroker to prove openPdfRasterJob blocks on admission before allocating resources.
        const occupant = await mainJobBroker.acquire({
            ownerId: 'test:occupant',
            kind: 'test-occupant',
            priority: 'user',
            resources: mainJobBroker.getSnapshot().capacity,
        });
        const abortWhileQueued = new AbortController();
        try {
            const blockedOpen = openPdfRasterJob({
                sourcePath: fixtures.pdfPath,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                signal: abortWhileQueued.signal,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async () => '1000.0003',
                    isRecordedProcessRunning: async () => false,
                },
            });
            await vi.waitFor(() => {
                expect(mainJobBroker.getSnapshot().queued).toBe(1);
            });
            expect(mockState.browserWindowCalls).toBe(0);
            abortWhileQueued.abort(new DOMException('Cancel queued', 'AbortError'));
            await expect(blockedOpen).rejects.toMatchObject({name: 'AbortError'});
        } finally {
            occupant.release();
        }
        expect(mainJobBroker.getSnapshot().active).toBe(0);

        // With capacity free, omitting broker/brokerRun still charges mainJobBroker until close().
        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0004',
                isRecordedProcessRunning: async () => false,
            },
        });
        expect(mainJobBroker.getSnapshot().active).toBe(1);
        await job.close({keepStagedOutputs: false});
        expect(mainJobBroker.getSnapshot().active).toBe(0);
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
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0005',
                isRecordedProcessRunning: async () => false,
            },
        });
        expect(liveJob.getMetrics().terminationProven).toBeNull();
        await expect(liveJob.cleanupStagedOutputs()).rejects.toMatchObject({code: 'INVALID_STATE'});
        expect(existsSync(liveJob.stagedDir)).toBe(true);

        // After proven close with keepStagedOutputs: true, terminationProven === true -> cleanupStagedOutputs deletes jobDir.
        const closed = await liveJob.close({keepStagedOutputs: true});
        expect(closed.terminationProven).toBe(true);
        expect(existsSync(liveJob.stagedDir)).toBe(true);
        await liveJob.cleanupStagedOutputs();
        expect(existsSync(liveJob.stagedDir)).toBe(false);

        // Unproven termination: terminationProven === false -> refuses with TERMINATION_UNPROVEN and keeps scratch.
        const unprovenBroker = createTestBroker();
        const unprovenJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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
        await expect(unprovenJob.close({keepStagedOutputs: false})).rejects.toMatchObject({code: 'TERMINATION_UNPROVEN'});
        expect(unprovenJob.getMetrics().terminationProven).toBe(false);
        await expect(unprovenJob.cleanupStagedOutputs()).rejects.toMatchObject({code: 'TERMINATION_UNPROVEN'});
        expect(existsSync(unprovenJob.stagedDir)).toBe(true);
    });

    it('S8: rejects missing or invalid userUnit on renderPage without silently defaulting to 1', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0007',
                isRecordedProcessRunning: async () => false,
            },
        });
        try {
            for (const invalidUserUnit of [undefined, 0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
                await expect(
                    job.renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 80},
                        rotation: 0,
                        userUnit: invalidUserUnit as unknown as number,
                        dpi: 72,
                    }),
                ).rejects.toMatchObject({code: 'INVALID_MESSAGE'});
            }
            expect(mockState.receivedMainMessages.some((m) => m.type === 'render')).toBe(false);
        } finally {
            await job.close({keepStagedOutputs: false});
        }
    });

    it('S9: sets scratchRemoved to true only when recursive job directory deletion actually succeeds', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();

        // Case 1: rm(jobDir) fails -> scratchRemoved MUST be false.
        const failingJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0008',
                isRecordedProcessRunning: async () => false,
            },
        });
        const failingJobDir = join(failingJob.stagedDir, '..');
        mockState.failRmPredicate = (target) => target === failingJobDir;
        const failedRemoveClose = await failingJob.close({keepStagedOutputs: false});
        expect(failedRemoveClose.terminationProven).toBe(true);
        expect(failedRemoveClose.scratchRemoved).toBe(false);
        expect(existsSync(failingJobDir)).toBe(true);

        // Case 2: rm(jobDir) succeeds -> scratchRemoved is true.
        mockState.failRmPredicate = null;
        const cleanJob = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '1000.0009',
                isRecordedProcessRunning: async () => false,
            },
        });
        const cleanJobDir = join(cleanJob.stagedDir, '..');
        const cleanClose = await cleanJob.close({keepStagedOutputs: false});
        expect(cleanClose.terminationProven).toBe(true);
        expect(cleanClose.scratchRemoved).toBe(true);
        expect(existsSync(cleanJobDir)).toBe(false);
    });

    it('S2-R1: captures exclusive PID and start time on loadURL cancellation before win.destroy() to prove exit and release broker lease', async () => {
        mockState.appReady = true;

        // Case 1: Abort during pending loadURL captures exclusive PID + startTime BEFORE win.destroy(),
        // proves renderer exit cleanly, releases broker lease, removes scratch, and rejects with AbortError.
        {
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            const controller = new AbortController();
            const expectedPid = mockState.nextPid;
            let loadStarted!: () => void;
            const loadStartedPromise = new Promise<void>((resolve) => {
                loadStarted = resolve;
            });
            mockState.loadUrlImpl = async () => {
                loadStarted();
                await new Promise<void>(() => {
                    // Stays pending until aborted.
                });
            };

            let capturedBeforeDestroy = false;
            const inspectedPids: number[] = [];
            const openPromise = openPdfRasterJob({
                sourcePath: fixtures.pdfPath,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                broker,
                signal: controller.signal,
                processOps: {
                    getAllWebContents: () => [{id: 1, isDestroyed: () => false, getOSProcessId: () => 1111}],
                    readProcessStartTime: async (pid) => {
                        inspectedPids.push(pid);
                        capturedBeforeDestroy = mockState.destroyedWindows === 0;
                        return '2000.0001';
                    },
                    isRecordedProcessRunning: async () => false,
                },
            });

            await loadStartedPromise;
            expect(broker.getSnapshot().active).toBe(1);
            controller.abort(new DOMException('Canceled during loadURL', 'AbortError'));

            await expect(openPromise).rejects.toMatchObject({name: 'AbortError'});
            expect(inspectedPids).toEqual([expectedPid]);
            expect(capturedBeforeDestroy).toBe(true);
            expect(mockState.destroyedWindows).toBe(1);
            expect(broker.getSnapshot().active).toBe(0);
            expect(await readdir(fixtures.scratchRoot)).toEqual([]);
        }

        // Case 2: Abort observed immediately as loadURL resolves (before post-loadURL identity capture).
        {
            mockState.destroyedWindows = 0;
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            const controller = new AbortController();
            const expectedPid = mockState.nextPid;
            mockState.loadUrlImpl = async () => {
                controller.abort(new DOMException('Canceled as loadURL completed', 'AbortError'));
            };

            let capturedBeforeDestroy = false;
            const openPromise = openPdfRasterJob({
                sourcePath: fixtures.pdfPath,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                broker,
                signal: controller.signal,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async (pid) => {
                        expect(pid).toBe(expectedPid);
                        capturedBeforeDestroy = mockState.destroyedWindows === 0;
                        return '2000.0002';
                    },
                    isRecordedProcessRunning: async () => false,
                },
            });

            await expect(openPromise).rejects.toMatchObject({name: 'AbortError'});
            expect(capturedBeforeDestroy).toBe(true);
            expect(mockState.destroyedWindows).toBe(1);
            expect(broker.getSnapshot().active).toBe(0);
            expect(await readdir(fixtures.scratchRoot)).toEqual([]);
        }

        // Case 3: Abort during loadURL when PID is shared with another WebContents -> NEVER attribute or signal;
        // retains broker lease and scratch with TERMINATION_UNPROVEN!
        {
            mockState.destroyedWindows = 0;
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            const controller = new AbortController();
            const sharedPid = mockState.nextPid;
            mockState.loadUrlImpl = async () => {
                controller.abort(new DOMException('Canceled with shared PID', 'AbortError'));
            };

            let startTimeCalls = 0;
            let killCalls = 0;
            let caught: unknown;
            try {
                await openPdfRasterJob({
                    sourcePath: fixtures.pdfPath,
                    scratchRoot: fixtures.scratchRoot,
                    assetsDir: fixtures.assetsDir,
                    pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                    broker,
                    signal: controller.signal,
                    processOps: {
                        getAllWebContents: () => [{id: 9999, isDestroyed: () => false, getOSProcessId: () => sharedPid}],
                        readProcessStartTime: async () => {
                            startTimeCalls += 1;
                            return '2000.0003';
                        },
                        killPid: () => {
                            killCalls += 1;
                        },
                    },
                });
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(PdfRasterHostError);
            expect((caught as PdfRasterHostError).code).toBe('TERMINATION_UNPROVEN');
            expect(getUnprovenNativeTerminationDetail(caught)).toBeTruthy();
            expect(startTimeCalls).toBe(0);
            expect(killCalls).toBe(0);
            expect(broker.getSnapshot().active).toBe(1);
            expect((await readdir(fixtures.scratchRoot)).length).toBe(1);
        }

        // Case 4: Abort during loadURL when readProcessStartTime is unavailable -> retains lease & scratch (TERMINATION_UNPROVEN).
        {
            mockState.destroyedWindows = 0;
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            const controller = new AbortController();
            mockState.loadUrlImpl = async () => {
                controller.abort(new DOMException('Canceled with unavailable startTime', 'AbortError'));
            };

            let caught: unknown;
            try {
                await openPdfRasterJob({
                    sourcePath: fixtures.pdfPath,
                    scratchRoot: fixtures.scratchRoot,
                    assetsDir: fixtures.assetsDir,
                    pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                    broker,
                    signal: controller.signal,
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

        // Case 5: Abort during loadURL before Chromium spawns an OS renderer process (getOSProcessId() === 0)
        // destroys the unborn window and releases broker lease & scratch cleanly rather than retaining them forever.
        {
            mockState.destroyedWindows = 0;
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            const controller = new AbortController();
            const previousNextPid = mockState.nextPid;
            mockState.nextPid = 0;
            mockState.loadUrlImpl = async () => {
                controller.abort(new DOMException('Canceled before renderer process spawn', 'AbortError'));
            };
            try {
                await expect(
                    openPdfRasterJob({
                        sourcePath: fixtures.pdfPath,
                        scratchRoot: fixtures.scratchRoot,
                        assetsDir: fixtures.assetsDir,
                        pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                        broker,
                        signal: controller.signal,
                        processOps: {
                            getAllWebContents: () => [],
                        },
                    }),
                ).rejects.toMatchObject({name: 'AbortError'});
                expect(mockState.destroyedWindows).toBe(1);
                expect(broker.getSnapshot().active).toBe(0);
                expect(await readdir(fixtures.scratchRoot)).toEqual([]);
            } finally {
                mockState.nextPid = previousNextPid;
            }
        }
    });
});

describe('P2-05 raster host layer policy, complexity admission, caller presets, and geometry probe', () => {
    const MIB = 1024 * 1024;

    it('bumps protocol version to 2 and validates layerPolicy and probePage/pageProbed protocol frames', () => {
        expect(PDF_RASTER_PROTOCOL_VERSION).toBe(2);
        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'probePage',
                job: 'job-p2',
                seq: 1,
                page: 1,
                deadline: Date.now() + 5_000,
            }),
        ).not.toBeNull();
        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'pageProbed',
                job: 'job-p2',
                seq: 1,
                page: 1,
                view: [0, 0, 612, 792],
                userUnit: 2.5,
                rotate: 90,
            }),
        ).not.toBeNull();
        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'render',
                job: 'job-p2',
                seq: 2,
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                width: 100,
                height: 100,
                intent: 'display',
                layerPolicy: 'pdf-default',
                annotations: 'enable',
                channels: 3,
                deadline: Date.now() + 5_000,
            }),
        ).toMatchObject({layerPolicy: 'pdf-default'});
        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'render',
                job: 'job-p2',
                seq: 2,
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                width: 100,
                height: 100,
                intent: 'display',
                layerPolicy: 'bogus-policy',
                annotations: 'enable',
                channels: 3,
                deadline: Date.now() + 5_000,
            }),
        ).toBeNull();
    });

    it('exposes exact D22 caller-limit presets and enforces maxJobTotalPixels across pages', async () => {
        expect(PDF_RASTER_LIMIT_PRESETS.default).toEqual({maxPixels: 45_000_000, maxDimensionPx: 40_000});
        expect(PDF_RASTER_LIMIT_PRESETS.ocr).toEqual({maxPixels: 45_000_000, maxDimensionPx: 40_000});
        expect(PDF_RASTER_LIMIT_PRESETS.optimize).toEqual({maxPixels: 80_000_000, maxDimensionPx: 40_000});
        expect(PDF_RASTER_LIMIT_PRESETS.printRasterFallback).toEqual({
            maxPixels: 64_000_000,
            maxDimensionPx: 65_535,
            maxJobTotalPixels: 64_000_000,
        });
        expect(PDF_RASTER_LIMIT_PRESETS.imageExport).toEqual({maxPixels: 67_076_100, maxDimensionPx: 8_190});
        expect(PDF_RASTER_LIMIT_PRESETS.scanCleanupBasePreview).toEqual({maxPixels: 4_000_000, maxDimensionPx: 40_000});
        expect(PDF_RASTER_LIMIT_PRESETS.scanCleanupConversionTonal).toEqual({maxPixels: 80_000_000, maxDimensionPx: 40_000});
        expect(PDF_RASTER_LIMIT_PRESETS.scanCleanupConversionBw).toEqual({maxPixels: 160_000_000, maxDimensionPx: 40_000});
        expect(resolvePdfRasterLimitPreset('printRasterFallback')).toEqual(PDF_RASTER_LIMIT_PRESETS.printRasterFallback);

        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        const pnmBytes = encodePnm(4, 4, 3, new Uint8Array(4 * 4 * 3).fill(180));
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({type: 'opened', job: msg.job, numPages: 3});
            } else if (msg.type === 'render') {
                const blobUrl = `blob:${PDF_RASTER_HOST_ORIGIN}/preset-${msg.seq}`;
                mockState.downloadPayloads.set(blobUrl, {bytes: pnmBytes});
                port.sendToMain({type: 'pageReady', job: msg.job, seq: msg.seq, bytes: pnmBytes.byteLength, blobUrl});
            } else if (msg.type === 'pageAck') {
                port.sendToMain({type: 'pageReleased', job: msg.job, seq: msg.seq});
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({type: 'closed', job: msg.job});
            }
        };

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            limitPreset: 'printRasterFallback',
            maxJobTotalPixels: 24,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0001',
                isRecordedProcessRunning: async () => false,
            },
        });
        try {
            // Page 1: 16 pixels fits inside 24-pixel job total.
            await job.renderPage({
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                rotation: 0,
                userUnit: 1,
                dpi: 72,
            });
            // Page 2: 16 + 16 = 32 > 24 -> refused BEFORE painting with RASTER_TOO_LARGE.
            const rendersBefore = mockState.receivedMainMessages.filter((m) => m.type === 'render').length;
            await expect(
                job.renderPage({
                    page: 2,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                }),
            ).rejects.toMatchObject({code: 'RASTER_TOO_LARGE'});
            expect(mockState.receivedMainMessages.filter((m) => m.type === 'render').length).toBe(rendersBefore);
        } finally {
            await job.close({keepStagedOutputs: false});
        }
    });

    it('computes exact D21 complexity estimates and refuses pages exceeding lease budget before painting', async () => {
        const limits = resolvePdfRasterOpenLimits({});
        const base = estimatePdfRasterResources(limits).estimatedResidentBytes;
        expect(base).toBe(142 * MIB + 1024 * 3);

        // Simple 160 MP: base + 112 MiB = 254 MiB (+ row scratch).
        const simple160 = estimatePdfRasterPageResources(limits, {
            pagePixels: 160_000_000,
            hasTransparencyGroup: false,
            inventoryComplete: true,
            largestImagesDecodedBytes: [0, 0],
        });
        expect(simple160.estimatedResidentBytes).toBe(base + 112 * MIB);

        // complex49.pdf: 49 MP (>45M) + transparency group + 2048x2048x4 (16 MiB) = 526 MiB (+ row scratch) >= 460 MiB.
        const complex49 = estimatePdfRasterPageResources(limits, {
            pagePixels: 49_000_000,
            hasTransparencyGroup: true,
            inventoryComplete: true,
            largestImagesDecodedBytes: [2048 * 2048 * 4, 0],
        });
        expect(complex49.estimatedResidentBytes).toBe(base + 112 * MIB + 256 * MIB + 16 * MIB);
        expect(complex49.estimatedResidentBytes).toBeGreaterThanOrEqual(460 * MIB);
        expect(complex49.estimatedResidentBytes).toBeGreaterThan(PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES);

        // Missing complexity counts as hasTransparencyGroup: true (+256 MiB).
        expect(estimatePdfRasterPageResources(limits).estimatedResidentBytes).toBe(base + 256 * MIB);
        // Incomplete inventory counts the same as transparency group (+256 MiB).
        expect(
            estimatePdfRasterPageResources(limits, {
                pagePixels: 1_000_000,
                hasTransparencyGroup: false,
                inventoryComplete: false,
                largestImagesDecodedBytes: [0, 0],
            }).estimatedResidentBytes,
        ).toBe(base + 256 * MIB);
        // Each of the two largest images clamps at 128 MiB.
        expect(
            estimatePdfRasterPageResources(limits, {
                pagePixels: 1_000_000,
                hasTransparencyGroup: false,
                inventoryComplete: true,
                largestImagesDecodedBytes: [300 * MIB, 300 * MIB],
            }).estimatedResidentBytes,
        ).toBe(base + 256 * MIB);

        // Enclosing lease with 256 MiB refuses complex49 (526 MiB) with COMPLEXITY_BUDGET_EXCEEDED BEFORE painting.
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:complexity-budget',
                kind: 'test-parent',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 256 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            },
            async (brokerRun) => {
                const job = await openPdfRasterJob({
                    sourcePath: fixtures.pdfPath,
                    scratchRoot: fixtures.scratchRoot,
                    assetsDir: fixtures.assetsDir,
                    pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                    brokerRun,
                    limitPreset: 'optimize',
                    processOps: {
                        getAllWebContents: () => [],
                        readProcessStartTime: async () => '3000.0002',
                        isRecordedProcessRunning: async () => false,
                    },
                });
                try {
                    await expect(
                        job.renderPage({
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            complexity: {
                                pagePixels: 49_000_000,
                                hasTransparencyGroup: true,
                                inventoryComplete: true,
                                largestImagesDecodedBytes: [16 * MIB, 0],
                            },
                        }),
                    ).rejects.toMatchObject({code: 'COMPLEXITY_BUDGET_EXCEEDED'});
                    // Ordinary omission (complexity key omitted completely) also fails closed on <= 45 MP pages before painting (S2)!
                    await expect(
                        job.renderPage({
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                        }),
                    ).rejects.toMatchObject({code: 'COMPLEXITY_BUDGET_EXCEEDED'});
                    expect(mockState.receivedMainMessages.some((m) => m.type === 'render')).toBe(false);
                } finally {
                    await job.close({keepStagedOutputs: false});
                }
            },
        );
    });

    it('S2: enforces per-page conservative D21 admission and exclusive flight on omitted complexity and mixed batches', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const pnmBytes = encodePnm(4, 4, 3, new Uint8Array(4 * 4 * 3).fill(195));
        const cheapKnownComplexity = {
            pagePixels: 16,
            hasTransparencyGroup: false,
            inventoryComplete: true,
            largestImagesDecodedBytes: [0, 0] as const,
        };

        // 1. Mixed batch (page 1 cheap known + page 2 omitted complexity): standalone lease sizes to max (~398 MiB),
        //    page 1 runs in shared flight, page 2 runs in exclusive flight (never inheriting page 1's cheap inventory!).
        const observedFlightByPage = new Map<number, {sharedActive: number; exclusiveActive: boolean}>();
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({type: 'opened', job: msg.job, numPages: 2});
            } else if (msg.type === 'render') {
                const snap = getPdfRasterHostFlightSnapshot();
                observedFlightByPage.set(msg.page, {
                    sharedActive: snap.sharedActive,
                    exclusiveActive: snap.exclusiveActive,
                });
                const blobUrl = `blob:${PDF_RASTER_HOST_ORIGIN}/mixed-${msg.seq}`;
                mockState.downloadPayloads.set(blobUrl, {bytes: pnmBytes});
                port.sendToMain({type: 'pageReady', job: msg.job, seq: msg.seq, bytes: pnmBytes.byteLength, blobUrl});
            } else if (msg.type === 'pageAck') {
                port.sendToMain({type: 'pageReleased', job: msg.job, seq: msg.seq});
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({type: 'closed', job: msg.job});
            }
        };

        const broker = createTestBroker();
        const acquireSpy = vi.spyOn(broker, 'acquire');
        const batch = await rasterizePdfPagesWithHost({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0010',
                isRecordedProcessRunning: async () => false,
            },
            pages: [
                {
                    page: 1,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    complexity: cheapKnownComplexity,
                },
                {
                    page: 2,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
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
            expect(observedFlightByPage.get(1)).toEqual({sharedActive: 1, exclusiveActive: false});
            expect(observedFlightByPage.get(2)).toEqual({sharedActive: 0, exclusiveActive: true});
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
                resources: {cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 1, ioWeight: 2},
            },
            async (brokerRun) => {
                await expect(
                    rasterizePdfPagesWithHost({
                        sourcePath: fixtures.pdfPath,
                        scratchRoot: fixtures.scratchRoot,
                        assetsDir: fixtures.assetsDir,
                        pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                        brokerRun,
                        processOps: {
                            getAllWebContents: () => [],
                            readProcessStartTime: async () => '3000.0011',
                            isRecordedProcessRunning: async () => false,
                        },
                        pages: [
                            {
                                page: 1,
                                box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                                rotation: 0,
                                userUnit: 1,
                                dpi: 72,
                                complexity: cheapKnownComplexity,
                            },
                            {
                                page: 2,
                                box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                                rotation: 0,
                                userUnit: 1,
                                dpi: 72,
                            },
                        ],
                    }),
                ).rejects.toMatchObject({code: 'COMPLEXITY_BUDGET_EXCEEDED'});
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
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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
                    box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    complexity: cheapKnownComplexity,
                },
                {
                    page: 2,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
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
            expect(observedFlightByPage.get(1)).toEqual({sharedActive: 1, exclusiveActive: false});
            expect(observedFlightByPage.get(2)).toEqual({sharedActive: 0, exclusiveActive: true});
        } finally {
            await mixedWithTopLevelCheap.cleanupStagedOutputs();
        }
        expect(topLevelBroker.getSnapshot().active).toBe(0);
    });

    it('admits pages above 384 MiB alone with no sibling render in flight', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 2 * 1024 * MIB,
            nativeProcesses: 4,
            ioWeight: 16,
        });
        const pnmBytes = encodePnm(4, 4, 3, new Uint8Array(4 * 4 * 3).fill(210));
        let activeRenders = 0;
        let maxConcurrentDuringExclusive = 0;
        let exclusiveActive = false;
        let releaseExclusiveRender!: () => void;
        const exclusiveRenderDispatched = new Promise<void>((resolve) => {
            mockState.onMainMessage = (msg, port) => {
                if (msg.type === 'open') {
                    port.sendToMain({type: 'opened', job: msg.job, numPages: 1});
                } else if (msg.type === 'render') {
                    activeRenders += 1;
                    if (exclusiveActive) {
                        maxConcurrentDuringExclusive = Math.max(maxConcurrentDuringExclusive, activeRenders);
                    }
                    const blobUrl = `blob:${PDF_RASTER_HOST_ORIGIN}/excl-${msg.job}-${msg.seq}`;
                    mockState.downloadPayloads.set(blobUrl, {bytes: pnmBytes});
                    if (msg.width === 4 && msg.height === 4 && exclusiveActive) {
                        resolve();
                        void new Promise<void>((r) => {
                            releaseExclusiveRender = r;
                        }).then(() => {
                            activeRenders -= 1;
                            port.sendToMain({type: 'pageReady', job: msg.job, seq: msg.seq, bytes: pnmBytes.byteLength, blobUrl});
                        });
                    } else {
                        activeRenders -= 1;
                        port.sendToMain({type: 'pageReady', job: msg.job, seq: msg.seq, bytes: pnmBytes.byteLength, blobUrl});
                    }
                } else if (msg.type === 'pageAck') {
                    port.sendToMain({type: 'pageReleased', job: msg.job, seq: msg.seq});
                } else if (msg.type === 'close' || msg.type === 'cancel') {
                    port.sendToMain({type: 'closed', job: msg.job});
                }
            };
        });

        const processOps = {
            getAllWebContents: () => [],
            readProcessStartTime: async () => '3000.0003',
            isRecordedProcessRunning: async () => false,
        };

        // Open two jobs with large enclosing leases so broker capacity allows both, proving the exclusive gate serializes >384 MiB!
        await broker.run(
            {
                ownerId: 'test:exclusive-flight',
                kind: 'test-parent',
                priority: 'user',
                resources: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 1024 * MIB,
                    nativeProcesses: 2,
                    ioWeight: 4,
                },
            },
            async (brokerRun) => {
                const jobExclusive = await openPdfRasterJob({
                    sourcePath: fixtures.pdfPath,
                    scratchRoot: fixtures.scratchRoot,
                    assetsDir: fixtures.assetsDir,
                    pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                    brokerRun,
                    processOps,
                });
                const jobSibling = await openPdfRasterJob({
                    sourcePath: fixtures.pdfPath,
                    scratchRoot: fixtures.scratchRoot,
                    assetsDir: fixtures.assetsDir,
                    pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                    brokerRun,
                    processOps,
                });
                try {
                    exclusiveActive = true;
                    const exclusivePromise = jobExclusive.renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 72,
                        complexity: {
                            pagePixels: 49_000_000,
                            hasTransparencyGroup: true,
                            inventoryComplete: true,
                            largestImagesDecodedBytes: [16 * MIB, 0],
                        },
                    });
                    await exclusiveRenderDispatched;

                    let siblingCompleted = false;
                    const siblingPromise = jobSibling
                        .renderPage({
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            complexity: {
                                pagePixels: 16,
                                hasTransparencyGroup: false,
                                inventoryComplete: true,
                                largestImagesDecodedBytes: [0, 0],
                            },
                        })
                        .then((res) => {
                            siblingCompleted = true;
                            return res;
                        });

                    for (let tick = 0; tick < 8; tick += 1) {
                        await Promise.resolve();
                    }
                    expect(getPdfRasterHostFlightSnapshot()).toMatchObject({exclusiveActive: true, sharedActive: 0});
                    expect(siblingCompleted).toBe(false);
                    expect(maxConcurrentDuringExclusive).toBe(1);

                    releaseExclusiveRender();
                    await exclusivePromise;
                    exclusiveActive = false;
                    await siblingPromise;
                    expect(siblingCompleted).toBe(true);
                } finally {
                    await jobExclusive.close({keepStagedOutputs: false});
                    await jobSibling.close({keepStagedOutputs: false});
                }
            },
        );
    });

    it('guards pdf-default OptionalContentConfig runtime shape and fails closed with LAYER_POLICY_UNAVAILABLE', async () => {
        // 1. Valid shape calls setVisibility(id, visible, false) for every group.
        const calls: Array<[string, boolean, boolean | undefined]> = [];
        const fakeConfig = {
            serializable: {
                groupState: new Map([
                    ['g1', {visible: true, userSet: false}],
                    ['g2', {visible: false, userSet: false}],
                ]),
            },
            setVisibility: (id: string, visible: boolean, preserveRB?: boolean) => {
                calls.push([id, visible, preserveRB]);
            },
        };
        const resolved = await resolvePdfDefaultOptionalContentConfig({getOptionalContentConfig: async () => fakeConfig}, 'display');
        expect(resolved).toBe(fakeConfig);
        expect(calls).toEqual([
            ['g1', true, false],
            ['g2', false, false],
        ]);

        // 2. Missing getOptionalContentConfig, serializable, groupState, or malformed entry fail closed.
        await expect(resolvePdfDefaultOptionalContentConfig({}, 'display')).rejects.toBeInstanceOf(PdfRasterLayerPolicyUnavailableError);
        await expect(
            resolvePdfDefaultOptionalContentConfig({getOptionalContentConfig: async () => ({setVisibility: () => {}})}, 'display'),
        ).rejects.toBeInstanceOf(PdfRasterLayerPolicyUnavailableError);
        await expect(
            resolvePdfDefaultOptionalContentConfig(
                {getOptionalContentConfig: async () => ({serializable: {groupState: null}, setVisibility: () => {}})},
                'display',
            ),
        ).rejects.toBeInstanceOf(PdfRasterLayerPolicyUnavailableError);
        await expect(
            resolvePdfDefaultOptionalContentConfig(
                {
                    getOptionalContentConfig: async () => ({
                        serializable: {groupState: [['g1', {visible: 'yes'}]]},
                        setVisibility: () => {},
                    }),
                },
                'display',
            ),
        ).rejects.toBeInstanceOf(PdfRasterLayerPolicyUnavailableError);

        // 3. Host forwards layerPolicy and surfaces renderer LAYER_POLICY_UNAVAILABLE + handles probePage.
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({type: 'opened', job: msg.job, numPages: 2});
            } else if (msg.type === 'probePage') {
                port.sendToMain({
                    type: 'pageProbed',
                    job: msg.job,
                    seq: msg.seq,
                    page: msg.page,
                    view: [10, 20, 210, 120],
                    userUnit: 2.5,
                    rotate: 90,
                });
            } else if (msg.type === 'render') {
                port.sendToMain({
                    type: 'failed',
                    job: msg.job,
                    seq: msg.seq,
                    stage: 'render',
                    code: 'LAYER_POLICY_UNAVAILABLE',
                    reason: 'Missing serializable.groupState',
                });
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({type: 'closed', job: msg.job});
            }
        };

        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0004',
                isRecordedProcessRunning: async () => false,
            },
        });
        try {
            const probed = await job.probePage!({page: 1});
            expect(probed).toMatchObject({page: 1, view: [10, 20, 210, 120], userUnit: 2.5, rotate: 90});

            await expect(
                job.renderPage({
                    page: 1,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    layerPolicy: 'pdf-default',
                }),
            ).rejects.toMatchObject({code: 'LAYER_POLICY_UNAVAILABLE'});
            const renderFrame = mockState.receivedMainMessages.find((m) => m.type === 'render');
            expect(renderFrame).toMatchObject({layerPolicy: 'pdf-default'});
        } finally {
            await job.close({keepStagedOutputs: false});
        }
    });

    it('S1: standalone openPdfRasterJob with derivedView retains stage and throws TERMINATION_UNPROVEN on dispose when renderer exit is unproven', async () => {
        mockState.appReady = true;
        const fixtures = await makeMockHostFixtures();
        const broker = createTestBroker();
        const cropFixturePath = join(import.meta.dirname, '..', '..', 'fixtures', 'pdf-raster', 'crop.pdf');
        const view = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: cropFixturePath,
            pages: [1],
            scratchRoot: fixtures.scratchRoot,
            broker,
        });

        let nowMs = 0;
        const job = await openPdfRasterJob({
            sourcePath: view.path,
            derivedView: view,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            graceExitMs: 5,
            sigtermWaitMs: 5,
            sigkillWaitMs: 5,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0020',
                isRecordedProcessRunning: async () => true,
                killPid: () => {},
                delay: async () => {},
                now: () => {
                    nowMs += 10;
                    return nowMs;
                },
            },
        });

        await expect(job.close({keepStagedOutputs: false})).rejects.toMatchObject({code: 'TERMINATION_UNPROVEN'});
        let disposeErr: unknown;
        try {
            await view.dispose();
        } catch (error) {
            disposeErr = error;
        }
        expect(disposeErr).toBeInstanceOf(PdfDerivedViewError);
        expect((disposeErr as PdfDerivedViewError).code).toBe('TERMINATION_UNPROVEN');
        expect(getUnprovenNativeTerminationDetail(disposeErr)).toBeTruthy();
        expect(existsSync(view.stageDir)).toBe(true);
    });

    it('S4: dispatched probePage and renderPage deadline timeouts tear down renderer and hold flight slot until exit (or retain on unproven exit)', async () => {
        mockState.appReady = true;

        // Case 1: Dispatched probePage deadline tears down renderer before rejecting with DEADLINE_EXCEEDED.
        {
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            mockState.onMainMessage = (msg, port) => {
                if (msg.type === 'open') {
                    port.sendToMain({type: 'opened', job: msg.job, numPages: 1});
                } else if (msg.type === 'close' || msg.type === 'cancel') {
                    port.sendToMain({type: 'closed', job: msg.job});
                }
                // Deliberately ignore 'probePage' so the main deadline timer fires!
            };
            const job = await openPdfRasterJob({
                sourcePath: fixtures.pdfPath,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                broker,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async () => '3000.0030',
                    isRecordedProcessRunning: async () => false,
                },
            });
            await expect(job.probePage!({page: 1, timeoutMs: 15})).rejects.toMatchObject({code: 'DEADLINE_EXCEEDED'});
            expect(mockState.receivedMainMessages.some((m) => m.type === 'cancel')).toBe(true);
            expect(mockState.destroyedWindows).toBe(1);
            expect(job.getMetrics().terminationProven).toBe(true);
            expect(broker.getSnapshot().active).toBe(0);
        }

        // Case 2: Dispatched renderPage deadline holds the flight slot UNTIL renderer exit proof resolves, then releases it!
        {
            mockState.destroyedWindows = 0;
            mockState.receivedMainMessages.length = 0;
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            const flightGate = new PdfRasterFlightGate();
            mockState.onMainMessage = (msg, port) => {
                if (msg.type === 'open') {
                    port.sendToMain({type: 'opened', job: msg.job, numPages: 1});
                } else if (msg.type === 'close' || msg.type === 'cancel') {
                    port.sendToMain({type: 'closed', job: msg.job});
                }
                // Deliberately ignore 'render' so the main deadline timer fires!
            };

            let exitCheckEntered!: () => void;
            const exitCheckEnteredPromise = new Promise<void>((res) => {
                exitCheckEntered = res;
            });
            let releaseExitCheck!: () => void;
            const exitCheckGate = new Promise<void>((res) => {
                releaseExitCheck = res;
            });
            const job = await openPdfRasterJob({
                sourcePath: fixtures.pdfPath,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                broker,
                flightGate,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async () => '3000.0031',
                    isRecordedProcessRunning: async () => {
                        exitCheckEntered();
                        await exitCheckGate;
                        return false;
                    },
                },
            });

            const renderPromise = job.renderPage({
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10},
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                timeoutMs: 15,
            });
            await exitCheckEnteredPromise;
            // While awaiting renderer exit proof, the exclusive flight slot MUST STILL BE HELD!
            expect(flightGate.getSnapshot()).toMatchObject({exclusiveActive: true, sharedActive: 0});
            expect(mockState.destroyedWindows).toBe(1);

            releaseExitCheck();
            await expect(renderPromise).rejects.toMatchObject({code: 'DEADLINE_EXCEEDED'});
            expect(flightGate.getSnapshot()).toMatchObject({exclusiveActive: false, sharedActive: 0});
            expect(job.getMetrics().terminationProven).toBe(true);
            expect(broker.getSnapshot().active).toBe(0);
        }

        // Case 3: Dispatched renderPage deadline with UNPROVEN exit retains the flight slot and throws TERMINATION_UNPROVEN!
        {
            const fixtures = await makeMockHostFixtures();
            const broker = createTestBroker();
            const flightGate = new PdfRasterFlightGate();
            mockState.onMainMessage = (msg, port) => {
                if (msg.type === 'open') {
                    port.sendToMain({type: 'opened', job: msg.job, numPages: 1});
                } else if (msg.type === 'close' || msg.type === 'cancel') {
                    port.sendToMain({type: 'closed', job: msg.job});
                }
            };
            let nowMs = 0;
            let rendererAlive = true;
            const job = await openPdfRasterJob({
                sourcePath: fixtures.pdfPath,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                broker,
                flightGate,
                graceExitMs: 5,
                sigtermWaitMs: 5,
                sigkillWaitMs: 5,
                lateExitPollMs: 5,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async () => '3000.0032',
                    isRecordedProcessRunning: async (_pid, startTime) => (startTime === '3000.0032' ? rendererAlive : false),
                    killPid: () => {},
                    delay: async () => {},
                    now: () => {
                        nowMs += 10;
                        return nowMs;
                    },
                },
            });
            await expect(
                job.renderPage({
                    page: 1,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    timeoutMs: 15,
                }),
            ).rejects.toMatchObject({code: 'TERMINATION_UNPROVEN'});
            expect(flightGate.getSnapshot()).toMatchObject({
                exclusiveActive: true,
                sharedActive: 0,
                unprovenExclusiveHold: true,
            });
            expect(broker.getSnapshot().active).toBe(1);
            // S9: Subsequent acquisitions against the poisoned gate reject promptly instead of hanging forever.
            await expect(flightGate.acquireShared()).rejects.toMatchObject({
                name: 'PdfRasterHostError',
                code: 'TERMINATION_UNPROVEN',
            });
            await expect(flightGate.acquireExclusive()).rejects.toMatchObject({
                name: 'PdfRasterHostError',
                code: 'TERMINATION_UNPROVEN',
            });

            // Once the renderer PID + creation time later exits after K1 timeout, the production caller's
            // late exit proof releases the retained exclusive hold and the gate recovers cleanly.
            rendererAlive = false;
            await vi.waitFor(
                () => {
                    expect(flightGate.getSnapshot()).toEqual({
                        sharedActive: 0,
                        exclusiveActive: false,
                        queued: 0,
                        unprovenExclusiveHold: false,
                    });
                },
                {timeout: 1_000, interval: 10},
            );
            const releaseAfterRecovery = await flightGate.acquireExclusive();
            expect(flightGate.getSnapshot()).toEqual({
                sharedActive: 0,
                exclusiveActive: true,
                queued: 0,
                unprovenExclusiveHold: false,
            });
            releaseAfterRecovery();
            expect(flightGate.getSnapshot()).toEqual({
                sharedActive: 0,
                exclusiveActive: false,
                queued: 0,
                unprovenExclusiveHold: false,
            });
        }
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
                port.sendToMain({type: 'opened', job: msg.job, numPages: 1});
            } else if (msg.type === 'render') {
                renderPort = port;
                renderJobId = msg.job;
                renderDispatched();
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({type: 'closed', job: msg.job});
            }
        };

        try {
            const job = await openPdfRasterJob({
                sourcePath: view.path,
                derivedView: view,
                scratchRoot: fixtures.scratchRoot,
                assetsDir: fixtures.assetsDir,
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
                broker,
                processOps: {
                    getAllWebContents: () => [],
                    readProcessStartTime: async () => '3000.0040',
                    isRecordedProcessRunning: async () => false,
                },
            });

            const renderPromise = job.renderPage({
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80},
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
            expect(rangeErrorFrame).toMatchObject({code: 'SOURCE_REPLACED'});
            await job.close({keepStagedOutputs: false});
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
        // Creating the view parks the PageOps worker's memory in this broker.
        const parkedSnapshot = broker.getSnapshot();
        expect(parkedSnapshot.parked.standaloneBytes).toBeGreaterThan(0);

        const jobA = await openPdfRasterJob({
            sourcePath: view.path,
            derivedView: view,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
            broker,
            processOps: {
                getAllWebContents: () => [],
                readProcessStartTime: async () => '3000.0050',
                isRecordedProcessRunning: async () => false,
            },
        });
        onTestFinished(async () => {
            await jobA.close({keepStagedOutputs: false});
            await view.dispose();
            await shutdownPdfPageOpsWorkers();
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
                pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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
                resources: {cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 1, ioWeight: 2},
            },
            async (brokerRun) => {
                await expect(
                    openPdfRasterJob({
                        sourcePath: view.path,
                        derivedView: view,
                        scratchRoot: fixtures.scratchRoot,
                        assetsDir: fixtures.assetsDir,
                        pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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
        await jobA.close({keepStagedOutputs: false});
        const disposed = await disposePromise;
        expect(disposed).toEqual({removed: true, terminationProven: true});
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
        await expect(queuedShared).rejects.toMatchObject({name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN'});
        await expect(queuedExclusive).rejects.toMatchObject({name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN'});
        expect(gate.getSnapshot()).toEqual({
            sharedActive: 0,
            exclusiveActive: true,
            queued: 0,
            unprovenExclusiveHold: true,
        });

        // Future acquisitions also reject promptly instead of hanging.
        await expect(gate.acquireShared()).rejects.toMatchObject({name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN'});
        await expect(gate.acquireExclusive()).rejects.toMatchObject({name: 'PdfRasterHostError', code: 'TERMINATION_UNPROVEN'});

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
        const pnmBytes = encodePnm(4, 4, 3, new Uint8Array(4 * 4 * 3).fill(175));

        mockState.onMainMessage = (msg, port) => {
            if (msg.type === 'open') {
                port.sendToMain({type: 'opened', job: msg.job, numPages: 2});
            } else if (msg.type === 'render') {
                if (msg.page === 1) {
                    const blobUrl = `blob:${PDF_RASTER_HOST_ORIGIN}/s10-page1-${msg.seq}`;
                    mockState.downloadPayloads.set(blobUrl, {bytes: pnmBytes});
                    port.sendToMain({type: 'pageReady', job: msg.job, seq: msg.seq, bytes: pnmBytes.byteLength, blobUrl});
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
            } else if (msg.type === 'pageAck') {
                port.sendToMain({type: 'pageReleased', job: msg.job, seq: msg.seq});
            } else if (msg.type === 'close' || msg.type === 'cancel') {
                port.sendToMain({type: 'closed', job: msg.job});
            }
        };

        const exitCheckEntered = Promise.withResolvers<void>();
        const releaseExitCheck = Promise.withResolvers<void>();
        const job = await openPdfRasterJob({
            sourcePath: fixtures.pdfPath,
            scratchRoot: fixtures.scratchRoot,
            assetsDir: fixtures.assetsDir,
            pdfjsAssetsDir: fixtures.pdfjsAssetsDir,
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
            box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
            rotation: 0,
            userUnit: 1,
            dpi: 72,
        });
        expect(existsSync(page1.outputPath)).toBe(true);

        // Page 2 (exclusive, omitted complexity) hits RANGE_LIMIT_EXCEEDED -> must run K1 teardown
        // BEFORE releasing the flight slot, while preserving page 1's staged file on disk!
        const page2Promise = job.renderPage({
            page: 2,
            box: {xPoints: 0, yPoints: 0, widthPoints: 4, heightPoints: 4},
            rotation: 0,
            userUnit: 1,
            dpi: 72,
        });

        await exitCheckEntered.promise;
        expect(flightGate.getSnapshot()).toMatchObject({exclusiveActive: true, sharedActive: 0});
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
        const closed = await job.close({keepStagedOutputs: false});
        expect(closed.terminationProven).toBe(true);
        expect(closed.scratchRemoved).toBe(true);
        expect(existsSync(page1.outputPath)).toBe(false);
    });
});
