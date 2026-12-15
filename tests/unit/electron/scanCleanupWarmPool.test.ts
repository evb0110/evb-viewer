import { EventEmitter } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
    drainScanCleanupWarmPool,
    getScanCleanupEngineStatsForTests,
    resetScanCleanupEngineStatsForTests,
    runScanCleanupEngineCall,
    setScanCleanupEngineLaneOpenerForTests,
    setScanCleanupEngineSystemMemoryInfoReaderForTests,
    shutdownScanCleanupEngineClient,
    withScanCleanupWarmPoolSession,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import { SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES } from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import type {
    IScanCleanupEngineHostCallMessage,
    TScanCleanupEngineHostReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import {
    JobBroker,
    MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
    resolveMainJobBrokerCapacity,
} from '@electron/resources/jobBroker';
import type { IDesktopEngineLane } from '@electron/utils/desktopEngineHostClient';
import type { IDesktopEngineLaneStartDescriptor } from '@electron/utils/desktopEngineHostProtocol';

let nextFakeLaneId = 1;

class FakeWarmPoolLane extends EventEmitter implements IDesktopEngineLane {
    public readonly id: number;
    public readonly family = 'scan-cleanup' as const;
    public readonly kind: IDesktopEngineLaneStartDescriptor['kind'];
    public readonly ready: Promise<{ details?: Record<string, unknown> }>;
    public readonly exitProof: Promise<number>;
    public exited = false;
    public failure: Error | undefined = undefined;
    public callsHandled = 0;

    private readonly resolveExitProof: (code: number) => void;
    private readonly linearMemoryBytes: number;

    public constructor(start: IDesktopEngineLaneStartDescriptor, linearMemoryBytes: number) {
        super();
        this.id = nextFakeLaneId++;
        this.kind = start.kind;
        this.linearMemoryBytes = linearMemoryBytes;
        let resolveExit!: (code: number) => void;
        this.exitProof = new Promise<number>((resolve) => {
            resolveExit = resolve;
        });
        this.resolveExitProof = resolveExit;
        this.ready = Promise.resolve({
            details: { moduleSha256: start.wasm?.expectedSha256 ?? '' },
        });
    }

    public postMessage(payload: unknown): void {
        const message = payload as IScanCleanupEngineHostCallMessage;
        this.callsHandled += 1;
        const reply: TScanCleanupEngineHostReply = {
            type: 'call-result',
            callId: message.callId,
            ok: true,
            result: {
                variant: 'single',
                moduleSha256: 'a'.repeat(64),
                pageMetadataJson: '{}',
                detailsJson: '{}',
                outputs: [],
                linearMemoryBytes: this.linearMemoryBytes,
                timings: { totalMs: 2, ioReadMs: 0.5, wasmRunMs: 1, ioWriteMs: 0.5 },
            },
        };
        queueMicrotask(() => {
            if (!this.exited) {
                this.emit('message', reply, { requestId: message.callId });
            }
        });
    }

    public cancel(): void {
        // No-op in fake lane.
    }

    public async terminate(): Promise<number> {
        if (this.exited) {
            return 0;
        }
        this.exited = true;
        this.resolveExitProof(0);
        this.emit('exit', 0);
        return 0;
    }
}

function createTestBroker() {
    const capacity = resolveMainJobBrokerCapacity({
        logicalCpus: 8,
        totalRamBytes: 16 * 1024 ** 3,
        safeMode: false,
        detectedTier: 'high',
        performanceMode: 'auto',
        tier: 'high',
    });
    return new JobBroker(capacity, {
        maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
        interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        readSystemMemoryInfo: () => ({
            totalBytes: 16 * 1024 ** 3,
            availableBytes: 12 * 1024 ** 3,
            freeBytes: 12 * 1024 ** 3,
        }),
    });
}

describe('scanCleanupEngineClient warm pool', () => {
    let tempDir = '';
    let inputPgmPath = '';

    beforeEach(async () => {
        resetScanCleanupEngineStatsForTests();
        setScanCleanupEngineSystemMemoryInfoReaderForTests(() => ({
            totalBytes: 16 * 1024 ** 3,
            availableBytes: 12 * 1024 ** 3,
            freeBytes: 12 * 1024 ** 3,
        }));
        tempDir = await mkdtemp(join(tmpdir(), 'evb-warm-pool-'));
        inputPgmPath = join(tempDir, 'page.pgm');
        const header = Buffer.from('P5\n4 4\n255\n', 'ascii');
        const pixels = Buffer.alloc(16, 240);
        await writeFile(inputPgmPath, Buffer.concat([header, pixels]));
    });

    afterEach(async () => {
        await shutdownScanCleanupEngineClient();
        setScanCleanupEngineLaneOpenerForTests(null);
        setScanCleanupEngineSystemMemoryInfoReaderForTests(null);
        resetScanCleanupEngineStatsForTests();
        if (tempDir) {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('reuses a single warm lane across short-lived broker leases, accounts parked memory, and drains cleanly at session close', async () => {
        const broker = createTestBroker();
        const spawnedLanes: FakeWarmPoolLane[] = [];
        const retainedBytes = 64 * 1024 * 1024;
        setScanCleanupEngineLaneOpenerForTests((start) => {
            const lane = new FakeWarmPoolLane(start, retainedBytes);
            spawnedLanes.push(lane);
            return lane;
        });

        await withScanCleanupWarmPoolSession(async () => {
            for (let i = 0; i < 4; i += 1) {
                await broker.run(
                    {
                        ownerId: `ocr:test:${i}`,
                        kind: 'ocr-preprocess',
                        priority: 'user',
                        memoryAdmissionTimeoutMs: null,
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 128 * 1024 * 1024,
                            nativeProcesses: 0,
                            ioWeight: 1,
                        },
                    },
                    async (brokerRun) => {
                        await runScanCleanupEngineCall(
                            {
                                operation: 'analyze-ocr-layout',
                                planesMode: 'raw',
                                requestJson: JSON.stringify({ sourcePageIndex: i }),
                                attachments: [{ role: 'input', path: inputPgmPath }],
                            },
                            {
                                brokerRun,
                                cpuTokens: 1,
                                exclusivePage: false,
                                reuseWarmPool: true,
                                signal: new AbortController().signal,
                            },
                        );
                    },
                );
            }

            // All 4 calls across 4 separate leases reused 1 warm worker, and its
            // retained memory is charged as standalone parked memory while idle.
            expect(spawnedLanes).toHaveLength(1);
            expect(spawnedLanes[0]!.callsHandled).toBe(4);
            expect(spawnedLanes[0]!.exited).toBe(false);
            expect(getScanCleanupEngineStatsForTests()).toMatchObject({
                liveWorkers: 1,
                warmPoolWorkers: 1,
                totalWorkersSpawned: 1,
                totalWorkersRecycled: 0,
            });
            const snapshotWhileIdle = broker.getSnapshot();
            expect(snapshotWhileIdle.used.cpuTokens).toBe(0);
            expect(snapshotWhileIdle.used.ioWeight).toBe(0);
            expect(snapshotWhileIdle.parked.standaloneBytes).toBe(retainedBytes);
        }, broker);

        // Session close drained the warm pool with exit proof and released parked memory.
        expect(spawnedLanes[0]!.exited).toBe(true);
        expect(getScanCleanupEngineStatsForTests()).toMatchObject({
            liveWorkers: 0,
            warmPoolWorkers: 0,
        });
        expect(broker.getSnapshot().parked.standaloneBytes).toBe(0);
    });

    it('recycles warm-pooled lanes that exceed the 256 MiB linear-memory cap immediately', async () => {
        const broker = createTestBroker();
        const spawnedLanes: FakeWarmPoolLane[] = [];
        const oversizedBytes = SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES + 16 * 1024 * 1024;
        setScanCleanupEngineLaneOpenerForTests((start) => {
            const lane = new FakeWarmPoolLane(start, oversizedBytes);
            spawnedLanes.push(lane);
            return lane;
        });

        await broker.run(
            {
                ownerId: 'ocr:oversized',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * 1024 * 1024,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            },
            async (brokerRun) => {
                await runScanCleanupEngineCall(
                    {
                        operation: 'analyze-ocr-layout',
                        planesMode: 'raw',
                        requestJson: JSON.stringify({ sourcePageIndex: 0 }),
                        attachments: [{ role: 'input', path: inputPgmPath }],
                    },
                    {
                        brokerRun,
                        cpuTokens: 1,
                        exclusivePage: false,
                        reuseWarmPool: true,
                        signal: new AbortController().signal,
                    },
                );
            },
        );

        expect(spawnedLanes).toHaveLength(1);
        expect(spawnedLanes[0]!.exited).toBe(true);
        expect(getScanCleanupEngineStatsForTests()).toMatchObject({
            liveWorkers: 0,
            warmPoolWorkers: 0,
            totalWorkersRecycled: 1,
        });
        expect(broker.getSnapshot().parked.standaloneBytes).toBe(0);
    });

    it('evicts idle warm-pooled lanes when broker memory reclamation fires', async () => {
        const broker = new JobBroker(
            {
                cpuTokens: 4,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 2,
                ioWeight: 4,
            },
            {
                readSystemMemoryInfo: () => ({
                    totalBytes: 16 * 1024 ** 3,
                    availableBytes: 12 * 1024 ** 3,
                    freeBytes: 12 * 1024 ** 3,
                }),
            },
        );
        const spawnedLanes: FakeWarmPoolLane[] = [];
        const retainedBytes = 64 * 1024 * 1024;
        setScanCleanupEngineLaneOpenerForTests((start) => {
            const lane = new FakeWarmPoolLane(start, retainedBytes);
            spawnedLanes.push(lane);
            return lane;
        });

        await broker.run(
            {
                ownerId: 'ocr:reclaim-test',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * 1024 * 1024,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            },
            async (brokerRun) => {
                await runScanCleanupEngineCall(
                    {
                        operation: 'analyze-ocr-layout',
                        planesMode: 'raw',
                        requestJson: JSON.stringify({ sourcePageIndex: 0 }),
                        attachments: [{ role: 'input', path: inputPgmPath }],
                    },
                    {
                        brokerRun,
                        cpuTokens: 1,
                        exclusivePage: false,
                        reuseWarmPool: true,
                        signal: new AbortController().signal,
                    },
                );
            },
        );

        expect(broker.getSnapshot().parked.standaloneBytes).toBe(retainedBytes);

        // Request almost all broker memory to trigger the broker's memory reclaimer.
        const fullCapacityBytes = broker.getSnapshot().capacity.estimatedResidentBytes;
        const bigLease = await broker.acquire({
            ownerId: 'other:big-job',
            kind: 'scan-cleanup',
            priority: 'user',
            memoryAdmissionTimeoutMs: null,
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: fullCapacityBytes,
                nativeProcesses: 0,
                ioWeight: 1,
            },
        });
        try {
            expect(spawnedLanes[0]!.exited).toBe(true);
            expect(getScanCleanupEngineStatsForTests().warmPoolWorkers).toBe(0);
            expect(broker.getSnapshot().parked.standaloneBytes).toBe(0);
        } finally {
            bigLease.release();
        }
        await drainScanCleanupWarmPool(broker);
    });
});
