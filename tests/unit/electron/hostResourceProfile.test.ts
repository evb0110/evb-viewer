import { beforeEach, describe, expect, it, vi } from 'vitest';
import { PROCESS_SAFE_MODE_ARGUMENT } from '@electron/processDeathRecovery';
import { HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX, decodeHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';

const GIB = 1024 ** 3;

describe('main host resource profile', () => {
    beforeEach(() => {
        vi.resetModules();
    });

    it('captures CPU, RAM, safe mode, and frozen GPU state once', async () => {
        const { encodeHostResourceProfileArgument, getHostResourceProfileSnapshot, initializeHostResourceProfile } =
            await import('@electron/resources/hostResourceProfile');
        const gpuStatus = {
            gpu_compositing: 'enabled',
            webgl: 'enabled',
        };
        const snapshot = initializeHostResourceProfile({
            app: { getGPUFeatureStatus: vi.fn(() => gpuStatus) } as never,
            argv: ['electron', PROCESS_SAFE_MODE_ARGUMENT],
            availableParallelism: vi.fn(() => 8),
            cpus: vi.fn(() => Array.from({ length: 2 })),
            totalmem: vi.fn(() => 16 * GIB),
            performanceMode: 'auto',
        });

        expect(snapshot).toEqual({
            logicalCpus: 8,
            totalRamBytes: 16 * GIB,
            safeMode: true,
            gpuStatus,
            detectedTier: 'high',
            performanceMode: 'auto',
            tier: 'high',
        });
        expect(getHostResourceProfileSnapshot()).toBe(snapshot);
        expect(Object.isFrozen(snapshot)).toBe(true);
        expect(Object.isFrozen(snapshot.gpuStatus)).toBe(true);

        const encodedArgument = encodeHostResourceProfileArgument(snapshot);
        expect(encodedArgument).toMatch(new RegExp(`^${HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX}`));
        const encodedSnapshot = encodedArgument.slice(HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX.length);
        expect(decodeHostResourceProfileSnapshot(JSON.parse(Buffer.from(encodedSnapshot, 'base64url').toString('utf8')))).toEqual(snapshot);
    });

    it('falls back to the CPU list and omits failed GPU capture', async () => {
        const { initializeHostResourceProfile } = await import('@electron/resources/hostResourceProfile');
        const snapshot = initializeHostResourceProfile({
            app: {
                getGPUFeatureStatus: vi.fn(() => {
                    throw new Error('GPU unavailable');
                }),
            } as never,
            argv: ['electron'],
            availableParallelism: vi.fn(() => {
                throw new Error('CPU count unavailable');
            }),
            cpus: vi.fn(() => Array.from({ length: 4 })),
            totalmem: vi.fn(() => 24 * GIB),
            performanceMode: 'low',
        });

        expect(snapshot).toEqual({
            logicalCpus: 4,
            totalRamBytes: 24 * GIB,
            safeMode: false,
            detectedTier: 'medium',
            performanceMode: 'low',
            tier: 'low',
        });
        expect(snapshot).not.toHaveProperty('gpuStatus');
    });

    it('updates the frozen snapshot when gpu-info-update reports software compositing', async () => {
        const { getHostResourceProfileSnapshot, initializeHostResourceProfile } = await import('@electron/resources/hostResourceProfile');
        let gpuStatus: Record<string, string> = {
            '2d_canvas': 'enabled',
            gpu_compositing: 'enabled',
        };
        const listeners = new Map<string, () => void>();
        const initialSnapshot = initializeHostResourceProfile({
            app: {
                getGPUFeatureStatus: vi.fn(() => gpuStatus),
                on: vi.fn((event: string, listener: () => void) => {
                    listeners.set(event, listener);
                }),
            } as never,
            argv: ['electron'],
            availableParallelism: vi.fn(() => 16),
            totalmem: vi.fn(() => 32 * GIB),
            performanceMode: 'auto',
        });

        expect(initialSnapshot.gpuStatus?.gpu_compositing).toBe('enabled');

        gpuStatus = {
            '2d_canvas': 'unavailable_software',
            gpu_compositing: 'disabled_software',
        };
        listeners.get('gpu-info-update')?.();

        const updatedSnapshot = getHostResourceProfileSnapshot();
        expect(updatedSnapshot).not.toBe(initialSnapshot);
        expect(Object.isFrozen(updatedSnapshot)).toBe(true);
        expect(Object.isFrozen(updatedSnapshot.gpuStatus)).toBe(true);
        expect(updatedSnapshot.gpuStatus).toEqual(gpuStatus);
        expect(updatedSnapshot.tier).toBe('high');
    });

    it('awaits initial Electron GPU info settlement before Window 1 opens without stalling slow hosts', async () => {
        const { awaitInitialHostGpuStatus, getHostResourceProfileSnapshot, initializeHostResourceProfile } =
            await import('@electron/resources/hostResourceProfile');
        let gpuStatus: Record<string, string> = {};
        const listeners = new Map<string, () => void>();
        const app = {
            getGPUFeatureStatus: () => gpuStatus,
            on: vi.fn((event: string, listener: () => void) => {
                listeners.set(event, listener);
            }),
            getGPUInfo: vi.fn(async (infoType: 'basic' | 'complete') => {
                expect(infoType).toBe('complete');
                return {};
            }),
        };
        initializeHostResourceProfile({
            app: app as never,
            performanceMode: 'auto',
            argv: [],
            availableParallelism: () => 8,
            totalmem: () => 16 * 1024 ** 3,
        });
        expect(getHostResourceProfileSnapshot().gpuStatus).toEqual({});

        const waitPromise = awaitInitialHostGpuStatus(app as never, 150);
        // Even if getGPUInfo('complete') resolves while gpuStatus is still empty,
        // wait for gpu-info-update rather than returning an unusable empty snapshot.
        await Promise.resolve();
        await Promise.resolve();
        gpuStatus = {
            '2d_canvas': 'unavailable_software',
            gpu_compositing: 'disabled_software',
        };
        listeners.get('gpu-info-update')?.();

        const settled = await waitPromise;
        expect(app.getGPUInfo).toHaveBeenCalledWith('complete');
        expect(settled?.gpuStatus).toEqual({
            '2d_canvas': 'unavailable_software',
            gpu_compositing: 'disabled_software',
        });
        expect(getHostResourceProfileSnapshot().gpuStatus?.gpu_compositing).toBe('disabled_software');
    });

    it('honors EVB_TEST_HOST_RAM_MB only when EVB_AUTOMATION_USER_DATA_DIR is set', async () => {
        const { resolveEffectiveHostTotalRamBytes } = await import('@node-runtime/resolveEffectiveHostTotalRamBytes');
        const readHostRam = () => 16 * GIB;

        expect(resolveEffectiveHostTotalRamBytes({ EVB_TEST_HOST_RAM_MB: '3072' }, readHostRam)).toBe(16 * GIB);
        expect(
            resolveEffectiveHostTotalRamBytes(
                {
                    EVB_AUTOMATION_USER_DATA_DIR: '/tmp/evb-auto',
                    EVB_TEST_HOST_RAM_MB: '3072',
                },
                readHostRam,
            ),
        ).toBe(3072 * 1024 * 1024);
        expect(
            resolveEffectiveHostTotalRamBytes(
                {
                    EVB_AUTOMATION_USER_DATA_DIR: '/tmp/evb-auto',
                    EVB_TEST_HOST_RAM_MB: '128',
                },
                readHostRam,
            ),
        ).toBe(16 * GIB);
    });
});
