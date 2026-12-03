import {createHash} from 'node:crypto';
import {existsSync} from 'node:fs';
import {copyFile, mkdir, mkdtemp, readFile, rename, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {app, BrowserWindow} from 'electron';
import {createPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import {
    estimatePdfRasterPageResources,
    getPdfRasterHostFlightSnapshot,
    openPdfRasterJob,
    rasterizePdfPagesWithHost,
    resolvePdfRasterOpenLimits,
    type IPdfRasterJobMetrics,
    type IPdfRasterPageComplexity,
    type IPdfRasterPageRequest,
    type TPdfRasterLimitPresetName,
} from '@electron/pdf/pdfRasterHost';
import {JobBroker} from '@electron/resources/jobBroker';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {isRecordedProcessRunning, OWN_PROFILE} from '@electron/utils/processIdentity';
import {parsePnmHeader} from '@ocr-core/ppmRaster';

interface IHarnessRenderSpec {
    id: string;
    pdfPath: string;
    outputCopyPath?: string;
    limitPreset?: TPdfRasterLimitPresetName;
    maxTilePx?: number;
    maxRangeReadBytes?: number;
    complexity?: IPdfRasterPageComplexity;
    skipReadback?: boolean;
    pages: IPdfRasterPageRequest[];
}

interface IHarnessInput {
    mode?: 'core' | 'core-renders' | 'core-lifecycle' | 'ocg-and-probe' | 'presets-80' | 'preset-160' | 'complex49' | 'derived-view';
    scratchRoot: string;
    outputDir: string;
    renders: IHarnessRenderSpec[];
    lifecyclePdfPath?: string;
    largePdfPath?: string;
    geometryPdfPath?: string;
    p205FixturesDir?: string;
}

interface IHarnessRenderOutput {
    id: string;
    pages: Array<{
        page: number;
        width: number;
        height: number;
        channels: 1 | 3;
        format: 'P5' | 'P6';
        bytes: number;
        headerBytes: number;
        sha256: string;
        savedPath?: string;
        renderDurationMs: number;
        downloadDurationMs: number;
        verifyDurationMs: number;
        totalDurationMs: number;
        rendererWorkingSetKb: number | null;
    }>;
    metrics: IPdfRasterJobMetrics;
    closeDurationMs: number;
    terminationProven: boolean;
    stillAliveAfterClose: boolean;
    exclusiveFromSiblingViewer: boolean;
    rendererPid: number;
    siblingPid: number;
}

if (process.platform === 'darwin') {
    app.setActivationPolicy?.('accessory');
}

app.on('window-all-closed', () => {
    // Hidden host test harness stays alive across window teardowns.
});

function sha256Buffer(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

async function runHarness() {
    await app.whenReady();

    const inputPath = process.env.EVB_W05_RASTER_HARNESS_INPUT;
    const outputPath = process.env.EVB_W05_RASTER_HARNESS_OUTPUT;
    if (!inputPath || !outputPath) {
        throw new Error('Missing EVB_W05_RASTER_HARNESS_INPUT or EVB_W05_RASTER_HARNESS_OUTPUT');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    await mkdir(input.outputDir, {recursive: true});

    // Keep an unrelated hidden sibling "viewer" window open on defaultSession throughout
    // to prove the raster host NEVER shares a renderer OS PID with the viewer.
    const siblingWindow = new BrowserWindow({
        show: false,
        focusable: false,
        webPreferences: {sandbox: true, contextIsolation: true, nodeIntegration: false},
    });
    await siblingWindow.loadURL('data:text/html,<!doctype html><title>sibling-viewer</title>');
    const siblingPid = siblingWindow.webContents.getOSProcessId();

    const broker = new JobBroker({
        cpuTokens: 2,
        estimatedResidentBytes: 1024 * 1024 * 1024,
        nativeProcesses: 2,
        ioWeight: 8,
    });

    const mode = input.mode ?? 'core';
    const renderResults: IHarnessRenderOutput[] = [];
    const runRenderSpec = async (spec: IHarnessRenderSpec): Promise<IHarnessRenderOutput> => {
        const batch = await rasterizePdfPagesWithHost({
            sourcePath: spec.pdfPath,
            scratchRoot: input.scratchRoot,
            broker,
            ownerId: `harness:${spec.id}`,
            ...(spec.limitPreset === undefined ? {} : {limitPreset: spec.limitPreset}),
            ...(spec.complexity === undefined ? {} : {complexity: spec.complexity}),
            limits: {
                ...(spec.maxTilePx === undefined ? {} : {maxTilePx: spec.maxTilePx}),
                ...(spec.maxRangeReadBytes === undefined ? {} : {maxRangeReadBytes: spec.maxRangeReadBytes}),
            },
            pages: spec.pages,
        });
        try {
            const stillAliveAfterClose = await isRecordedProcessRunning(
                batch.metrics.rendererPid,
                batch.metrics.rendererStartTime,
                OWN_PROFILE,
            );
            const pagesOut: IHarnessRenderOutput['pages'] = [];
            for (let index = 0; index < batch.pages.length; index += 1) {
                const page = batch.pages[index]!;
                let sha256 = '';
                let savedPath: string | undefined;
                if (!spec.skipReadback) {
                    const rawBytes = await readFile(page.outputPath);
                    const parsed = parsePnmHeader(rawBytes);
                    if (!parsed || parsed.expectedTotalBytes !== rawBytes.byteLength) {
                        throw new Error(`Invalid staged Netpbm header for ${spec.id} page ${page.page}`);
                    }
                    sha256 = sha256Buffer(rawBytes);
                    if (spec.outputCopyPath) {
                        savedPath =
                            batch.pages.length === 1
                                ? spec.outputCopyPath
                                : spec.outputCopyPath.replace(/(\.[^.]+)$/u, `-p${page.page}-i${index}$1`);
                        await copyFile(page.outputPath, savedPath);
                    }
                }
                pagesOut.push({
                    page: page.page,
                    width: page.width,
                    height: page.height,
                    channels: page.channels,
                    format: page.format,
                    bytes: page.bytes,
                    headerBytes: page.headerBytes,
                    sha256,
                    ...(savedPath === undefined ? {} : {savedPath}),
                    renderDurationMs: page.renderDurationMs,
                    downloadDurationMs: page.downloadDurationMs,
                    verifyDurationMs: page.verifyDurationMs,
                    totalDurationMs: page.totalDurationMs,
                    rendererWorkingSetKb: page.rendererWorkingSetKb,
                });
            }
            return {
                id: spec.id,
                pages: pagesOut,
                metrics: batch.metrics,
                closeDurationMs: batch.closeResult.closeDurationMs,
                terminationProven: batch.closeResult.terminationProven,
                stillAliveAfterClose,
                exclusiveFromSiblingViewer: batch.metrics.rendererPid !== siblingPid,
                rendererPid: batch.metrics.rendererPid,
                siblingPid,
            };
        } finally {
            await batch.cleanupStagedOutputs();
        }
    };

    try {
        if (mode === 'ocg-and-probe') {
            // Run OCG matrix 2-way concurrently against the 2-slot broker to keep the slice well under 10s.
            const pending = [...input.renders];
            const workers = Array.from({length: Math.min(2, pending.length)}, async () => {
                while (pending.length > 0) {
                    const next = pending.shift();
                    if (!next) {
                        break;
                    }
                    renderResults.push(await runRenderSpec(next));
                }
            });
            await Promise.all(workers);
        } else {
            for (const spec of input.renders) {
                renderResults.push(await runRenderSpec(spec));
            }
        }

        // Lifecycle / K1 proof suite inside real hidden Electron (core mode only):
        const lifecycle: Record<string, unknown> = {};
        if (mode === 'core' || mode === 'core-lifecycle') {

        // 1. Bounded range transport (>1 MiB PDF): verify <=1 MiB chunks, disableAutoFetch, aggregate << full size.
        {
            const largeBatch = await rasterizePdfPagesWithHost({
                sourcePath: input.largePdfPath!,
                scratchRoot: input.scratchRoot,
                broker,
                ownerId: 'harness:large-range',
                limits: {maxRangeReadBytes: 256 * 1024},
                pages: [
                    {
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 72,
                        intent: 'display',
                        annotations: 'disable',
                        channels: 3,
                    },
                ],
            });
            try {
                const stillAlive = await isRecordedProcessRunning(
                    largeBatch.metrics.rendererPid,
                    largeBatch.metrics.rendererStartTime,
                    OWN_PROFILE,
                );
                lifecycle.boundedRangeTransport = {
                    rangeRequests: largeBatch.metrics.rangeRequests,
                    aggregateReadBytes: largeBatch.metrics.aggregateReadBytes,
                    uniqueReadBytes: largeBatch.metrics.uniqueReadBytes,
                    terminationProven: largeBatch.closeResult.terminationProven,
                    stillAlive,
                    width: largeBatch.pages[0]?.width,
                    height: largeBatch.pages[0]?.height,
                };
            } finally {
                await largeBatch.cleanupStagedOutputs();
            }
        }

        // 2. Cancel during open: abort inside onRendererReady before open completes.
        {
            const controller = new AbortController();
            let capturedPid = 0;
            let capturedStartTime = '';
            let rejectedCode: string | null = null;
            try {
                await openPdfRasterJob({
                    sourcePath: input.lifecyclePdfPath!,
                    scratchRoot: input.scratchRoot,
                    broker,
                    ownerId: 'harness:cancel-open',
                    signal: controller.signal,
                    onRendererReady: ({rendererPid, rendererStartTime}) => {
                        capturedPid = rendererPid;
                        capturedStartTime = rendererStartTime;
                        controller.abort(new DOMException('Cancel during open', 'AbortError'));
                    },
                });
            } catch (error) {
                rejectedCode =
                    error instanceof Error && 'code' in error
                        ? String((error as {code?: unknown}).code)
                        : error instanceof Error
                          ? error.name
                          : 'UNKNOWN';
            }
            const stillAlive =
                capturedPid > 0 ? await isRecordedProcessRunning(capturedPid, capturedStartTime, OWN_PROFILE) : false;
            lifecycle.cancelDuringOpen = {
                rejectedCode,
                capturedPid,
                stillAlive,
                brokerActiveAfter: broker.getSnapshot().active,
            };
        }

        // 3. Cancel during tile render (high-DPI + 64px tiles so abort fires mid-tiling).
        {
            const controller = new AbortController();
            const job = await openPdfRasterJob({
                sourcePath: input.lifecyclePdfPath!,
                scratchRoot: input.scratchRoot,
                broker,
                ownerId: 'harness:cancel-render',
                limits: {maxTilePx: 64},
            });
            const renderPromise = job.renderPage({
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
                rotation: 0,
                userUnit: 1,
                dpi: 200,
                intent: 'display',
                annotations: 'disable',
                channels: 3,
                signal: controller.signal,
            });
            setTimeout(() => controller.abort(new DOMException('Cancel during tile render', 'AbortError')), 25);
            let rejectedName: string | null = null;
            try {
                await renderPromise;
            } catch (error) {
                rejectedName = error instanceof Error ? error.name : String(error);
            }
            // S5: canceling renderPage after dispatch must complete K1 teardown BEFORE rejecting.
            const terminationProvenBeforeClose = job.getMetrics().terminationProven === true;
            const stillAliveBeforeClose = await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE);
            const brokerActiveBeforeClose = broker.getSnapshot().active;
            const closeResult = await job.close({keepStagedOutputs: false, reason: 'Cancel during render test'});
            const stillAlive = await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE);
            lifecycle.cancelDuringRender = {
                rejectedName,
                terminationProvenBeforeClose,
                stillAliveBeforeClose,
                brokerActiveBeforeClose,
                terminationProven: closeResult.terminationProven,
                stillAlive,
                brokerActiveAfter: broker.getSnapshot().active,
            };
        }

        // 4. Cancel during download: abort right as will-download fires.
        {
            const controller = new AbortController();
            let willDownloadObserved = false;
            const job = await openPdfRasterJob({
                sourcePath: input.lifecyclePdfPath!,
                scratchRoot: input.scratchRoot,
                broker,
                ownerId: 'harness:cancel-download',
                onRendererReady: ({webContents}) => {
                    webContents.session.prependListener('will-download', () => {
                        willDownloadObserved = true;
                        setTimeout(() => controller.abort(new DOMException('Cancel during download', 'AbortError')), 0);
                    });
                },
            });
            let rejectedName: string | null = null;
            try {
                await job.renderPage({
                    page: 1,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 150,
                    intent: 'display',
                    annotations: 'disable',
                    channels: 3,
                    signal: controller.signal,
                });
            } catch (error) {
                rejectedName = error instanceof Error ? error.name : String(error);
            }
            const closeResult = await job.close({keepStagedOutputs: false, reason: 'Cancel during download test'});
            const stillAlive = await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE);
            lifecycle.cancelDuringDownload = {
                willDownloadObserved,
                rejectedName,
                terminationProven: closeResult.terminationProven,
                stillAlive,
                brokerActiveAfter: broker.getSnapshot().active,
            };
        }

        // 5. Renderer crash (forcefullyCrashRenderer): must reject with RENDERER_CRASHED & prove exit.
        {
            let targetWebContents: Electron.WebContents | null = null;
            const job = await openPdfRasterJob({
                sourcePath: input.lifecyclePdfPath!,
                scratchRoot: input.scratchRoot,
                broker,
                ownerId: 'harness:crash',
                limits: {maxTilePx: 64},
                onRendererReady: ({webContents}) => {
                    targetWebContents = webContents;
                },
            });
            const renderPromise = job.renderPage({
                page: 1,
                box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
                rotation: 0,
                userUnit: 1,
                dpi: 200,
                intent: 'display',
                annotations: 'disable',
                channels: 3,
            });
            setTimeout(() => {
                if (targetWebContents && !targetWebContents.isDestroyed()) {
                    targetWebContents.forcefullyCrashRenderer();
                }
            }, 20);
            let rejectedCode: string | null = null;
            try {
                await renderPromise;
            } catch (error) {
                rejectedCode =
                    error instanceof Error && 'code' in error ? String((error as {code?: unknown}).code) : String(error);
            }
            const closeResult = await job.close({keepStagedOutputs: false, reason: 'Crash cleanup'});
            const stillAlive = await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE);
            lifecycle.rendererCrash = {
                rejectedCode,
                terminationProven: closeResult.terminationProven,
                stillAlive,
                brokerActiveAfter: broker.getSnapshot().active,
            };
        }

        // 6. Source replacement: atomically swap the source PDF on disk after open, before render.
        {
            const swapDir = await mkdtemp(join(input.scratchRoot, 'source-swap-'));
            const mutablePath = join(swapDir, 'source.pdf');
            const replacementPath = join(swapDir, 'replacement.pdf');
            await copyFile(input.lifecyclePdfPath!, mutablePath);
            await copyFile(input.lifecyclePdfPath!, replacementPath);
            const job = await openPdfRasterJob({
                sourcePath: mutablePath,
                scratchRoot: input.scratchRoot,
                broker,
                ownerId: 'harness:source-replace',
            });
            await rename(replacementPath, mutablePath);
            let rejectedCode: string | null = null;
            try {
                await job.renderPage({
                    page: 1,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'display',
                    annotations: 'disable',
                    channels: 3,
                });
            } catch (error) {
                rejectedCode =
                    error instanceof Error && 'code' in error ? String((error as {code?: unknown}).code) : String(error);
            }
            const closeResult = await job.close({keepStagedOutputs: false, reason: 'Source replaced cleanup'});
            const stillAlive = await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE);
            await rm(swapDir, {recursive: true, force: true});
            lifecycle.sourceReplacement = {
                rejectedCode,
                terminationProven: closeResult.terminationProven,
                stillAlive,
                brokerActiveAfter: broker.getSnapshot().active,
            };
        }

        // 7. Unproven termination (K1): broker lease stays retained & scratch directory stays untouched!
        {
            const unprovenBroker = new JobBroker({
                cpuTokens: 2,
                estimatedResidentBytes: 1024 * 1024 * 1024,
                nativeProcesses: 2,
                ioWeight: 8,
            });
            const job = await openPdfRasterJob({
                sourcePath: input.lifecyclePdfPath!,
                scratchRoot: input.scratchRoot,
                broker: unprovenBroker,
                ownerId: 'harness:unproven',
                graceExitMs: 25,
                sigtermWaitMs: 25,
                sigkillWaitMs: 25,
                processOps: {
                    // Simulate OS inability to prove renderer exit while still letting real window destroy happen.
                    isRecordedProcessRunning: async () => true,
                    killPid: () => undefined,
                },
            });
            const stagedDirBeforeClose = job.stagedDir;
            let unprovenDetail: string | undefined;
            try {
                await job.close({keepStagedOutputs: false, reason: 'Unproven test'});
            } catch (error) {
                unprovenDetail = getUnprovenNativeTerminationDetail(error);
            }
            const scratchKept = existsSync(stagedDirBeforeClose);
            const brokerActiveRetained = unprovenBroker.getSnapshot().active;
            // Verify real OS process actually exited so we don't leak any test process.
            const realStillAlive = await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE);
            // Clean up retained test scratch dir manually after assertion.
            await rm(join(stagedDirBeforeClose, '..'), {recursive: true, force: true}).catch(() => undefined);
            lifecycle.unprovenTermination = {
                hasUnprovenDetail: typeof unprovenDetail === 'string' && unprovenDetail.length > 0,
                scratchKept,
                brokerActiveRetained,
                realStillAlive,
            };
        }

        // 8. Enclosing brokerRun (no nested bulk reservation): lease releases only after K1 exit proof.
        {
            const enclosingBroker = new JobBroker({
                cpuTokens: 1,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 4,
            });
            let activeInsideRun = 0;
            let terminationProven = false;
            await enclosingBroker.run(
                {
                    ownerId: 'harness:enclosing',
                    kind: 'optimize-parent',
                    priority: 'user',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 512 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 2,
                    },
                },
                async (brokerRun) => {
                    const batch = await rasterizePdfPagesWithHost({
                        sourcePath: input.lifecyclePdfPath!,
                        scratchRoot: input.scratchRoot,
                        brokerRun,
                        pages: [
                            {
                                page: 1,
                                box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
                                rotation: 0,
                                userUnit: 1,
                                dpi: 72,
                                intent: 'display',
                                annotations: 'disable',
                                channels: 3,
                            },
                        ],
                    });
                    activeInsideRun = enclosingBroker.getSnapshot().active;
                    terminationProven = batch.closeResult.terminationProven;
                    await batch.cleanupStagedOutputs();
                },
            );
            lifecycle.enclosingBrokerRun = {
                activeInsideRun,
                activeAfterRun: enclosingBroker.getSnapshot().active,
                terminationProven,
            };
        }

        // 9. S8: /UserUnit mismatch refusal in renderer (page 4 of geometry.pdf has /UserUnit 2.5, plan supplies 1).
        {
            const job = await openPdfRasterJob({
                sourcePath: input.geometryPdfPath!,
                scratchRoot: input.scratchRoot,
                broker,
                ownerId: 'harness:user-unit-mismatch',
            });
            let rejectedCode: string | null = null;
            try {
                await job.renderPage({
                    page: 4,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 80},
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'display',
                    annotations: 'disable',
                    channels: 3,
                });
            } catch (error) {
                rejectedCode =
                    error instanceof Error && 'code' in error ? String((error as {code?: unknown}).code) : String(error);
            }
            const closeResult = await job.close({keepStagedOutputs: false, reason: 'UserUnit mismatch cleanup'});
            const stillAlive = await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE);
            lifecycle.userUnitMismatch = {
                rejectedCode,
                terminationProven: closeResult.terminationProven,
                stillAlive,
                brokerActiveAfter: broker.getSnapshot().active,
            };
        }
        }

        // 10. P2-05 hidden-Electron gates (mode-scoped slices so each suite stays well under default hookTimeout).
        const p205: Record<string, unknown> = {};

        // 10a. Geometry probePage on geometry.pdf pages 1..4.
        if (mode === 'ocg-and-probe') {
            const job = await openPdfRasterJob({
                sourcePath: input.geometryPdfPath!,
                scratchRoot: input.scratchRoot,
                broker,
                ownerId: 'harness:p205-probe',
            });
            try {
                const probed = [];
                for (const page of [1, 2, 3, 4]) {
                    probed.push(await job.probePage!({page}));
                }
                const closeResult = await job.close({keepStagedOutputs: false, reason: 'Probe complete'});
                p205.probeGeometry = {
                    pages: probed,
                    terminationProven: closeResult.terminationProven,
                    stillAlive: await isRecordedProcessRunning(job.rendererPid, job.rendererStartTime, OWN_PROFILE),
                };
            } finally {
                await job.close({keepStagedOutputs: false}).catch(() => undefined);
            }
        }

        // 10b. Default limits refuse 7,000^2 (49M > 45M) and 40,001x8 (> 40k edge) with RASTER_TOO_LARGE.
        if (mode === 'presets-80') {
            const refuseCase = async (pdfPath: string, widthPoints: number, heightPoints: number) => {
                const job = await openPdfRasterJob({
                    sourcePath: pdfPath,
                    scratchRoot: input.scratchRoot,
                    broker,
                    ownerId: 'harness:p205-default-refuse',
                });
                let code: string | null = null;
                try {
                    await job.renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints, heightPoints},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 72,
                    });
                } catch (error) {
                    code = error instanceof Error && 'code' in error ? String((error as {code?: unknown}).code) : String(error);
                } finally {
                    await job.close({keepStagedOutputs: false});
                }
                return code;
            };
            p205.defaultLimitRefusals = {
                large49: await refuseCase(join(input.p205FixturesDir!, 'large.pdf'), 7000, 7000),
                thin40001: await refuseCase(join(input.p205FixturesDir!, 'thin.pdf'), 40001, 8),
            };
        }

        // 10c. complex49.pdf (JPX 2048x2048 + luminosity soft-mask group 7,000^2): estimate >= 460 MiB, admitted alone, working set continuously sampled < estimate, proven exit!
        if (mode === 'complex49') {
            const complexLimits = resolvePdfRasterOpenLimits({maxPixels: 80_000_000, maxDimensionPx: 40_000});
            const complexMeta: IPdfRasterPageComplexity = {
                pagePixels: 7000 * 7000,
                hasTransparencyGroup: true,
                inventoryComplete: true,
                largestImagesDecodedBytes: [2048 * 2048 * 4, 0],
            };
            const estimate = estimatePdfRasterPageResources(complexLimits, complexMeta);
            const complexBroker = new JobBroker({
                cpuTokens: 2,
                estimatedResidentBytes: 1024 * 1024 * 1024,
                nativeProcesses: 2,
                ioWeight: 8,
            });
            // Open complex49 job and a cheap known sibling job, then launch complex49 renderPage first
            // and launch sibling renderPage while complex49 holds the exclusive flight slot (>384 MiB)!
            const complexJob = await openPdfRasterJob({
                sourcePath: join(input.p205FixturesDir!, 'complex49.pdf'),
                scratchRoot: input.scratchRoot,
                broker: complexBroker,
                ownerId: 'harness:p205-complex49',
                limitPreset: 'optimize',
                complexity: complexMeta,
            });
            const siblingCheapMeta: IPdfRasterPageComplexity = {
                pagePixels: 100,
                hasTransparencyGroup: false,
                inventoryComplete: true,
                largestImagesDecodedBytes: [0, 0],
            };
            const siblingJob = await openPdfRasterJob({
                sourcePath: join(input.p205FixturesDir!, 'ON-ON-ON.pdf'),
                scratchRoot: input.scratchRoot,
                broker: complexBroker,
                ownerId: 'harness:p205-complex49-sibling',
                complexity: siblingCheapMeta,
            });
            try {
                let complexFinishedAt = 0;
                let siblingFinishedAt = 0;
                const complexRenderPromise = complexJob
                    .renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 7000, heightPoints: 7000},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 72,
                        intent: 'display',
                        annotations: 'disable',
                        channels: 3,
                        complexity: complexMeta,
                    })
                    .then((res) => {
                        complexFinishedAt = performance.now();
                        return res;
                    });
                // Wait deterministically until complex49 holds the exclusive flight slot before launching sibling render.
                const flightWaitStart = performance.now();
                let exclusiveObservedInFlight = false;
                while (performance.now() - flightWaitStart < 5_000) {
                    const snap = getPdfRasterHostFlightSnapshot();
                    if (snap.exclusiveActive && snap.sharedActive === 0) {
                        exclusiveObservedInFlight = true;
                        break;
                    }
                    await new Promise<void>((res) => setTimeout(res, 10));
                }
                const siblingRenderPromise = siblingJob
                    .renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 72,
                        intent: 'display',
                        annotations: 'disable',
                        channels: 3,
                        complexity: siblingCheapMeta,
                    })
                    .then((res) => {
                        siblingFinishedAt = performance.now();
                        return res;
                    });

                const [page] = await Promise.all([complexRenderPromise, siblingRenderPromise]);
                const complexClose = await complexJob.close({keepStagedOutputs: false, reason: 'complex49 complete'});
                await siblingJob.close({keepStagedOutputs: false, reason: 'sibling complete'});
                const complexMetrics = complexJob.getMetrics();
                const workingSetSamples = complexMetrics.rendererWorkingSetSamples ?? 0;
                const peakKb = complexMetrics.peakRendererWorkingSetKb;
                const sampledBytes = peakKb * 1024;
                p205.complex49 = {
                    estimateBytes: estimate.estimatedResidentBytes,
                    outputBytes: page.bytes,
                    width: page.width,
                    height: page.height,
                    rendererWorkingSetSamples: workingSetSamples,
                    peakRendererWorkingSetKb: peakKb,
                    sampledWorkingSetBytes: sampledBytes,
                    workingSetUnderEstimate:
                        workingSetSamples > 0 && sampledBytes > 0 && sampledBytes < estimate.estimatedResidentBytes,
                    exclusiveObservedInFlight,
                    admittedAlone: exclusiveObservedInFlight && siblingFinishedAt >= complexFinishedAt,
                    terminationProven: complexClose.terminationProven,
                    stillAliveAfterClose: await isRecordedProcessRunning(
                        complexMetrics.rendererPid,
                        complexMetrics.rendererStartTime,
                        OWN_PROFILE,
                    ),
                    brokerActiveAfter: complexBroker.getSnapshot().active,
                };
            } finally {
                await complexJob.close({keepStagedOutputs: false}).catch(() => undefined);
                await siblingJob.close({keepStagedOutputs: false}).catch(() => undefined);
            }
        }

        // 10d. Inherited-crop derived view (crop.pdf): MediaBox 96x80 + ROI (2,4,30,40), signed input, SOURCE_REPLACED, cancel mid-render proven & unproven!
        if (mode === 'derived-view') {
            const cropPath = join(input.p205FixturesDir!, 'crop.pdf');
            const originalSha256Before = sha256Buffer(await readFile(cropPath));
            const mediaBoxSavedPath = join(input.outputDir, 'derived-crop-mediabox.ppm');
            const roiSavedPath = join(input.outputDir, 'derived-crop-roi.ppm');

            const view = await createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: cropPath,
                pages: [1],
                scratchRoot: input.scratchRoot,
                broker,
            });
            let mediaBoxBytes = 0;
            let roiBytes = 0;
            try {
                const batch = await rasterizePdfPagesWithHost({
                    sourcePath: view.path,
                    derivedView: view,
                    scratchRoot: input.scratchRoot,
                    broker,
                    ownerId: 'harness:p205-crop-derived',
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            region: {x: 2, y: 4, width: 30, height: 40},
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                    ],
                });
                try {
                    mediaBoxBytes = batch.pages[0]!.bytes;
                    roiBytes = batch.pages[1]!.bytes;
                    await copyFile(batch.pages[0]!.outputPath, mediaBoxSavedPath);
                    await copyFile(batch.pages[1]!.outputPath, roiSavedPath);
                } finally {
                    await batch.cleanupStagedOutputs();
                }
            } finally {
                await view.dispose();
            }
            const originalSha256After = sha256Buffer(await readFile(cropPath));

            // Signed input byte-identical after derived-view render.
            const signedPath = join(input.p205FixturesDir!, 'signed-crop.pdf');
            const signedBefore = await readFile(signedPath);
            const signedView = await createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: signedPath,
                pages: [1],
                scratchRoot: input.scratchRoot,
                broker,
            });
            try {
                const signedBatch = await rasterizePdfPagesWithHost({
                    sourcePath: signedView.path,
                    derivedView: signedView,
                    scratchRoot: input.scratchRoot,
                    broker,
                    ownerId: 'harness:p205-signed-derived',
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                    ],
                });
                await signedBatch.cleanupStagedOutputs();
            } finally {
                await signedView.dispose();
            }
            const signedByteIdentical = Buffer.compare(await readFile(signedPath), signedBefore) === 0;

            // Source replacement mid-job on derived view -> SOURCE_REPLACED!
            const swapDir = await mkdtemp(join(input.scratchRoot, 'derived-swap-'));
            const mutableCrop = join(swapDir, 'crop.pdf');
            const replacementCrop = join(swapDir, 'replacement.pdf');
            await copyFile(cropPath, mutableCrop);
            await copyFile(cropPath, replacementCrop);
            const swapView = await createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: mutableCrop,
                pages: [1],
                scratchRoot: input.scratchRoot,
                broker,
            });
            let sourceReplacedCode: string | null = null;
            try {
                const job = await openPdfRasterJob({
                    sourcePath: swapView.path,
                    derivedView: swapView,
                    scratchRoot: input.scratchRoot,
                    broker,
                    ownerId: 'harness:p205-derived-swap',
                });
                try {
                    await rename(replacementCrop, mutableCrop);
                    await job.renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 72,
                    });
                } catch (error) {
                    sourceReplacedCode =
                        error instanceof Error && 'code' in error ? String((error as {code?: unknown}).code) : String(error);
                } finally {
                    await job.close({keepStagedOutputs: false});
                }
            } finally {
                await swapView.dispose();
                await rm(swapDir, {recursive: true, force: true});
            }

            // Cancel mid-render on derived view (PROVEN exit, standalone openPdfRasterJob({derivedView})) -> stage is deleted!
            let cancelMidRenderProvenRemoved = false;
            let cancelMidRenderProvenStillAlive = true;
            {
                const cancelView = await createPdfDerivedView({
                    kind: 'remove-crop',
                    sourcePath: cropPath,
                    pages: [1],
                    scratchRoot: input.scratchRoot,
                    broker,
                });
                const controller = new AbortController();
                const job = await openPdfRasterJob({
                    sourcePath: cancelView.path,
                    derivedView: cancelView,
                    scratchRoot: input.scratchRoot,
                    broker,
                    ownerId: 'harness:p205-cancel-proven',
                    limits: {maxTilePx: 64},
                });
                try {
                    const renderPromise = job.renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 600,
                        signal: controller.signal,
                    });
                    setTimeout(() => controller.abort(new DOMException('Cancel derived render', 'AbortError')), 15);
                    await renderPromise.catch(() => undefined);
                    await job.close({keepStagedOutputs: false}).catch(() => undefined);
                    cancelMidRenderProvenStillAlive = await isRecordedProcessRunning(
                        job.rendererPid,
                        job.rendererStartTime,
                        OWN_PROFILE,
                    );
                } finally {
                    await cancelView.dispose();
                }
                cancelMidRenderProvenRemoved = !existsSync(cancelView.stageDir);
            }

            // Cancel mid-render on derived view (UNPROVEN exit, standalone openPdfRasterJob({derivedView})) -> stage is KEPT and dispose throws TERMINATION_UNPROVEN!
            let cancelMidRenderUnprovenKept = false;
            let cancelMidRenderUnprovenHasDetail = false;
            let cancelMidRenderUnprovenRealStillAlive = true;
            {
                const unprovenBroker = new JobBroker({
                    cpuTokens: 2,
                    estimatedResidentBytes: 1024 * 1024 * 1024,
                    nativeProcesses: 2,
                    ioWeight: 8,
                });
                const unprovenView = await createPdfDerivedView({
                    kind: 'remove-crop',
                    sourcePath: cropPath,
                    pages: [1],
                    scratchRoot: input.scratchRoot,
                    broker: unprovenBroker,
                });
                const controller = new AbortController();
                let realPid = 0;
                let realStart = '';
                try {
                    const job = await openPdfRasterJob({
                        sourcePath: unprovenView.path,
                        derivedView: unprovenView,
                        scratchRoot: input.scratchRoot,
                        broker: unprovenBroker,
                        ownerId: 'harness:p205-cancel-unproven',
                        limits: {maxTilePx: 64},
                        graceExitMs: 20,
                        sigtermWaitMs: 20,
                        sigkillWaitMs: 20,
                        processOps: {
                            isRecordedProcessRunning: async () => true,
                            killPid: () => undefined,
                        },
                    });
                    realPid = job.rendererPid;
                    realStart = job.rendererStartTime;
                    const renderPromise = job.renderPage({
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80},
                        rotation: 0,
                        userUnit: 1,
                        dpi: 600,
                        signal: controller.signal,
                    });
                    setTimeout(() => controller.abort(new DOMException('Cancel derived unproven', 'AbortError')), 15);
                    await renderPromise.catch(() => undefined);
                    await job.close({keepStagedOutputs: false}).catch(() => undefined);
                } finally {
                    try {
                        await unprovenView.dispose();
                    } catch (error) {
                        cancelMidRenderUnprovenHasDetail = typeof getUnprovenNativeTerminationDetail(error) === 'string';
                    }
                }
                cancelMidRenderUnprovenKept = existsSync(unprovenView.stageDir);
                cancelMidRenderUnprovenRealStillAlive = await isRecordedProcessRunning(realPid, realStart, OWN_PROFILE);
                // Clean up test scratch manually after assertion.
                await rm(unprovenView.stageDir, {recursive: true, force: true}).catch(() => undefined);
            }

            p205.derivedViewCrop = {
                mediaBoxSavedPath,
                roiSavedPath,
                mediaBoxBytes,
                roiBytes,
                originalSha256Before,
                originalSha256After,
                signedByteIdentical,
                sourceReplacedCode,
                cancelMidRenderProvenRemoved,
                cancelMidRenderProvenStillAlive,
                cancelMidRenderUnprovenKept,
                cancelMidRenderUnprovenHasDetail,
                cancelMidRenderUnprovenRealStillAlive,
                brokerActiveAfter: broker.getSnapshot().active,
            };
        }

        await writeFile(
            outputPath,
            JSON.stringify(
                {
                    ok: true,
                    siblingPid,
                    renders: renderResults,
                    lifecycle,
                    p205,
                    finalBrokerActive: broker.getSnapshot().active,
                },
                null,
                2,
            ),
            'utf8',
        );
    } finally {
        if (!siblingWindow.isDestroyed()) {
            siblingWindow.destroy();
        }
    }
    app.exit(0);
}

runHarness().catch((error) => {
    console.error('[pdfRasterHostElectronHarness] FATAL:', error);
    app.exit(1);
});
