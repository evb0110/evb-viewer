import { createHash } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { build } from 'esbuild';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import { expect, it, onTestFinished } from 'vitest';
import { analyzeBrowserScanCleanupPage, renderBrowserScanCleanupPreview } from '@app/platform/browser-api/browserScanCleanupWasm';
import { BROWSER_SCAN_CLEANUP_WASM_PATH } from '@app/platform/browser/browserToolWasmPaths';
import {
    decodeNativeScanCleanupOutputMetadataJson,
    decodeNativeScanCleanupPageMetadataJson,
    type TNativeScanCleanupOutputArtifactMetadataV3,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import type { IScanCleanupWasmAnalyzeRequest, IScanCleanupWasmRenderPreviewRequest } from '@contracts/scan-cleanup/browserScanCleanupWasm';
import type { TScanCleanupWasmOutcome } from '@contracts/scan-cleanup/browserScanCleanupWorker';
import { createOcrScanCleanupOptions } from '@contracts/scan-cleanup/ocrPreprocessing';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    runScanCleanupEngineCall,
    setScanCleanupEngineLaneOpenerForTests,
    shutdownScanCleanupEngineClient,
    withScanCleanupEngineSession,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import { createScanCleanupEngineHostAdapter } from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import {
    setScanCleanupEngineThreadsWasmPathOverrideForTests,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import { JobBroker } from '@electron/resources/jobBroker';
import { createDesktopEngineHostController, type IDesktopEngineUtilityProcess } from '@electron/utils/desktopEngineHostClient';
import {
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    serializeDesktopEngineError,
    type IDesktopEngineGroupAdapter,
    type IDesktopEngineGroupLaneInstance,
    type TDesktopEngineHostEvent,
} from '@electron/utils/desktopEngineHostProtocol';
import { encodePnm } from '@ocr-core/ppmRaster';
import { workerBundleBuildOptions } from '@scripts/lib/electron-worker-build.mjs';
import { loadStagedWasmFixture } from '../stagedWasmFixture';
import { installBrowserWasmHostShim } from './browserWasmHostShim';

const width = 128;
const height = 96;
const options = {
    ...createOcrScanCleanupOptions('clean', 288),
    ocrMode: false,
    layout: 'force-single' as const,
    manualSkewDegrees: 0,
    manualContentBoxes: {
        full: { xNormalized: 0.125, yNormalized: 0.125, widthNormalized: 0.75, heightNormalized: 0.75, rotationDegrees: 0 as const },
    },
    margins: { leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0 },
};
const page = { options, sourcePageIndex: 0, canvasScope: 'page' as const };

function makeRaster() {
    // The cleanup guest accepts P6 or PNG. Give each channel the same gray sample.
    const pixels = new Uint8Array(width * height * 3).fill(255);
    for (let row = 22; row < 70; row += 12) {
        for (let y = row; y < row + 4; y += 1) {
            pixels.fill(0, (y * width + 24) * 3, (y * width + 96) * 3);
        }
    }
    return encodePnm(width, height, 3, pixels);
}

function unwrap<T>(outcome: TScanCleanupWasmOutcome<T>): T {
    if (outcome.status === 'failed') {
        throw new Error(`${outcome.error.code}: ${outcome.error.message}`);
    }
    return outcome.result;
}

function geometry(metadata: TNativeScanCleanupOutputArtifactMetadataV3) {
    return {
        crop: metadata.cropRect,
        size: [metadata.outputWidthPx, metadata.outputHeightPx],
        canvas: [metadata.canvasWidthPx, metadata.canvasHeightPx],
        placement: [metadata.placementOffsetXPx, metadata.placementOffsetYPx],
    };
}

class InProcessScanCleanupUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    readonly pid = 45_000;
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

async function stageWorkers(root: string) {
    const bundleDir = join(root, 'dist-electron');
    await mkdir(bundleDir);
    await writeFile(join(root, 'package.json'), '{"type":"module"}\n');
    await Promise.all(
        (['scan-cleanup-engine', 'scan-cleanup-engine-threads-controller', 'scan-cleanup-engine-thread'] as const).map((id) =>
            build(workerBundleBuildOptions(WORKER_BUNDLES_BY_ID[id], bundleDir)),
        ),
    );
    return bundleDir;
}

it('qualifies browser pixels and analysis against real Desktop serial and Rayon workers and recovers from a truncated analysis raster', async () => {
    const single = loadStagedWasmFixture('public/wasm/evb-scan-cleanup.wasm');
    const threads = loadStagedWasmFixture('public/wasm/evb-scan-cleanup-threads.wasm');
    const root = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-host-parity-'));
    const browser = installBrowserWasmHostShim(() => root, [BROWSER_SCAN_CLEANUP_WASM_PATH]);
    const bundleDir = await stageWorkers(root);
    const adapter = createScanCleanupEngineHostAdapter();
    const hostController = createDesktopEngineHostController({
        family: 'scan-cleanup',
        hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
        fork() {
            const child = new InProcessScanCleanupUtilityChild(adapter, bundleDir);
            queueMicrotask(() => child.emit('spawn'));
            return child;
        },
    });
    setScanCleanupEngineLaneOpenerForTests((start, laneOptions) => hostController.openLane(start, laneOptions));
    onTestFinished(async () => {
        browser.dispose();
        await shutdownScanCleanupEngineClient();
        await hostController.shutdown();
        setScanCleanupEngineLaneOpenerForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        setScanCleanupEngineThreadsWasmPathOverrideForTests(undefined);
        await rm(root, { recursive: true, force: true });
    });
    setScanCleanupEngineWasmPathOverrideForTests(single.path);
    setScanCleanupEngineThreadsWasmPathOverrideForTests(threads.path);

    const source = makeRaster();
    const truncated = source.subarray(0, -(width * 3));
    const inputPath = join(root, 'input.ppm');
    const analysisPath = join(root, 'analysis.ppm');
    const truncatedPath = join(root, 'truncated.ppm');
    await Promise.all([writeFile(inputPath, source), writeFile(analysisPath, source), writeFile(truncatedPath, truncated)]);
    const analyzePage = { ...page, analysisPurpose: 'page-plan' } satisfies IScanCleanupWasmAnalyzeRequest['page'];
    const renderPage = {
        ...page,
        canvasScope: 'document' as const,
        documentCanvas: { widthPoints: 40, heightPoints: 32, widthPx: 160, heightPx: 128 },
    };
    const renderPreview = (analysis: Uint8Array) =>
        renderBrowserScanCleanupPreview({
            input: source,
            page: renderPage,
            analysisPlane: { source: 'raster', raster: analysis, dpi: options.dpi },
            planeEncoding: 'png',
        } satisfies IScanCleanupWasmRenderPreviewRequest);
    const browserRender = unwrap(await renderPreview(source));
    const browserAnalysis = unwrap(await analyzeBrowserScanCleanupPage({ input: source, page: analyzePage })).pageMetadata;
    const browserOutput = browserRender.outputs[0]!;
    expect(browserRender.outputs).toHaveLength(1);
    const baseline = { geometry: geometry(browserOutput.metadata), pixels: decode(browserOutput.plane.data), analysis: browserAnalysis };
    expect(baseline.geometry).toEqual({
        crop: { xPx: 16, yPx: 12, widthPx: 96, heightPx: 72 },
        size: [96, 72],
        canvas: [160, 128],
        placement: [32, 0],
    });
    expect(baseline.pixels.data).toContain(0);
    expect(baseline.pixels.data).toContain(255);
    expect(baseline.analysis.outputCount).toBe(1);

    const broker = new JobBroker({ cpuTokens: 2, estimatedResidentBytes: 1024 ** 3, nativeProcesses: 2, ioWeight: 2 });
    const requestJson = JSON.stringify({ ...renderPage, analysisDpi: options.dpi, renderMode: 'preview' });
    const cwd = process.cwd();
    // Use the client's ordinary dist-electron resolver inside this Vitest fork.
    process.chdir(root);
    try {
        for (const [variant, fixture] of [
            ['single', single],
            ['threads', threads],
        ] as const) {
            const digest = createHash('sha256')
                .update(await readFile(fixture.path))
                .digest('hex');
            await broker.run(
                {
                    ownerId: `test:scan-cleanup-host-parity:${variant}`,
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 2, estimatedResidentBytes: 512 * 1024 ** 2, nativeProcesses: 0, ioWeight: 1 },
                },
                (brokerRun) =>
                    withScanCleanupEngineSession(brokerRun, async () => {
                        const call = {
                            brokerRun,
                            cpuTokens: 2,
                            exclusivePage: variant === 'threads',
                            signal: new AbortController().signal,
                        };
                        const input = { role: 'input', path: inputPath } as const;
                        const render = (path: string, output: string) =>
                            runScanCleanupEngineCall(
                                {
                                    operation: 'render-page',
                                    requestJson,
                                    attachments: [input, { role: 'analysis', path }],
                                    planesMode: 'encoded',
                                    outputs: [{ role: 'composite', path: output, encoding: 'png' }],
                                },
                                call,
                            );
                        const cleanOutput = join(root, `${variant}-clean.png`);
                        const clean = await render(analysisPath, cleanOutput);
                        expect(clean).toMatchObject({ variant, moduleSha256: digest });
                        expect(clean.outputs).toHaveLength(1);
                        const analyzed = await runScanCleanupEngineCall(
                            { operation: 'analyze-page', requestJson: JSON.stringify(analyzePage), attachments: [input] },
                            call,
                        );
                        const visibleOutput = async (metadata: string, output: string) => ({
                            geometry: geometry(decodeNativeScanCleanupOutputMetadataJson(metadata)),
                            pixels: decode(await readFile(output)),
                        });
                        const desktopOutput = await visibleOutput(clean.outputs[0]!.metadataJson, cleanOutput);
                        expect({
                            ...desktopOutput,
                            analysis: decodeNativeScanCleanupPageMetadataJson(analyzed.pageMetadataJson),
                        }).toEqual(baseline);

                        const failedOutput = join(root, `${variant}-failed.png`);
                        await expect(render(truncatedPath, failedOutput)).rejects.toMatchObject({
                            code: 'ENGINE_FAILED',
                            nativeErrorCode: 'invalid-request',
                            message: expect.stringContaining('CanonicalAnalysis'),
                        });
                        expect((await readdir(root)).filter((name) => name.startsWith(`${variant}-failed`))).toEqual([]);
                        const recovered = await render(analysisPath, failedOutput);
                        expect(recovered).toMatchObject({ variant, moduleSha256: digest });
                        expect(await visibleOutput(recovered.outputs[0]!.metadataJson, failedOutput)).toEqual(desktopOutput);
                    }),
            );
        }
    } finally {
        process.chdir(cwd);
    }
    expect(broker.getSnapshot().active).toBe(0);

    await expect(renderPreview(truncated)).resolves.toMatchObject({
        status: 'failed',
        error: { code: 'invalid-request', message: expect.stringContaining('CanonicalAnalysis') },
    });
    const recovered = unwrap(await renderPreview(source)).outputs[0]!;
    expect({ geometry: geometry(recovered.metadata), pixels: decode(recovered.plane.data) }).toEqual({
        geometry: baseline.geometry,
        pixels: baseline.pixels,
    });
});

it('refuses the browser raster size declared in a tiny header and runs a healthy next analysis', async () => {
    loadStagedWasmFixture('public/wasm/evb-scan-cleanup.wasm');
    const browser = installBrowserWasmHostShim(() => '.', [BROWSER_SCAN_CLEANUP_WASM_PATH]);
    onTestFinished(() => browser.dispose());
    const oversized = new TextEncoder().encode('P6\n1000000 1\n255\n');
    await expect(analyzeBrowserScanCleanupPage({ input: oversized, page })).resolves.toMatchObject({
        status: 'failed',
        error: { code: 'too-large' },
    });
    expect(unwrap(await analyzeBrowserScanCleanupPage({ input: makeRaster(), page })).pageMetadata.outputCount).toBe(1);
});
