import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { Worker } from 'node:worker_threads';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { TNativeScanCleanupProgressV3 } from '@contracts/scan-cleanup/nativeProtocolV3';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import type { IScanCleanupEngineWorkerCallMessage } from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import {
    getScanCleanupEngineStatsForTests,
    resetScanCleanupEngineStatsForTests,
    setScanCleanupEngineLaneOpenerForTests,
    shutdownScanCleanupEngineClient,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import { createScanCleanupEngineHostAdapter } from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import {
    clearScanCleanupEngineIdentityCacheForTests,
    resolveScanCleanupSingleWasmPath,
    resolveScanCleanupThreadsWasmPath,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import { runScanCleanupEngineManifest } from '@electron/features/scan-cleanup/engine/runScanCleanupEngineManifest';
import {
    getScanCleanupPublicationJournalPath,
    recoverAndSweepAbandonedScanCleanupScratchDirs,
    ScanCleanupEnginePublicationTransaction,
    setBeforeDestinationRenameHookForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEnginePublication';
import { replayScanCleanupPublicationJournal } from '@electron/features/scan-cleanup/worker/runScanCleanupSidecar';
import { JobBroker } from '@electron/resources/jobBroker';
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
import { buildScanCleanupStampBuildIds } from '@evb/scan-cleanup/core/buildManifest';
import {
    openScanCleanupConversionCheckpoint,
    resolveScanCleanupCheckpointNativeToolIdentity,
} from '@evb/scan-cleanup/core/conversionCheckpoint';
import {
    buildScanCleanupProvenanceStamp,
    encodeScanCleanupProvenanceStampHex,
    verifyScanCleanupProvenanceStampHex,
} from '@evb/scan-cleanup/core/provenanceStamp';
import { sha256ScanCleanupFile } from '@evb/scan-cleanup/core/sha256ScanCleanupFile';
import type { IScanCleanupExecutedEngineModule } from '@evb/scan-cleanup/core/types';

const GIB = 1024 * 1024 * 1024;
const tempDirs: string[] = [];
let activeHostController: IDesktopEngineHostController | null = null;

class InProcessScanCleanupUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    readonly pid = 44_000;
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

beforeEach(() => {
    const bundleDir = join(process.cwd(), 'dist-electron');
    const adapter = createScanCleanupEngineHostAdapter();
    activeHostController = createDesktopEngineHostController({
        family: 'scan-cleanup',
        hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
        fork() {
            const child = new InProcessScanCleanupUtilityChild(adapter, bundleDir);
            queueMicrotask(() => child.emit('spawn'));
            return child;
        },
    });
    setScanCleanupEngineLaneOpenerForTests((start, options) => activeHostController!.openLane(start, options));
});

async function createTempDir(prefix: string): Promise<string> {
    const dir = await mkdtemp(join(tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
}

function createSyntheticSpreadPpm(width = 400, height = 160): Buffer {
    const pixels = Buffer.alloc(width * height * 3, 240);
    const inkLeaf = (startX: number, endX: number) => {
        for (let line = 0; line < 5; line += 1) {
            const topY = 16 + line * 26;
            for (let y = topY; y < topY + 8 && y < height; y += 1) {
                for (let x = startX; x < endX && x < width; x += 1) {
                    if ((x + line * 3) % 9 >= 6) {
                        continue;
                    }
                    const offset = (y * width + x) * 3;
                    pixels[offset] = 20;
                    pixels[offset + 1] = 20;
                    pixels[offset + 2] = 20;
                }
            }
        }
    };
    inkLeaf(24, Math.floor(width / 2) - 40);
    inkLeaf(Math.floor(width / 2) + 40, width - 24);
    return Buffer.concat([Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii'), pixels]);
}

function createTestBroker(cpuTokens = 4): JobBroker {
    return new JobBroker({
        cpuTokens,
        estimatedResidentBytes: 4 * GIB,
        nativeProcesses: 4,
        ioWeight: 4,
    });
}

afterEach(async () => {
    setBeforeDestinationRenameHookForTests(null);
    setScanCleanupEngineWasmPathOverrideForTests(undefined);
    clearScanCleanupEngineIdentityCacheForTests();
    resetScanCleanupEngineStatsForTests();
    await shutdownScanCleanupEngineClient();
    await activeHostController?.shutdown();
    activeHostController = null;
    setScanCleanupEngineLaneOpenerForTests(null);
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop()!;
        await rm(dir, { recursive: true, force: true }).catch(() => undefined);
    }
});

describe('scanCleanupEnginePublication and runScanCleanupEngineManifest', () => {
    it('replays journal and restores originals when interrupted between two destination renames, and still replays native-format journals', async () => {
        const dir = await createTempDir('evb-p211-pub-');
        const inputPath = join(dir, 'spread.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm());

        const leftOut = join(dir, 'left.png');
        const leftMeta = join(dir, 'left.json');
        const rightOut = join(dir, 'right.png');
        const rightMeta = join(dir, 'right.json');
        const pageMeta = join(dir, 'page.json');
        await writeFile(leftOut, 'original-left-png');
        await writeFile(leftMeta, '{"original":"left"}');
        await writeFile(rightOut, 'original-right-png');

        const manifestPath = join(dir, 'manifest.json');
        const journalPath = getScanCleanupPublicationJournalPath(manifestPath);

        // 1. Simulate a hard crash/kill between two renames inside commitPageFiles:
        //    leave the journal (committed: false) on disk without calling rollback().
        const tx = await ScanCleanupEnginePublicationTransaction.begin(manifestPath, [leftOut, leftMeta, rightOut, rightMeta, pageMeta]);
        const staged1 = await tx.stageJsonFile(leftOut, 'new-left-png');
        const staged2 = await tx.stageJsonFile(leftMeta, '{"new":"left"}');
        const staged3 = await tx.stageJsonFile(rightMeta, '{"new":"right"}');
        setBeforeDestinationRenameHookForTests((_dest, renameIndex) => {
            if (renameIndex === 1) {
                throw new Error('simulated host crash between renames');
            }
        });
        await expect(tx.commitPageFiles([staged1, staged2, staged3])).rejects.toThrow('simulated host crash between renames');
        setBeforeDestinationRenameHookForTests(null);

        // First rename landed, second did not, and journal remains on disk (host died before rollback).
        expect(await readFile(leftOut, 'utf8')).toBe('new-left-png');
        expect(existsSync(journalPath)).toBe(true);

        // Replay recovers every pre-existing original and removes newly created destinations.
        expect(await replayScanCleanupPublicationJournal(manifestPath)).toBe(true);
        expect(await readFile(leftOut, 'utf8')).toBe('original-left-png');
        expect(await readFile(leftMeta, 'utf8')).toBe('{"original":"left"}');
        expect(await readFile(rightOut, 'utf8')).toBe('original-right-png');
        expect(existsSync(rightMeta)).toBe(false);
        expect(existsSync(pageMeta)).toBe(false);
        expect(existsSync(journalPath)).toBe(false);

        // 2. Native-format publication journal (written by native CLI) still replays cleanly.
        const nativeManifestPath = join(dir, 'native-manifest.json');
        const nativeJournalPath = getScanCleanupPublicationJournalPath(nativeManifestPath);
        const nativeTarget = join(dir, 'native-target.png');
        const nativeBackup = `${nativeTarget}.evb-tmp-99999-abc123`;
        const nativeNewFile = join(dir, 'native-new.png');
        await writeFile(nativeBackup, 'native-original-bytes');
        await writeFile(nativeTarget, 'native-partial-overwrite');
        await writeFile(nativeNewFile, 'native-partial-new');
        await writeFile(
            nativeJournalPath,
            JSON.stringify({
                version: 1,
                manifestPath: nativeManifestPath,
                committed: false,
                entries: [
                    { original: nativeTarget, backup: nativeBackup, remove: false },
                    { original: nativeNewFile, backup: null, remove: true },
                ],
            }),
        );
        expect(await replayScanCleanupPublicationJournal(nativeManifestPath)).toBe(true);
        expect(await readFile(nativeTarget, 'utf8')).toBe('native-original-bytes');
        expect(existsSync(nativeBackup)).toBe(false);
        expect(existsSync(nativeNewFile)).toBe(false);
        expect(existsSync(nativeJournalPath)).toBe(false);
    });

    it('carries an explicit B&W request to the engine without applying it to an Auto-resolved B&W leaf', async () => {
        const { createCanvas, loadImage } = await import('@napi-rs/canvas');
        const dir = await createTempDir('evb-bw-photo-');
        const image = await loadImage(await readFile('native/scan-cleanup/tests/fixtures/phone-form/photo-soft.jpg'));
        const canvas = createCanvas(image.width, image.height);
        canvas.getContext('2d').drawImage(image, 0, 0);
        const inputPath = join(dir, 'photo.png');
        await writeFile(inputPath, canvas.toBuffer('image/png'));
        const manifestPath = join(dir, 'manifest.json');
        const pages = [true, false].map((explicit, sourcePageIndex) => {
            const name = explicit ? 'explicit' : 'auto';
            return {
                inputPath,
                sourcePageIndex,
                pageMetadataPath: join(dir, name + '-page.json'),
                options: {
                    dpi: 180,
                    sourceDpi: 180,
                    outputMode: 'bw',
                    ...(explicit ? { explicitlyRequestedBw: true } : {}),
                    despeckle: true,
                    cropContent: false,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    layout: 'force-single',
                    manualSkewDegrees: 0,
                },
                outputs: [
                    {
                        outputPath: join(dir, name + '.png'),
                        metadataPath: join(dir, name + '.json'),
                        bilevelOutputPath: join(dir, name + '.pbm'),
                    },
                ],
            };
        });
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'document',
                pages,
            }),
        );
        await createTestBroker(2).run(
            {
                ownerId: 'test:bw-photo',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 2, estimatedResidentBytes: GIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    'ignored',
                    manifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    { allowedPathRoot: dir, brokerRun },
                );
            },
        );
        const explicit = await readFile(join(dir, 'explicit.pbm'));
        const automatic = await readFile(join(dir, 'auto.pbm'));
        expect(explicit.subarray(0, 2).toString()).toBe('P4');
        expect(automatic.subarray(0, 2).toString()).toBe('P4');
        expect(explicit.equals(automatic)).toBe(false);
        expect(JSON.parse(await readFile(join(dir, 'explicit.json'), 'utf8'))).toMatchObject({
            binarizationDiagnostics: { captureDetailApplied: true },
        });
        expect(JSON.parse(await readFile(join(dir, 'auto.json'), 'utf8'))).not.toMatchObject({
            binarizationDiagnostics: { captureDetailApplied: true },
        });
    }, 60_000);

    it('enforces allowedPathRoot containment before any read/write or worker spawn', async () => {
        const rootDir = await createTempDir('evb-p211-root-');
        const outsideDir = await createTempDir('evb-p211-outside-');
        const outsideInput = join(outsideDir, 'outside.ppm');
        await writeFile(outsideInput, createSyntheticSpreadPpm(80, 60));

        const manifestPath = join(rootDir, 'manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'preview',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath: outsideInput,
                        sourcePageIndex: 0,
                        pageMetadataPath: join(rootDir, 'page.json'),
                        options: { dpi: 150, outputMode: 'bw', layout: 'force-single' },
                        outputs: [{ outputPath: join(rootDir, 'out.png'), metadataPath: join(rootDir, 'out.json') }],
                    },
                ],
            }),
        );

        resetScanCleanupEngineStatsForTests();
        const broker = createTestBroker(2);
        await broker.run(
            {
                ownerId: 'test:allowed-root',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 2, estimatedResidentBytes: 512 * 1024 * 1024, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await expect(
                    runScanCleanupEngineManifest(
                        'ignored-binary-path',
                        manifestPath,
                        new AbortController().signal,
                        () => undefined,
                        () => undefined,
                        { allowedPathRoot: rootDir, brokerRun },
                    ),
                ).rejects.toThrow(/outside its allowed root/u);
            },
        );
        expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(0);
    });

    it('terminates every engine worker and rolls back staged outputs cleanly on abort (K1)', async () => {
        const dir = await createTempDir('evb-p211-abort-');
        const inputPath = join(dir, 'page.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(200, 120));
        const existingOut = join(dir, 'out-0.png');
        await writeFile(existingOut, 'pre-existing-bytes');

        const pages = [0, 1, 2, 3].map((i) => ({
            inputPath,
            sourcePageIndex: i,
            pageMetadataPath: join(dir, `page-${String(i)}.json`),
            options: {
                dpi: 150,
                despeckle: true,
                cropContent: false,
                matchPageSize: false,
                pageAlignment: 'top-center',
                outputMode: 'bw',
                layout: 'force-single',
            },
            outputs: [{ outputPath: join(dir, `out-${String(i)}.png`), metadataPath: join(dir, `out-${String(i)}.json`) }],
        }));
        const manifestPath = join(dir, 'abort-manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages,
            }),
        );

        const controller = new AbortController();
        const broker = createTestBroker(2);
        await broker.run(
            {
                ownerId: 'test:abort-k1',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await expect(
                    runScanCleanupEngineManifest(
                        'ignored',
                        manifestPath,
                        controller.signal,
                        () => undefined,
                        (progress) => {
                            if (progress.stage === 'page-complete') {
                                controller.abort(new DOMException('Aborted after first page', 'AbortError'));
                            }
                        },
                        { allowedPathRoot: dir, brokerRun },
                    ),
                ).rejects.toThrow(/Abort/u);
            },
        );

        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        // Rollback restored pre-existing output and removed journal & newly created outputs.
        expect(await readFile(existingOut, 'utf8')).toBe('pre-existing-bytes');
        expect(existsSync(getScanCleanupPublicationJournalPath(manifestPath))).toBe(false);
        expect(existsSync(join(dir, 'out-1.png'))).toBe(false);
    });

    it('shares one recovery promise per scratch root so concurrent sweeps never clobber restored backups (S3 R2)', async () => {
        const tempRoot = await createTempDir('evb-p211-s3-r2-concurrent-');
        const deadScratchDir = join(tempRoot, 'scan-cleanup-run-99999999-dead');
        await mkdir(deadScratchDir, { recursive: true });
        const manifestPath = join(deadScratchDir, 'manifest.json');
        const dest1 = join(tempRoot, 'restored-1.json');
        const dest2 = join(tempRoot, 'restored-2.json');
        await writeFile(dest1, 'original-v1');
        await writeFile(dest2, 'original-v2');

        const tx = await ScanCleanupEnginePublicationTransaction.begin(manifestPath, [dest1, dest2]);
        const s1 = await tx.stageJsonFile(dest1, 'partial-1');
        const s2 = await tx.stageJsonFile(dest2, 'partial-2');
        setBeforeDestinationRenameHookForTests(async (_destinationPath, renameIndex) => {
            if (renameIndex === 1) {
                throw new Error('simulated crash mid-commit');
            }
        });
        await expect(tx.commitPageFiles([s1, s2])).rejects.toThrow('simulated crash mid-commit');
        setBeforeDestinationRenameHookForTests(null);

        // Simulate two concurrent sweeps (e.g., app startup + first conversion) targeting the same scratch root.
        const [sweepA, sweepB] = await Promise.all([
            recoverAndSweepAbandonedScanCleanupScratchDirs(tempRoot, { isProcessAlive: () => false }),
            recoverAndSweepAbandonedScanCleanupScratchDirs(tempRoot, { isProcessAlive: () => false }),
        ]);
        expect(sweepA.recoveredJournals).toBe(1);
        expect(sweepB.recoveredJournals).toBe(1);
        expect(await readFile(dest1, 'utf8')).toBe('original-v1');
        expect(await readFile(dest2, 'utf8')).toBe('original-v2');
        expect(existsSync(getScanCleanupPublicationJournalPath(manifestPath))).toBe(false);
    });

    it('binds both single and threaded Wasm digests in checkpoint identity and records executed Rayon Host B digest in provenance (S4)', async () => {
        const singleWasmPath = resolveScanCleanupSingleWasmPath();
        const threadsWasmPath = resolveScanCleanupThreadsWasmPath();
        expect(singleWasmPath).not.toBeNull();
        expect(threadsWasmPath).not.toBeNull();

        const dir = await createTempDir('evb-p211-s4-dual-');
        const fakeCombineWasm = join(dir, 'evb-pdf-image-combine-host.wasm');
        const fakeQpdf = join(dir, 'qpdf');
        const fakePdftoppm = join(dir, 'pdftoppm');
        const mutableSingleWasm = join(dir, 'evb-scan-cleanup.wasm');
        const mutableThreadsWasm = join(dir, 'evb-scan-cleanup-threads.wasm');
        await Promise.all([
            writeFile(fakeCombineWasm, 'combine-wasm-bytes'),
            writeFile(fakeQpdf, 'qpdf-bytes'),
            writeFile(fakePdftoppm, 'pdftoppm-bytes'),
            writeFile(mutableSingleWasm, 'single-wasm-v1'),
            writeFile(mutableThreadsWasm, 'threads-wasm-v1'),
        ]);

        const singleCopySha = await sha256ScanCleanupFile(mutableSingleWasm);
        const threadsCopyShaV1 = await sha256ScanCleanupFile(mutableThreadsWasm);

        // 1. Checkpoint identity includes both single and threads digests when threads module is present.
        const dualIdentityV1 = await resolveScanCleanupCheckpointNativeToolIdentity({
            scanCleanupBinary: mutableSingleWasm,
            scanCleanupThreadsBinary: mutableThreadsWasm,
            pdfImageCombineBinary: fakeCombineWasm,
            qpdfBinary: fakeQpdf,
            pdftoppmBinary: fakePdftoppm,
            tempDir: dir,
        });
        expect(dualIdentityV1?.scanCleanup).toBe(`wasm-sha256:${singleCopySha}+threads:${threadsCopyShaV1}`);

        // Modifying ONLY the threaded module changes the checkpoint identity, invalidating checkpoint reuse.
        await writeFile(mutableThreadsWasm, 'threads-wasm-v2-modified');
        const threadsCopyShaV2 = await sha256ScanCleanupFile(mutableThreadsWasm);
        const dualIdentityV2 = await resolveScanCleanupCheckpointNativeToolIdentity({
            scanCleanupBinary: mutableSingleWasm,
            scanCleanupThreadsBinary: mutableThreadsWasm,
            pdfImageCombineBinary: fakeCombineWasm,
            qpdfBinary: fakeQpdf,
            pdftoppmBinary: fakePdftoppm,
            tempDir: dir,
        });
        expect(dualIdentityV2?.scanCleanup).toBe(`wasm-sha256:${singleCopySha}+threads:${threadsCopyShaV2}`);
        expect(dualIdentityV2?.scanCleanup).not.toBe(dualIdentityV1?.scanCleanup);

        // 2. A 1-page exclusive Rayon Host B run reports the threaded module's SHA-256 and stamps it in provenance.
        const realSingleSha = await sha256ScanCleanupFile(singleWasmPath!);
        const realThreadsSha = await sha256ScanCleanupFile(threadsWasmPath!);
        expect(realThreadsSha).not.toBe(realSingleSha);

        const inputPath = join(dir, 'exclusive-page.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(200, 120));
        const exclusiveManifestPath = join(dir, 'exclusive-manifest.json');
        await writeFile(
            exclusiveManifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath,
                        sourcePageIndex: 0,
                        pageMetadataPath: join(dir, 'ex-page.json'),
                        options: {
                            dpi: 150,
                            despeckle: false,
                            cropContent: false,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            outputMode: 'bw',
                            layout: 'force-single',
                        },
                        outputs: [{ outputPath: join(dir, 'ex-out.png'), metadataPath: join(dir, 'ex-out.json') }],
                    },
                ],
            }),
        );

        let executedModules: readonly IScanCleanupExecutedEngineModule[] | undefined;
        const broker = createTestBroker(4);
        await broker.run(
            {
                ownerId: 'test:s4-rayon-provenance',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    singleWasmPath!,
                    exclusiveManifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    {
                        allowedPathRoot: dir,
                        brokerRun,
                        onResult: (result) => {
                            executedModules = result.executedEngineModules;
                        },
                    },
                );
            },
        );
        expect(executedModules).toEqual([{ variant: 'threads', moduleSha256: realThreadsSha }]);

        const buildIds = await buildScanCleanupStampBuildIds({
            paths: {
                scanCleanupBinary: singleWasmPath!,
                scanCleanupThreadsBinary: threadsWasmPath!,
                pdfImageCombineBinary: fakeCombineWasm,
                qpdfBinary: fakeQpdf,
                pdftoppmBinary: fakePdftoppm,
                tempDir: dir,
            },
            assemblerBackend: 'host-wasm-pdf-image-combine',
            transportMode: 'file-ppm',
            ...(executedModules === undefined ? {} : { executedScanCleanupModules: executedModules }),
        });
        expect(buildIds.nativeBinarySha256s.scanCleanup).toBe(realThreadsSha);
        expect(buildIds.nativeBinarySha256s.scanCleanup).not.toBe(realSingleSha);

        const sourceSha256 = 'b'.repeat(64);
        const threadsStamp = buildScanCleanupProvenanceStamp({
            sourceSha256,
            effectiveOptions: [
                {
                    sourcePage: 1,
                    options: {
                        qualityPath: 'raster',
                        preserveOriginalQuality: false,
                        layoutMode: 'force-single',
                        readingOrder: 'ltr',
                        dpi: 150,
                        sourceDpi: 150,
                        sourceHasBilevelLayer: false,
                        sourceBackgroundDpi: null,
                        requestedRenderDpi: 150,
                        renderCrop: null,
                        binarization: 'auto',
                        thickness: 0,
                        normalizeIllumination: true,
                        despeckle: false,
                        despeckleLevel: 'off',
                        outputMode: 'bw',
                        preferSoftAlphaForeground: null,
                        resolvedTextToneDiagnostics: null,
                        ocrMode: false,
                        layout: 'force-single',
                        manualSplit: null,
                        automaticSplit: null,
                        manualSkewDegrees: null,
                        manualContentBoxes: {},
                        automaticSkewDegrees: {},
                        automaticContentBoxes: {},
                        manualZones: { picture: [], fill: [] },
                        cropContent: false,
                        matchPageSize: false,
                        pageAlignment: 'top-center',
                        placementOverrides: {},
                        margins: { leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0 },
                        experimental: { autoDewarp: false, autoDewarpDepth: null },
                        rotationDegrees: 0,
                        excluded: false,
                        skipBlankPages: false,
                        maxPixels: 160_000_000,
                        maxDimensionPx: 40_000,
                    },
                },
            ],
            outputMappings: [{ sourcePage: 1, half: 'full', outputOrdinal: 1, rotationDegrees: 0, excluded: false, blank: false }],
            pagePlanDigests: [],
            buildIds,
        });
        expect(
            verifyScanCleanupProvenanceStampHex(encodeScanCleanupProvenanceStampHex(threadsStamp), {
                expectedSourceSha256: sourceSha256,
                expectedNativeBinarySha256s: { scanCleanup: realThreadsSha },
            }).status,
        ).toBe('valid');
    });

    it('persists and restores executed Wasm engine module digests across page checkpoints (S4 R2)', async () => {
        const singleWasmPath = resolveScanCleanupSingleWasmPath()!;
        const threadsWasmPath = resolveScanCleanupThreadsWasmPath()!;
        const realThreadsSha = await sha256ScanCleanupFile(threadsWasmPath);
        const dir = await createTempDir('evb-p211-s4-r2-checkpoint-');
        const checkpointRoot = join(dir, 'checkpoints');
        const scratch1 = join(dir, 'scratch-1');
        const scratch2 = join(dir, 'scratch-2');
        await Promise.all([mkdir(scratch1, { recursive: true }), mkdir(scratch2, { recursive: true })]);

        // Produce real page artifacts via a 1-page exclusive Rayon Host B render.
        const inputPath = join(scratch1, 'input-1.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(200, 120));
        const pageMetaPath = join(scratch1, 'clean-1-page.json');
        const outputPngPath = join(scratch1, 'clean-1-0.png');
        const outputMetaPath = join(scratch1, 'clean-1-0.json');
        const manifestPath = join(scratch1, 'manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath,
                        sourcePageIndex: 0,
                        pageMetadataPath: pageMetaPath,
                        options: {
                            dpi: 150,
                            despeckle: false,
                            cropContent: false,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            outputMode: 'bw',
                            layout: 'force-single',
                        },
                        outputs: [{ outputPath: outputPngPath, metadataPath: outputMetaPath }],
                    },
                ],
            }),
        );
        let executedModules: readonly IScanCleanupExecutedEngineModule[] | undefined;
        const broker = createTestBroker(4);
        await broker.run(
            {
                ownerId: 'test:s4-r2-checkpoint-render',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    singleWasmPath,
                    manifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    {
                        allowedPathRoot: scratch1,
                        brokerRun,
                        onResult: (result) => {
                            executedModules = result.executedEngineModules;
                        },
                    },
                );
            },
        );
        expect(executedModules).toEqual([{ variant: 'threads', moduleSha256: realThreadsSha }]);

        const planSig = 'a'.repeat(64);
        const witness = {
            witnessId: 'f'.repeat(64),
            sourceSha256: 'd'.repeat(64),
            optionsSignature: 'e'.repeat(64),
        };
        const cp1 = await openScanCleanupConversionCheckpoint({
            checkpointDir: checkpointRoot,
            sourcePdfPath: join(dir, 'source.pdf'),
            ownerId: 'owner-1',
            witness,
            documentPageCount: 1,
            mode: 'batch',
            log: () => undefined,
        });
        expect(cp1).not.toBeNull();
        await cp1!.commitCompletedPages(
            [
                {
                    pageNumber: 1,
                    executedEngineModules: executedModules,
                    artifacts: [
                        { scratchPath: pageMetaPath, fileName: 'clean-1-page.json' },
                        { scratchPath: outputPngPath, fileName: 'clean-1-0.png' },
                        { scratchPath: outputMetaPath, fileName: 'clean-1-0.json' },
                    ],
                },
            ],
            planSig,
        );
        await cp1!.close();

        // Resume on a fresh scratch dir: no fresh render runs, yet the restored module digest preserves Rayon Host B provenance.
        const cp2 = await openScanCleanupConversionCheckpoint({
            checkpointDir: checkpointRoot,
            sourcePdfPath: join(dir, 'source.pdf'),
            ownerId: 'owner-2',
            witness,
            documentPageCount: 1,
            mode: 'batch',
            log: () => undefined,
        });
        expect(cp2?.resumed).toBe(true);
        const restoredModules: IScanCleanupExecutedEngineModule[] = [];
        const restored = await cp2!.restoreCompletedPages(scratch2, [1], planSig, undefined, undefined, (page) => {
            if (page.executedEngineModules !== undefined) {
                restoredModules.push(...page.executedEngineModules);
            }
        });
        await cp2!.close();

        expect([...restored]).toEqual([1]);
        expect(restoredModules).toEqual([{ variant: 'threads', moduleSha256: realThreadsSha }]);
        const fakeCombineWasm = join(dir, 'combine.wasm');
        const fakeQpdf = join(dir, 'qpdf');
        const fakePdftoppm = join(dir, 'pdftoppm');
        await Promise.all([writeFile(fakeCombineWasm, 'c'), writeFile(fakeQpdf, 'q'), writeFile(fakePdftoppm, 'p')]);
        const resumedBuildIds = await buildScanCleanupStampBuildIds({
            paths: {
                scanCleanupBinary: singleWasmPath,
                scanCleanupThreadsBinary: threadsWasmPath,
                pdfImageCombineBinary: fakeCombineWasm,
                qpdfBinary: fakeQpdf,
                pdftoppmBinary: fakePdftoppm,
                tempDir: dir,
            },
            assemblerBackend: 'host-wasm-pdf-image-combine',
            transportMode: 'file-ppm',
            executedScanCleanupModules: restoredModules,
        });
        expect(resumedBuildIds.nativeBinarySha256s.scanCleanup).toBe(realThreadsSha);
    });

    it('elides scratch fsync journals only for verified fresh private scratch targets while preserving journals for pre-existing or durable targets', async () => {
        const scratchDir = await createTempDir('scan-cleanup-run-99999-fresh-');
        const manifestPath = join(scratchDir, 'cleanup-manifest-0.json');
        const journalPath = getScanCleanupPublicationJournalPath(manifestPath);
        const freshOut = join(scratchDir, 'clean-1-0.png');
        const freshMeta = join(scratchDir, 'clean-1-page.json');

        // 1. Fresh private scratch with explicit opt-in elides the journal and still commits atomically.
        const freshTx = await ScanCleanupEnginePublicationTransaction.begin(manifestPath, [freshOut, freshMeta], {
            disposableScratchRoot: scratchDir,
        });
        expect(freshTx.isJournalElided).toBe(true);
        expect(existsSync(journalPath)).toBe(false);
        const sOut = await freshTx.stageJsonFile(freshOut, 'fresh-png-bytes');
        const sMeta = await freshTx.stageJsonFile(freshMeta, '{"ok":true}');
        await freshTx.commitPageFiles([sOut, sMeta]);
        // Updating a destination already published by THIS transaction (e.g., reconciled
        // analyze page metadata) atomically replaces our own file without EEXIST failure.
        const sMetaUpdated = await freshTx.stageJsonFile(freshMeta, '{"ok":true,"reconciled":true}');
        await freshTx.commitPageFiles([sMetaUpdated]);
        await freshTx.commit();
        expect(existsSync(journalPath)).toBe(false);
        expect(await readFile(freshOut, 'utf8')).toBe('fresh-png-bytes');
        expect(await readFile(freshMeta, 'utf8')).toBe('{"ok":true,"reconciled":true}');

        // 1b. A file created externally after begin() on an unpublished scratch destination MUST fail with EEXIST.
        const raceManifest = join(scratchDir, 'cleanup-manifest-race.json');
        const raceOut = join(scratchDir, 'clean-race-0.png');
        const raceTx = await ScanCleanupEnginePublicationTransaction.begin(raceManifest, [raceOut], {
            disposableScratchRoot: scratchDir,
        });
        expect(raceTx.isJournalElided).toBe(true);
        await writeFile(raceOut, 'external-file');
        const sRace = await raceTx.stageJsonFile(raceOut, 'staged-file');
        await expect(raceTx.commitPageFiles([sRace])).rejects.toThrow(/Destination file appeared unexpectedly during scratch publication/);
        await raceTx.rollback();
        expect(await readFile(raceOut, 'utf8')).toBe('external-file');

        // 2. Rollback on an elided fresh scratch transaction still removes newly published destinations and staged files.
        const rollbackManifest = join(scratchDir, 'cleanup-manifest-1.json');
        const freshOut2 = join(scratchDir, 'clean-2-0.png');
        const freshMeta2 = join(scratchDir, 'clean-2-page.json');
        const rollbackTx = await ScanCleanupEnginePublicationTransaction.begin(rollbackManifest, [freshOut2, freshMeta2], {
            disposableScratchRoot: scratchDir,
        });
        expect(rollbackTx.isJournalElided).toBe(true);
        const r1 = await rollbackTx.stageJsonFile(freshOut2, 'partial-2');
        await rollbackTx.commitPageFiles([r1]);
        expect(existsSync(freshOut2)).toBe(true);
        await rollbackTx.rollback();
        expect(existsSync(freshOut2)).toBe(false);
        expect(existsSync(freshMeta2)).toBe(false);

        // 3. If ANY destination pre-exists, journal elision MUST be refused and rollback restores original bytes.
        const overwriteManifest = join(scratchDir, 'cleanup-manifest-2.json');
        const overwriteJournalPath = getScanCleanupPublicationJournalPath(overwriteManifest);
        const overwriteTx = await ScanCleanupEnginePublicationTransaction.begin(overwriteManifest, [freshOut, freshMeta2], {
            disposableScratchRoot: scratchDir,
        });
        expect(overwriteTx.isJournalElided).toBe(false);
        expect(existsSync(overwriteJournalPath)).toBe(true);
        const ow1 = await overwriteTx.stageJsonFile(freshOut, 'overwritten-bytes');
        await overwriteTx.commitPageFiles([ow1]);
        await overwriteTx.rollback();
        expect(await readFile(freshOut, 'utf8')).toBe('fresh-png-bytes');
        expect(existsSync(overwriteJournalPath)).toBe(false);

        // 4. Disallowed roots (checkpoint directories and durable output directories) MUST never elide journals.
        const checkpointRoot = join(scratchDir, 'scan-cleanup-checkpoints');
        const durableOutputRoot = join(scratchDir, 'scan-cleanup', 'output');
        await Promise.all([mkdir(checkpointRoot, { recursive: true }), mkdir(durableOutputRoot, { recursive: true })]);
        const cpTx = await ScanCleanupEnginePublicationTransaction.begin(
            join(checkpointRoot, 'manifest.json'),
            [join(checkpointRoot, 'out.json')],
            { disposableScratchRoot: checkpointRoot },
        );
        expect(cpTx.isJournalElided).toBe(false);
        expect(existsSync(getScanCleanupPublicationJournalPath(join(checkpointRoot, 'manifest.json')))).toBe(true);
        await cpTx.rollback();

        const durableTx = await ScanCleanupEnginePublicationTransaction.begin(
            join(durableOutputRoot, 'manifest.json'),
            [join(durableOutputRoot, 'out.pdf')],
            { disposableScratchRoot: durableOutputRoot },
        );
        expect(durableTx.isJournalElided).toBe(false);
        expect(existsSync(getScanCleanupPublicationJournalPath(join(durableOutputRoot, 'manifest.json')))).toBe(true);
        await durableTx.rollback();
    });

    it('dispatches multi-page analyze manifests across multiple parallel Host A workers under a multi-token lease', async () => {
        const dir = await createTempDir('evb-p211-parallel-');
        const inputPath = join(dir, 'page.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(240, 140));

        const pages = [0, 1, 2, 3].map((i) => ({
            inputPath,
            sourcePageIndex: i,
            pageMetadataPath: join(dir, `page-${String(i)}.json`),
            options: {
                dpi: 150,
                despeckle: false,
                cropContent: false,
                matchPageSize: false,
                pageAlignment: 'top-center',
                outputMode: 'bw',
                layout: 'auto',
            },
            outputs: [],
        }));
        const manifestPath = join(dir, 'analyze-parallel.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'analyze',
                renderMode: 'preview',
                canvasScope: 'page',
                pages,
            }),
        );

        resetScanCleanupEngineStatsForTests();
        const broker = createTestBroker(4);
        await broker.run(
            {
                ownerId: 'test:parallel-analyze',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 4, estimatedResidentBytes: 1024 * 1024 * 1024, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    'ignored-binary-path',
                    manifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    { allowedPathRoot: dir, brokerRun, maxThreads: 4 },
                );
            },
        );
        expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBeGreaterThanOrEqual(2);
    });

    it('OPT-07: pools contiguous distinct primary reruns in secondary reconciliation while preserving analysis order and keeping alternates sequential', async () => {
        const dir = await createTempDir('evb-opt07-secondary-pool-');
        const inputPath = join(dir, 'page.ppm');
        const alternatePath = join(dir, 'page-1-alt.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(160, 100));
        await writeFile(alternatePath, Buffer.alloc(0));

        const pages = [0, 1, 2, 3].map((index) => ({
            inputPath,
            sourcePageIndex: index,
            pageMetadataPath: join(dir, `page-${String(index)}.json`),
            options: {
                dpi: 150,
                despeckle: false,
                cropContent: false,
                matchPageSize: false,
                pageAlignment: 'top-center',
                outputMode: 'bw',
                layout: 'auto',
            },
            outputs: [],
            ...(index === 1
                ? {
                      alternateInputPath: alternatePath,
                      alternateView: {
                          primaryWidthPoints: 612,
                          primaryHeightPoints: 792,
                          widthPoints: 612,
                          heightPoints: 792,
                          options: {
                              dpi: 150,
                              despeckle: false,
                              cropContent: false,
                              matchPageSize: false,
                              pageAlignment: 'top-center',
                              outputMode: 'bw',
                              layout: 'auto',
                          },
                      },
                  }
                : {}),
        }));
        const manifestPath = join(dir, 'analyze-secondary-pool.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'analyze',
                renderMode: 'preview',
                canvasScope: 'page',
                pages,
            }),
        );

        const makePageMeta = (sourcePageIndex: number, tag: string) =>
            JSON.stringify({
                version: 3,
                sourcePageIndex,
                layoutClassification: 'single-uncut-page',
                layoutConfidence: 0.95,
                cutterXPx: null,
                rotationDegrees: 0,
                canvasScope: 'page',
                excluded: false,
                blankOutputsSkipped: 0,
                outputCount: 1,
                tag,
            });

        let planCallCount = 0;
        let receivedSecondaryAnalyses: Array<{ job: { index: number; view: string; rerun: boolean }; pageMetadataJson?: string }> = [];
        let activeSecondaryAnalyze = 0;
        let peakSecondaryConcurrent = 0;
        let activeAtAlternateLease = 0;
        let secondaryRun1Page0Release: (() => void) | null = null;
        let secondaryRun1Page2Finished = false;
        let secondaryRun1BothStarted = false;
        let secondaryRun1EnteredCount = 0;
        const secondaryRun1Barrier = Promise.withResolvers<void>();

        const bundleDir = join(process.cwd(), 'dist-electron');
        const customAdapter = createScanCleanupEngineHostAdapter({
            workerFactories: {
                single: (_workerPath, workerData) => {
                    class FakeSingleWorker extends EventEmitter {
                        postMessage(rawMessage: unknown): void {
                            const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                            if (msg.type !== 'call') {
                                return;
                            }
                            const { callId, request } = msg;
                            const replyOk = (pageMetadataJson: string, detailsJson: string) => {
                                this.emit('message', {
                                    type: 'call-result',
                                    callId,
                                    ok: true,
                                    result: {
                                        variant: 'single',
                                        moduleSha256: workerData.moduleSha256,
                                        pageMetadataJson,
                                        detailsJson,
                                        outputs: [],
                                        linearMemoryBytes: 64 * 1024,
                                        timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                                    },
                                });
                            };
                            if (request.operation === 'plan-analysis') {
                                planCallCount += 1;
                                const parsed = JSON.parse(request.requestJson) as {
                                    analyses: Array<{ job: { index: number; view: string; rerun: boolean }; pageMetadataJson?: string }>;
                                };
                                if (planCallCount === 1) {
                                    replyOk(
                                        '',
                                        JSON.stringify({
                                            kind: 'analyze',
                                            jobs: [
                                                { index: 0, view: 'primary', rerun: false },
                                                { index: 1, view: 'primary', rerun: false },
                                                { index: 2, view: 'primary', rerun: false },
                                                { index: 3, view: 'primary', rerun: false },
                                            ],
                                        }),
                                    );
                                    return;
                                }
                                if (planCallCount === 2) {
                                    replyOk(
                                        '',
                                        JSON.stringify({
                                            kind: 'analyze',
                                            jobs: [
                                                { index: 0, view: 'primary', rerun: true },
                                                { index: 2, view: 'primary', rerun: true },
                                                { index: 1, view: 'alternate', rerun: true },
                                                { index: 3, view: 'primary', rerun: true },
                                                { index: 3, view: 'primary', rerun: true },
                                                { index: 1, view: 'primary', rerun: true },
                                            ],
                                        }),
                                    );
                                    return;
                                }
                                receivedSecondaryAnalyses = parsed.analyses.slice(4);
                                replyOk(
                                    '',
                                    JSON.stringify({
                                        kind: 'finished',
                                        pages: [0, 1, 2, 3].map((i) => makePageMeta(i, `final-${String(i)}`)),
                                    }),
                                );
                                return;
                            }
                            if (request.operation === 'analyze-page') {
                                const parsed = JSON.parse(request.requestJson) as { sourcePageIndex: number };
                                if (planCallCount === 1) {
                                    replyOk(
                                        makePageMeta(parsed.sourcePageIndex, `primary-${String(parsed.sourcePageIndex)}`),
                                        JSON.stringify({ reconciliation: { pass: 1, index: parsed.sourcePageIndex } }),
                                    );
                                    return;
                                }
                                // Secondary pass
                                activeSecondaryAnalyze += 1;
                                peakSecondaryConcurrent = Math.max(peakSecondaryConcurrent, activeSecondaryAnalyze);
                                const finish = (tag: string) => {
                                    activeSecondaryAnalyze -= 1;
                                    replyOk(
                                        makePageMeta(parsed.sourcePageIndex, tag),
                                        JSON.stringify({ reconciliation: { pass: 2, tag } }),
                                    );
                                };
                                // Run 1: [primary(0), primary(2)] must run concurrently; finish page 2 BEFORE page 0
                                // to prove output order preserves original input order [0, 2].
                                if (parsed.sourcePageIndex === 0 && !secondaryRun1BothStarted) {
                                    secondaryRun1EnteredCount += 1;
                                    if (secondaryRun1EnteredCount === 2) {
                                        secondaryRun1BothStarted = true;
                                        secondaryRun1Barrier.resolve();
                                    }
                                    secondaryRun1Page0Release = () => finish('sec-0');
                                    return;
                                }
                                if (parsed.sourcePageIndex === 2 && !secondaryRun1Page2Finished) {
                                    secondaryRun1EnteredCount += 1;
                                    if (secondaryRun1EnteredCount === 2) {
                                        secondaryRun1BothStarted = true;
                                        secondaryRun1Barrier.resolve();
                                    }
                                    void secondaryRun1Barrier.promise.then(() => {
                                        secondaryRun1Page2Finished = true;
                                        finish('sec-2');
                                        // Release page 0 AFTER page 2 completes.
                                        setTimeout(() => {
                                            secondaryRun1Page0Release?.();
                                        }, 5);
                                    });
                                    return;
                                }
                                finish(`sec-${String(parsed.sourcePageIndex)}`);
                            }
                        }

                        terminate(): Promise<number> {
                            this.emit('exit', 0);
                            return Promise.resolve(0);
                        }
                    }
                    const fake = new FakeSingleWorker();
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'ready',
                            moduleSha256: workerData.moduleSha256,
                            linearMemoryBytes: 64 * 1024,
                        });
                    });
                    return fake as unknown as Worker;
                },
            },
        });
        await activeHostController?.shutdown();
        activeHostController = createDesktopEngineHostController({
            family: 'scan-cleanup',
            hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
            fork() {
                const child = new InProcessScanCleanupUtilityChild(customAdapter, bundleDir);
                queueMicrotask(() => child.emit('spawn'));
                return child;
            },
        });
        setScanCleanupEngineLaneOpenerForTests((start, options) => activeHostController!.openLane(start, options));

        const alternateEvents: Array<{ stage: string; pageNumber?: number | undefined; alternateView?: boolean | undefined }> = [];
        const broker = createTestBroker(4);
        await broker.run(
            {
                ownerId: 'test:opt07-secondary-pool',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: { cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1 },
                memoryAdmissionTimeoutMs: null,
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    'ignored',
                    manifestPath,
                    new AbortController().signal,
                    () => undefined,
                    (progress: TNativeScanCleanupProgressV3) => {
                        if (
                            (progress.stage === 'page-input-required' || progress.stage === 'page-input-released') &&
                            progress.alternateView === true
                        ) {
                            activeAtAlternateLease = Math.max(activeAtAlternateLease, activeSecondaryAnalyze);
                            alternateEvents.push({
                                stage: progress.stage,
                                pageNumber: progress.pageNumber,
                                alternateView: progress.alternateView,
                            });
                        }
                    },
                    { allowedPathRoot: dir, brokerRun, maxThreads: 4 },
                );
            },
        );

        expect(secondaryRun1BothStarted).toBe(true);
        expect(peakSecondaryConcurrent).toBeGreaterThanOrEqual(2);
        // Alternate view ran sequentially with no secondary primary jobs in flight and preserved its acquire/release events.
        expect(activeAtAlternateLease).toBe(0);
        expect(alternateEvents).toEqual([
            { stage: 'page-input-required', pageNumber: 2, alternateView: true },
            { stage: 'page-input-released', pageNumber: 2, alternateView: true },
        ]);
        // Returned secondary analyses preserve exact original input order and preserve `{job}` for empty alternate.
        expect(receivedSecondaryAnalyses.map((entry) => entry.job)).toEqual([
            { index: 0, view: 'primary', rerun: true },
            { index: 2, view: 'primary', rerun: true },
            { index: 1, view: 'alternate', rerun: true },
            { index: 3, view: 'primary', rerun: true },
            { index: 3, view: 'primary', rerun: true },
            { index: 1, view: 'primary', rerun: true },
        ]);
        expect(receivedSecondaryAnalyses[0]?.pageMetadataJson).toContain('"sec-0"');
        expect(receivedSecondaryAnalyses[1]?.pageMetadataJson).toContain('"sec-2"');
        expect(receivedSecondaryAnalyses[2]).toEqual({ job: { index: 1, view: 'alternate', rerun: true } });
        expect(receivedSecondaryAnalyses[3]?.pageMetadataJson).toContain('"sec-3"');
        expect(receivedSecondaryAnalyses[4]?.pageMetadataJson).toContain('"sec-3"');
        expect(receivedSecondaryAnalyses[5]?.pageMetadataJson).toContain('"sec-1"');
    });

    it('OPT-08: admits Rayon Host B on multi-page render in verified 1-in-flight memory fit band and keeps Host A when over-budget', async () => {
        const singleWasmPath = resolveScanCleanupSingleWasmPath()!;
        const threadsWasmPath = resolveScanCleanupThreadsWasmPath()!;
        const realSingleSha = await sha256ScanCleanupFile(singleWasmPath);
        const realThreadsSha = await sha256ScanCleanupFile(threadsWasmPath);

        const dir = await createTempDir('evb-opt08-manifest-');
        const inputPath = join(dir, 'page.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(200, 120));

        const makeManifest = async (name: string) => {
            const manifestPath = join(dir, `${name}.json`);
            await writeFile(
                manifestPath,
                JSON.stringify({
                    version: 3,
                    operation: 'render',
                    renderMode: 'final',
                    canvasScope: 'page',
                    pages: [0, 1].map((index) => ({
                        inputPath,
                        sourcePageIndex: index,
                        pageMetadataPath: join(dir, `${name}-page-${String(index)}.json`),
                        options: {
                            dpi: 150,
                            despeckle: false,
                            cropContent: false,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            outputMode: 'bw',
                            layout: 'force-single',
                        },
                        outputs: [
                            {
                                outputPath: join(dir, `${name}-out-${String(index)}.png`),
                                metadataPath: join(dir, `${name}-out-${String(index)}.json`),
                            },
                        ],
                    })),
                }),
            );
            return manifestPath;
        };

        const MIB = 1024 * 1024;
        const broker = createTestBroker(4);

        // 1. Lease resident budget = 240 MiB (< 2 * ~128.4 MiB per page, so 1-in-flight band,
        //    but >= ~128.5 MiB + 3 * 32 MiB = ~224.5 MiB -> fits Host B with 3 threads!).
        const fitManifestPath = await makeManifest('fit-band');
        let fitExecutedModules: readonly IScanCleanupExecutedEngineModule[] | undefined;
        await broker.run(
            {
                ownerId: 'test:opt08-fit-band',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: { cpuTokens: 4, estimatedResidentBytes: 240 * MIB, nativeProcesses: 0, ioWeight: 1 },
                memoryAdmissionTimeoutMs: null,
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    singleWasmPath,
                    fitManifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    {
                        allowedPathRoot: dir,
                        brokerRun,
                        maxThreads: 4,
                        onResult: (result) => {
                            fitExecutedModules = result.executedEngineModules;
                        },
                    },
                );
            },
        );
        expect(fitExecutedModules).toEqual([{ variant: 'threads', moduleSha256: realThreadsSha }]);

        // 2. Lease resident budget = 150 MiB (still 1-in-flight band, but < ~128.5 MiB + 2 * 32 MiB = ~192.5 MiB -> must stay Host A!).
        const tightManifestPath = await makeManifest('tight-band');
        let tightExecutedModules: readonly IScanCleanupExecutedEngineModule[] | undefined;
        await broker.run(
            {
                ownerId: 'test:opt08-tight-band',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: { cpuTokens: 4, estimatedResidentBytes: 150 * MIB, nativeProcesses: 0, ioWeight: 1 },
                memoryAdmissionTimeoutMs: null,
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    singleWasmPath,
                    tightManifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    {
                        allowedPathRoot: dir,
                        brokerRun,
                        maxThreads: 4,
                        onResult: (result) => {
                            tightExecutedModules = result.executedEngineModules;
                        },
                    },
                );
            },
        );
        expect(tightExecutedModules).toEqual([{ variant: 'single', moduleSha256: realSingleSha }]);
    });
});
