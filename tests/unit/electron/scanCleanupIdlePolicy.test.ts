import { EventEmitter } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
    IDesktopEngineFamilyIdleLanePolicy,
    IDesktopEngineLane,
    IDesktopEngineLaneReadyInfo,
} from '@electron/utils/desktopEngineHostClient';
import type { TDesktopEngineFamily } from '@electron/utils/desktopEngineHostProtocol';

const mocks = vi.hoisted(() => {
    const registeredPolicies = new Map<TDesktopEngineFamily, IDesktopEngineFamilyIdleLanePolicy>();
    const unregisterSpy = vi.fn();
    const notifyIdleSpy = vi.fn();
    return {
        registeredPolicies,
        unregisterSpy,
        notifyIdleSpy,
    };
});

vi.mock('@electron/utils/desktopEngineHostClient', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/utils/desktopEngineHostClient')>();
    return {
        ...actual,
        registerDesktopEngineFamilyIdleLanePolicy: vi.fn((family: TDesktopEngineFamily, policy: IDesktopEngineFamilyIdleLanePolicy) => {
            mocks.registeredPolicies.set(family, policy);
            return () => {
                mocks.unregisterSpy(family);
                mocks.registeredPolicies.delete(family);
            };
        }),
        notifyDesktopEngineFamilyLaneIdle: mocks.notifyIdleSpy,
    };
});

function createTinyPpm(width = 8, height = 8): Buffer {
    const header = Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii');
    const pixels = Buffer.alloc(width * height * 3, 240);
    return Buffer.concat([header, pixels]);
}

function createFakeScanCleanupLane(moduleSha256: string): IDesktopEngineLane {
    const emitter = new EventEmitter();
    const exitDeferred = Promise.withResolvers<number>();
    let exited = false;
    const readyInfo: IDesktopEngineLaneReadyInfo = {
        details: {
            moduleSha256,
            linearMemoryBytes: 64 * 1024,
        },
    };
    const markExited = (code = 0) => {
        if (exited) {
            return;
        }
        exited = true;
        exitDeferred.resolve(code);
        emitter.emit('exit', code);
    };
    return Object.assign(emitter, {
        id: 1,
        family: 'scan-cleanup' as const,
        kind: 'scan-cleanup-serial' as const,
        ready: Promise.resolve(readyInfo),
        failure: undefined,
        get exited() {
            return exited;
        },
        exitProof: exitDeferred.promise,
        postMessage(message: unknown) {
            const payload = message as { callId?: number };
            if (typeof payload?.callId === 'number') {
                queueMicrotask(() => {
                    emitter.emit(
                        'message',
                        {
                            type: 'call-result',
                            callId: payload.callId,
                            ok: true,
                            result: {
                                variant: 'single',
                                moduleSha256,
                                pageMetadataJson: '{}',
                                detailsJson: '{}',
                                outputs: [],
                                linearMemoryBytes: 64 * 1024,
                                timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                            },
                        },
                        {},
                    );
                });
            }
        },
        cancel() {},
        terminate() {
            markExited(0);
            return exitDeferred.promise;
        },
    });
}

describe('scan-cleanup warm pool idle-lane policy', () => {
    let tempDir: string | null = null;

    beforeEach(() => {
        mocks.registeredPolicies.clear();
        mocks.unregisterSpy.mockClear();
        mocks.notifyIdleSpy.mockClear();
    });

    afterEach(async () => {
        const { setScanCleanupEngineLaneOpenerForTests, shutdownScanCleanupEngineClient } =
            await import('@electron/features/scan-cleanup/engine/scanCleanupEngineClient');
        await shutdownScanCleanupEngineClient();
        setScanCleanupEngineLaneOpenerForTests(null);
        if (tempDir !== null) {
            await rm(tempDir, { recursive: true, force: true });
            tempDir = null;
        }
    });

    it('registers a reclaimable idle-lane policy on warm-pool park, protects active sessions, and unregisters on shutdown', async () => {
        const {
            getScanCleanupEngineStatsForTests,
            runScanCleanupEngineCall,
            setScanCleanupEngineLaneOpenerForTests,
            shutdownScanCleanupEngineClient,
            withScanCleanupWarmPoolSession,
        } = await import('@electron/features/scan-cleanup/engine/scanCleanupEngineClient');
        const { JobBroker } = await import('@electron/resources/jobBroker');

        tempDir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-idle-policy-'));
        const inputPath = join(tempDir, 'tiny.ppm');
        await writeFile(inputPath, createTinyPpm());
        setScanCleanupEngineLaneOpenerForTests((start) => {
            return createFakeScanCleanupLane(start.wasm?.expectedSha256 ?? '');
        });

        const broker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 2,
        });

        const runOneCall = () =>
            broker.run(
                {
                    ownerId: 'test:warm-pool-policy',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 64 * 1024 * 1024, nativeProcesses: 0, ioWeight: 1 },
                },
                async (brokerRun) => {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'plan-analysis',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: inputPath }],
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

        // 1. Inside an active warm-pool session, parked lanes are protected from cross-family eviction.
        await withScanCleanupWarmPoolSession(async () => {
            await runOneCall();
            const policy = mocks.registeredPolicies.get('scan-cleanup');
            expect(policy).toBeDefined();
            expect(mocks.notifyIdleSpy).toHaveBeenCalledWith('scan-cleanup');
            expect(getScanCleanupEngineStatsForTests().warmPoolWorkers).toBe(1);
            expect(policy!.hasProtectedLanes()).toBe(true);
            expect(policy!.hasReclaimableIdleLanes()).toBe(false);
            policy!.reclaimIdleLanes();
            expect(getScanCleanupEngineStatsForTests().warmPoolWorkers).toBe(1);
        }, broker);
        expect(getScanCleanupEngineStatsForTests().warmPoolWorkers).toBe(0);

        // 2. Outside a warm-pool session, a parked lane is reclaimable and evicted by cross-family cap.
        await runOneCall();
        const policy = mocks.registeredPolicies.get('scan-cleanup');
        expect(policy).toBeDefined();
        expect(getScanCleanupEngineStatsForTests().warmPoolWorkers).toBe(1);
        expect(policy!.hasProtectedLanes()).toBe(false);
        expect(policy!.hasReclaimableIdleLanes()).toBe(true);

        policy!.reclaimIdleLanes();
        await Promise.resolve();
        expect(getScanCleanupEngineStatsForTests().warmPoolWorkers).toBe(0);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(policy!.hasReclaimableIdleLanes()).toBe(false);

        await shutdownScanCleanupEngineClient();
        expect(mocks.unregisterSpy).toHaveBeenCalledWith('scan-cleanup');
        expect(mocks.registeredPolicies.has('scan-cleanup')).toBe(false);
    });
});
