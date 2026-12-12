import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    JobBroker,
    JobBrokerLowMemoryAdmissionError,
    JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
    getActiveJobBrokerLease,
    isJobBrokerLowMemoryAdmissionError,
    type IJobBrokerRequest,
    type IJobBrokerRunContext,
    MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
    MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES,
    type IJobResourceVector,
    resolveBatchLeaseCeiling,
    resolveMainJobBrokerCapacity,
} from '@electron/resources/jobBroker';
import { decodeSystemMemoryInfo } from '@electron/resources/systemMemoryInfo';
import type { IHostResourceProfileSnapshot, THostResourceTier } from '@contracts/hostResourceProfile';

const CAPACITY = {
    cpuTokens: 2,
    estimatedResidentBytes: 200,
    nativeProcesses: 2,
    ioWeight: 2,
};
const GIB = 1024 ** 3;

function createResourceProfile(logicalCpus: number, totalRamBytes: number, tier: THostResourceTier): IHostResourceProfileSnapshot {
    return {
        logicalCpus,
        totalRamBytes,
        safeMode: false,
        detectedTier: tier,
        performanceMode: 'auto',
        tier,
    };
}

function createRequest(overrides: Partial<IJobBrokerRequest> = {}): IJobBrokerRequest {
    return {
        ownerId: 'renderer-1',
        kind: 'preview',
        priority: 'user',
        memoryAdmissionTimeoutMs: null,
        resources: {
            cpuTokens: 1,
            estimatedResidentBytes: 100,
            nativeProcesses: 1,
            ioWeight: 1,
        },
        ...overrides,
    };
}

describe('JobBroker', () => {
    it.each([
        ['auto', 6],
        ['low', 2],
    ] as const)('uses the %s CPU budget on a RAM-limited host without changing other budgets', async (performanceMode, cpuTokens) => {
        const capacity = resolveMainJobBrokerCapacity({
            ...createResourceProfile(8, 8 * GIB, 'low'),
            performanceMode,
        });
        expect(capacity).toEqual({
            cpuTokens,
            estimatedResidentBytes: 6 * GIB,
            nativeProcesses: 2,
            ioWeight: 4,
        });
        const broker = new JobBroker(capacity, {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        });
        const page = await broker.acquire(createRequest({ resources: capacity }));
        const queuedPage = broker.acquire(createRequest({ ownerId: 'second-page' }));
        const interactive = await broker.acquire(
            createRequest({
                ownerId: 'visible-page',
                admissionClass: 'interactive',
                resources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            }),
        );
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 1,
            usedBulk: capacity,
        });
        interactive.release();
        page.release();
        (await queuedPage).release();
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it.each([
        {
            host: '4 GiB, 2 cores',
            cpus: 2,
            ramGiB: 4,
            tier: 'low',
            expected: {
                cpuTokens: 1,
                estimatedResidentBytes: 2 * GIB,
                nativeProcesses: 1,
                ioWeight: 4,
            },
        },
        {
            host: '8 GiB, 8 cores (medium tier floor)',
            cpus: 8,
            ramGiB: 16,
            tier: 'medium',
            expected: {
                cpuTokens: 6,
                estimatedResidentBytes: 13.6 * GIB,
                nativeProcesses: 4,
                ioWeight: 5,
            },
        },
        {
            host: '36 GiB, 11 cores',
            cpus: 11,
            ramGiB: 36,
            tier: 'high',
            expected: {
                cpuTokens: 8,
                estimatedResidentBytes: 32 * GIB,
                nativeProcesses: 5,
                ioWeight: 5,
            },
        },
        {
            host: '16 GiB, 64 cores',
            cpus: 64,
            ramGiB: 16,
            tier: 'high',
            expected: {
                cpuTokens: 48,
                estimatedResidentBytes: 13.6 * GIB,
                nativeProcesses: 27,
                ioWeight: 27,
            },
        },
    ] satisfies Array<{
        host: string;
        cpus: number;
        ramGiB: number;
        tier: THostResourceTier;
        expected: IJobResourceVector;
    }>)('scales the main budget on a $host host', ({ cpus, ramGiB, tier, expected }) => {
        expect(resolveMainJobBrokerCapacity(createResourceProfile(cpus, ramGiB * GIB, tier))).toEqual(expected);
    });

    it('computes a batch lease ceiling that reserves one maximum single job on capable profiles', () => {
        const capacity11c = resolveMainJobBrokerCapacity(createResourceProfile(11, 36 * GIB, 'high'));
        expect(resolveBatchLeaseCeiling(capacity11c)).toEqual({
            cpuTokens: 7,
            estimatedResidentBytes: capacity11c.estimatedResidentBytes - MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes,
            nativeProcesses: 4,
            ioWeight: 1,
        });
        const capacity16c = resolveMainJobBrokerCapacity(createResourceProfile(16, 32 * GIB, 'high'));
        expect(resolveBatchLeaseCeiling(capacity16c)).toEqual({
            cpuTokens: 11,
            estimatedResidentBytes: capacity16c.estimatedResidentBytes - MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes,
            nativeProcesses: 7,
            ioWeight: 4,
        });
        const capacity2c = resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low'));
        expect(resolveBatchLeaseCeiling(capacity2c)).toEqual({
            cpuTokens: 1,
            estimatedResidentBytes: capacity2c.estimatedResidentBytes - MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes,
            nativeProcesses: 1,
            ioWeight: 1,
        });
    });

    it('lets bounded single-job work run ahead of an aged batch waiter that is already blocked by an active batch lease', async () => {
        let now = 0;
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(11, 36 * GIB, 'high'));
        const broker = new JobBroker(capacity, {
            now: () => now,
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        });
        const batchResources: IJobResourceVector = {
            cpuTokens: 7,
            estimatedResidentBytes: 2 * GIB,
            nativeProcesses: 4,
            ioWeight: 1,
        };
        const activeBatch = await broker.acquire(
            createRequest({
                ownerId: 'scan-cleanup-1',
                kind: 'scan-cleanup',
                resources: batchResources,
            }),
        );
        let queuedBatchGranted = false;
        const queuedBatch = broker
            .acquire(
                createRequest({
                    ownerId: 'scan-cleanup-2',
                    kind: 'scan-cleanup',
                    resources: batchResources,
                }),
            )
            .then((lease) => {
                queuedBatchGranted = true;
                return lease;
            });

        // Age the queued batch job past one aging interval so it is protected.
        now += 10_000;

        // A bounded single-job OCR raster (ioWeight: 2) and save (ioWeight: 4) run
        // immediately while activeBatch still blocks queuedBatch.
        const ocrRaster = await broker.acquire(
            createRequest({
                ownerId: 'ocr-1',
                kind: 'pdf-raster-host',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 400 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            }),
        );
        expect(queuedBatchGranted).toBe(false);
        ocrRaster.release();

        const saveVerify = await broker.acquire(
            createRequest({
                ownerId: 'save-1',
                kind: 'document-save-utility',
                resources: MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES,
            }),
        );
        expect(queuedBatchGranted).toBe(false);
        saveVerify.release();

        // Another multi-slot batch job must NOT jump ahead of the aged batch waiter.
        let secondBatchGranted = false;
        const secondBatch = broker
            .acquire(
                createRequest({
                    ownerId: 'combine-1',
                    kind: 'pdf-image-combine',
                    resources: {
                        cpuTokens: 2,
                        estimatedResidentBytes: 1 * GIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                secondBatchGranted = true;
                return lease;
            });
        await flushMicrotasks();
        expect(secondBatchGranted).toBe(false);

        // Once activeBatch finishes while a single-job lease holds a resource
        // queuedBatch needs, protection resumes immediately so a new single-job
        // request cannot jump ahead and starve queuedBatch.
        const inFlightOcr = await broker.acquire(
            createRequest({
                ownerId: 'ocr-2',
                kind: 'pdf-raster-host',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 256 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            }),
        );
        const queuedFullBatch = broker.acquire(
            createRequest({
                ownerId: 'scan-cleanup-full',
                kind: 'scan-cleanup',
                resources: {
                    ...batchResources,
                    cpuTokens: capacity.cpuTokens,
                },
            }),
        );
        let fullBatchGranted = false;
        void queuedFullBatch.then(() => {
            fullBatchGranted = true;
        });
        now += 10_000;
        activeBatch.release();
        // queuedBatch (7 CPU) fits beside inFlightOcr (1 CPU), then secondBatch (2 CPU) fits
        // once queuedBatch releases; after both batch leases finish, only single-job inFlightOcr
        // remains active, so protection around aged queuedFullBatch (8 CPU) must resume immediately.
        const queuedBatchLease = await queuedBatch;
        expect(queuedBatchGranted).toBe(true);
        queuedBatchLease.release();
        const secondBatchLease = await secondBatch;
        expect(secondBatchGranted).toBe(true);
        secondBatchLease.release();
        await flushMicrotasks();
        expect(fullBatchGranted).toBe(false);

        let starvingOcrGranted = false;
        const starvingOcr = broker
            .acquire(
                createRequest({
                    ownerId: 'ocr-3',
                    kind: 'ocr-engine-pass',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 256 * 1024 * 1024,
                        nativeProcesses: 0,
                        ioWeight: 0,
                    },
                }),
            )
            .then((lease) => {
                starvingOcrGranted = true;
                return lease;
            });
        await flushMicrotasks();
        expect(starvingOcrGranted).toBe(false);

        inFlightOcr.release();
        const fullBatchLease = await queuedFullBatch;
        expect(fullBatchGranted).toBe(true);
        expect(starvingOcrGranted).toBe(false);
        fullBatchLease.release();
        (await starvingOcr).release();
    });

    it('admits a leaf inside a lease that holds the whole capacity, one leaf at a time', async () => {
        const broker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 100,
            nativeProcesses: 1,
            ioWeight: 1,
        });
        const leaf = createRequest({
            ownerId: 'native-command',
            kind: 'native-command',
            admissionClass: 'leaf',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 10,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        const outer = await broker.acquire(
            createRequest({
                ownerId: 'outer',
                resources: broker.getSnapshot().capacity,
            }),
        );

        const nested = await broker.acquire(leaf);
        let secondGranted = false;
        const second = broker.acquire(leaf).then((lease) => {
            secondGranted = true;
            return lease;
        });
        const bulk = broker.acquire(createRequest({ ownerId: 'bulk' }));
        await Promise.resolve();
        expect(secondGranted).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 2,
        });

        nested.release();
        (await second).release();
        outer.release();
        (await bulk).release();
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    function createLeafRequest(signal?: AbortSignal) {
        return createRequest({
            ownerId: 'native-command',
            kind: 'native-command',
            admissionClass: 'leaf',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 1,
                nativeProcesses: 1,
                ioWeight: 1,
            },
            ...(signal ? { signal } : {}),
        });
    }

    async function flushMicrotasks() {
        for (let step = 0; step < 10; step += 1) {
            await Promise.resolve();
        }
    }

    // Sol's probe: each leaf's child is never proven gone, so each stays charged.
    async function runLeavesWithUnprovenChildren(broker: JobBroker, attempts: number) {
        const { markUnprovenNativeTermination } = await import('@electron/utils/nativeTerminationProof');
        const proofs: Array<PromiseWithResolvers<boolean>> = [];
        const queued: AbortController[] = [];
        for (let attempt = 0; attempt < attempts; attempt += 1) {
            const controller = new AbortController();
            const proof = Promise.withResolvers<boolean>();
            let admitted = false;
            const run = broker
                .run(createLeafRequest(controller.signal), async ({ onTerminationProof }) => {
                    admitted = true;
                    proofs.push(proof);
                    onTerminationProof(proof.promise);
                    throw markUnprovenNativeTermination(new Error('native timeout'), 'still alive');
                })
                .catch(() => undefined);
            await flushMicrotasks();
            if (!admitted) {
                queued.push(controller);
                // The rest would queue behind it the same way.
                void run;
                break;
            }
        }
        return {
            proofs,
            queued,
        };
    }

    it('stops admitting leaves at the process budget when no child is ever proven gone', async () => {
        const broker = new JobBroker(CAPACITY);

        const { proofs, queued } = await runLeavesWithUnprovenChildren(broker, 12);
        proofs.forEach((proof) => proof.resolve(false));
        await flushMicrotasks();

        expect(proofs).toHaveLength(CAPACITY.nativeProcesses);
        expect(broker.getSnapshot()).toMatchObject({
            active: CAPACITY.nativeProcesses,
            queued: 1,
            used: { nativeProcesses: CAPACITY.nativeProcesses },
        });
        queued.forEach((controller) => controller.abort());
    });

    it('releases a lease granted as its signal aborts with an unproven reason, before its work starts', async () => {
        const { markUnprovenNativeTermination } = await import('@electron/utils/nativeTerminationProof');
        const broker = new JobBroker(CAPACITY);
        const controller = new AbortController();
        const reason = markUnprovenNativeTermination(new Error('sibling not proven dead'), 'sibling alive');
        let entered = false;

        const scoped = broker.run(
            createRequest({
                signal: controller.signal,
                resources: CAPACITY,
            }),
            async () => {
                entered = true;
            },
        );
        controller.abort(reason);

        await expect(scoped).rejects.toBe(reason);
        expect(entered).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            used: { nativeProcesses: 0 },
        });
    });

    it('keeps only the lease whose own child is unproven when a shared job signal stops a sibling', async () => {
        const { markUnprovenNativeTermination } = await import('@electron/utils/nativeTerminationProof');
        const broker = new JobBroker(CAPACITY);
        const jobAbort = new AbortController();
        const renderResources = {
            cpuTokens: 1,
            estimatedResidentBytes: 50,
            nativeProcesses: 1,
            ioWeight: 1,
        };
        const engineStarted = Promise.withResolvers<void>();
        // An OCR engine pass: no native child of its own, stopped by the job.
        const enginePass = broker.run(
            createRequest({
                ownerId: 'ocr-job',
                kind: 'ocr-engine-pass',
                signal: jobAbort.signal,
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 100,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            }),
            async () => {
                engineStarted.resolve();
                await new Promise((_resolve, reject) => {
                    jobAbort.signal.addEventListener('abort', () => reject(jobAbort.signal.reason), { once: true });
                });
            },
        );
        await engineStarted.promise;
        // The page render whose child outlived its kill stops the whole job.
        const render = broker.run(
            createRequest({
                ownerId: 'ocr-job',
                kind: 'ocr-render',
                resources: renderResources,
            }),
            async ({ onTerminationProof }) => {
                onTerminationProof(Promise.resolve(false));
                const failure = markUnprovenNativeTermination(new Error('node child timed out'), 'node child alive');
                jobAbort.abort(failure);
                throw failure;
            },
        );

        await expect(render).rejects.toThrow('node child timed out');
        await expect(enginePass).rejects.toThrow('node child timed out');
        await flushMicrotasks();
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            used: renderResources,
        });
    });

    it.each(['abort', 'cancelOwner'] as const)('runs work a blocked head held back once that head leaves by %s', async (leave) => {
        let now = 0;
        const broker = new JobBroker(CAPACITY, { now: () => now });
        const small = {
            cpuTokens: 1,
            estimatedResidentBytes: 100,
            nativeProcesses: 1,
            ioWeight: 1,
        };
        const occupant = await broker.acquire(
            createRequest({
                ownerId: 'occupant',
                resources: small,
            }),
        );
        const headAbort = new AbortController();
        const head = broker.acquire(
            createRequest({
                ownerId: 'head',
                resources: CAPACITY,
                signal: headAbort.signal,
            }),
        );
        void head.catch(() => undefined);
        // The head ages, so smaller work may not take what it needs.
        now += 5_000;
        let behindGranted = false;
        const behind = broker
            .acquire(
                createRequest({
                    ownerId: 'behind',
                    resources: small,
                }),
            )
            .then((lease) => {
                behindGranted = true;
                return lease;
            });
        await flushMicrotasks();
        expect(behindGranted).toBe(false);

        if (leave === 'abort') {
            headAbort.abort();
        } else {
            broker.cancelOwner('head');
        }
        await flushMicrotasks();

        // Granted as the head leaves, without waiting for another broker event.
        expect(behindGranted).toBe(true);
        (await behind).release();
        occupant.release();
    });

    it('validates an explicit run context lease only while it is running on the expected broker', async () => {
        const broker = new JobBroker(CAPACITY);
        const otherBroker = new JobBroker(CAPACITY);
        let capturedRun: IJobBrokerRunContext | undefined;

        await broker.run(createRequest(), async (brokerRun) => {
            capturedRun = brokerRun;
            expect(getActiveJobBrokerLease(brokerRun)).toBe(brokerRun.lease);
            expect(getActiveJobBrokerLease(brokerRun, broker)).toBe(brokerRun.lease);
            expect(getActiveJobBrokerLease(brokerRun, otherBroker)).toBeUndefined();
            expect(
                getActiveJobBrokerLease({
                    ...brokerRun,
                    broker: otherBroker,
                }),
            ).toBeUndefined();
            // Fabricated broker object with isActive: () => true must be rejected.
            expect(
                getActiveJobBrokerLease({
                    ...brokerRun,
                    broker: {
                        isActive: () => true,
                        isRunningLease: () => true,
                    } as unknown as JobBroker,
                }),
            ).toBeUndefined();
            // Forged lease object reusing an active token must be rejected.
            expect(
                getActiveJobBrokerLease({
                    ...brokerRun,
                    lease: {
                        token: brokerRun.lease.token,
                        resources: brokerRun.lease.resources,
                        release: () => false,
                        shrink: () => false,
                    },
                }),
            ).toBeUndefined();
        });

        expect(getActiveJobBrokerLease(capturedRun)).toBeUndefined();
        expect(getActiveJobBrokerLease(undefined)).toBeUndefined();

        // A completed run retained for an unproven child must not authorize another child.
        const unprovenProof = Promise.withResolvers<boolean>();
        let retainedRun: IJobBrokerRunContext | undefined;
        await broker.run(createRequest(), async (brokerRun) => {
            retainedRun = brokerRun;
            brokerRun.onTerminationProof(unprovenProof.promise);
        });
        expect(broker.isActive(retainedRun!.lease)).toBe(true);
        expect(broker.isRunningLease(retainedRun!.lease)).toBe(false);
        expect(getActiveJobBrokerLease(retainedRun, broker)).toBeUndefined();
        unprovenProof.resolve(true);
        await flushMicrotasks();
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('reconfigures capacity only before work is admitted', async () => {
        const broker = new JobBroker(CAPACITY);
        broker.reconfigureCapacity({
            ...CAPACITY,
            cpuTokens: 1,
        });
        expect(broker.getSnapshot().capacity.cpuTokens).toBe(1);

        const lease = await broker.acquire(createRequest());
        expect(() => broker.reconfigureCapacity(CAPACITY)).toThrow('cannot be reconfigured after work is admitted');
        lease.release();
    });

    it('holds work until the full resource vector is available', async () => {
        const broker = new JobBroker(CAPACITY);
        const first = await broker.acquire(createRequest({ resources: CAPACITY }));
        let secondGranted = false;
        const secondPromise = broker.acquire(createRequest()).then((lease) => {
            secondGranted = true;
            return lease;
        });

        await Promise.resolve();
        expect(secondGranted).toBe(false);
        expect(first.release()).toBe(true);
        const second = await secondPromise;
        expect(secondGranted).toBe(true);
        expect(second.release()).toBe(true);
    });

    it.each([
        [2, 'low'],
        [16, 'high'],
    ] as const)('preserves the interactive document lifecycle above full bulk capacity on %i-CPU %s hosts', async (logicalCpus, tier) => {
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(logicalCpus, 16 * GIB, tier));
        const broker = new JobBroker(capacity, {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        });
        const bulk = await broker.acquire(
            createRequest({
                ownerId: 'bulk-tab',
                kind: 'bulk-operation',
                resources: capacity,
            }),
        );

        const workingCopy = await broker.acquire(
            createRequest({
                ownerId: 'document-tab',
                kind: 'pdf-working-copy',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 64 * 1024 * 1024,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            }),
        );
        const fingerprint = await broker.acquire(
            createRequest({
                ownerId: 'document-tab',
                kind: 'document-save-utility',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            }),
        );
        expect(broker.getSnapshot()).toMatchObject({
            active: 3,
            queued: 0,
            usedBulk: capacity,
        });
        fingerprint.release();
        workingCopy.release();
        bulk.release();
    });

    it('keeps the interactive burst bounded to two reserved slots', async () => {
        const interactiveSlot = {
            cpuTokens: 1,
            estimatedResidentBytes: 100,
            nativeProcesses: 1,
            ioWeight: 1,
        };
        const broker = new JobBroker(CAPACITY, {
            maxInteractiveJobResources: interactiveSlot,
            interactiveReserve: {
                cpuTokens: 2,
                estimatedResidentBytes: 200,
                nativeProcesses: 2,
                ioWeight: 2,
            },
        });
        const bulk = await broker.acquire(
            createRequest({
                ownerId: 'bulk-tab',
                resources: CAPACITY,
            }),
        );
        const first = await broker.acquire(
            createRequest({
                ownerId: 'interactive-1',
                admissionClass: 'interactive',
            }),
        );
        const second = await broker.acquire(
            createRequest({
                ownerId: 'interactive-2',
                admissionClass: 'interactive',
            }),
        );
        let thirdGranted = false;
        const thirdPromise = broker
            .acquire(
                createRequest({
                    ownerId: 'interactive-3',
                    admissionClass: 'interactive',
                }),
            )
            .then((lease) => {
                thirdGranted = true;
                return lease;
            });

        await Promise.resolve();
        expect(thirdGranted).toBe(false);
        first.release();
        const third = await thirdPromise;
        expect(thirdGranted).toBe(true);
        third.release();
        second.release();
        bulk.release();
    });

    it('rejects an interactive request larger than the reserved slot', async () => {
        const broker = new JobBroker(CAPACITY, {
            maxInteractiveJobResources: {
                cpuTokens: 1,
                estimatedResidentBytes: 100,
                nativeProcesses: 1,
                ioWeight: 1,
            },
            interactiveReserve: {
                cpuTokens: 2,
                estimatedResidentBytes: 200,
                nativeProcesses: 2,
                ioWeight: 2,
            },
        });

        await expect(
            broker.acquire(
                createRequest({
                    admissionClass: 'interactive',
                    resources: {
                        ...CAPACITY,
                        cpuTokens: 2,
                    },
                }),
            ),
        ).rejects.toThrow('exceeds broker interactive job limit');
        expect(broker.getSnapshot().queued).toBe(0);
    });

    it('admits a new PDF through its first page while scan cleanup stays visible', async () => {
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(11, 32 * GIB, 'high'));
        const broker = new JobBroker(capacity, {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        });
        const rasterConcurrency = Math.min(
            capacity.cpuTokens,
            capacity.nativeProcesses - 2,
            Math.floor(capacity.estimatedResidentBytes / (128 * 1024 * 1024)),
        );
        const detection = await broker.acquire(
            createRequest({
                ownerId: 'scan-cleanup-tab',
                kind: 'scan-cleanup-detect-all',
                resources: {
                    cpuTokens: rasterConcurrency,
                    estimatedResidentBytes: rasterConcurrency * 128 * 1024 * 1024,
                    nativeProcesses: rasterConcurrency + 1,
                    ioWeight: 2,
                },
            }),
        );
        const cleanupPreview = await broker.acquire(
            createRequest({
                ownerId: 'scan-cleanup-tab-1',
                kind: 'scan-cleanup-preview',
                priority: 'visible',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        let secondCleanupGranted = false;
        const secondCleanupPromise = broker
            .acquire(
                createRequest({
                    ownerId: 'scan-cleanup-tab-2',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 128 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                secondCleanupGranted = true;
                return lease;
            });
        const workingCopy = await broker.acquire(
            createRequest({
                ownerId: 'pdf-tab',
                kind: 'pdf-working-copy',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 64 * 1024 * 1024,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            }),
        );
        const firstPage = await broker.acquire(
            createRequest({
                ownerId: 'pdf-tab',
                kind: 'native-pdf-preview',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );

        expect(broker.getSnapshot()).toMatchObject({
            active: 4,
            queued: 1,
        });
        expect(secondCleanupGranted).toBe(false);
        cleanupPreview.release();
        const secondCleanupPreview = await secondCleanupPromise;
        expect(secondCleanupGranted).toBe(true);
        secondCleanupPreview.release();
        firstPage.release();
        workingCopy.release();
        detection.release();
    });

    it('prioritizes visible work while preserving FIFO within a priority', async () => {
        const broker = new JobBroker({
            ...CAPACITY,
            cpuTokens: 1,
        });
        const blocker = await broker.acquire(createRequest());
        const order: string[] = [];
        const background = broker
            .acquire(
                createRequest({
                    ownerId: 'background-owner',
                    priority: 'background',
                }),
            )
            .then((lease) => {
                order.push('background');
                return lease;
            });
        const visible = broker
            .acquire(
                createRequest({
                    ownerId: 'visible-owner',
                    priority: 'visible',
                }),
            )
            .then((lease) => {
                order.push('visible');
                return lease;
            });

        blocker.release();
        const visibleLease = await visible;
        expect(order).toEqual(['visible']);
        visibleLease.release();
        const backgroundLease = await background;
        expect(order).toEqual(['visible', 'background']);
        backgroundLease.release();
    });

    it('enforces per-owner feature caps while allowing another renderer through', async () => {
        const broker = new JobBroker(CAPACITY);
        const first = await broker.acquire(createRequest({ perOwnerLimit: 1 }));
        let sameOwnerGranted = false;
        const sameOwner = broker.acquire(createRequest({ perOwnerLimit: 1 })).then((lease) => {
            sameOwnerGranted = true;
            return lease;
        });
        const otherOwner = await broker.acquire(
            createRequest({
                ownerId: 'renderer-2',
                perOwnerLimit: 1,
            }),
        );

        expect(sameOwnerGranted).toBe(false);
        otherOwner.release();
        first.release();
        const sameOwnerLease = await sameOwner;
        sameOwnerLease.release();
    });

    it('cancels queued owner work in cancelOwner while holding active charges until release', async () => {
        const broker = new JobBroker({
            ...CAPACITY,
            cpuTokens: 1,
        });
        const active = await broker.acquire(createRequest({ ownerId: 'closing-owner' }));
        const ownerQueued = broker.acquire(createRequest({ ownerId: 'closing-owner' }));
        let competitorGranted = false;
        const competitorQueued = broker.acquire(createRequest({ ownerId: 'next-owner' })).then((lease) => {
            competitorGranted = true;
            return lease;
        });

        broker.cancelOwner('closing-owner', 'native cleanup is still pending');

        await expect(ownerQueued).rejects.toThrow('native cleanup is still pending');
        await Promise.resolve();
        expect(competitorGranted).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 1,
            used: active.resources,
            usedBulk: active.resources,
        });

        expect(active.release()).toBe(true);
        const next = await competitorQueued;
        expect(competitorGranted).toBe(true);
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 0,
            used: next.resources,
        });
        expect(next.release()).toBe(true);
    });

    it('removes aborted queued requests', async () => {
        const broker = new JobBroker({
            ...CAPACITY,
            cpuTokens: 1,
        });
        const blocker = await broker.acquire(createRequest());
        const controller = new AbortController();
        const queued = broker.acquire(createRequest({ signal: controller.signal }));

        controller.abort(new Error('navigation ended'));
        await expect(queued).rejects.toThrow('navigation ended');
        expect(broker.getSnapshot().queued).toBe(0);
        blocker.release();
    });

    it('rejects jobs that can never fit without occupying the queue', async () => {
        const broker = new JobBroker(CAPACITY);

        await expect(
            broker.acquire(
                createRequest({
                    resources: {
                        ...CAPACITY,
                        estimatedResidentBytes: CAPACITY.estimatedResidentBytes + 1,
                    },
                }),
            ),
        ).rejects.toThrow('exceeds broker capacity');
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('bounds queued jobs globally before allocating more queue metadata', async () => {
        const broker = new JobBroker(
            {
                ...CAPACITY,
                cpuTokens: 1,
            },
            {
                maxQueuedJobs: 2,
                maxQueuedJobsPerOwner: 2,
            },
        );
        const blocker = await broker.acquire(createRequest());
        const firstQueued = broker.acquire(createRequest({ ownerId: 'owner-1' }));
        const secondQueued = broker.acquire(createRequest({ ownerId: 'owner-2' }));

        await expect(broker.acquire(createRequest({ ownerId: 'owner-3' }))).rejects.toThrow('queue is full (2 jobs)');
        expect(broker.getSnapshot().queued).toBe(2);

        blocker.release();
        const firstLease = await firstQueued;
        firstLease.release();
        const secondLease = await secondQueued;
        secondLease.release();
    });

    it.each(['success', 'ordinary-failure'] as const)('holds the scoped vector until work settles: %s', async (outcome) => {
        const broker = new JobBroker(CAPACITY);
        const work = Promise.withResolvers<number>();
        const request = createRequest({ resources: CAPACITY });
        const error = new Error('confirmed ordinary failure');
        const scoped = broker.run(request, () => work.promise);
        const observed = scoped.catch((failure: unknown) => failure);
        const competitor = broker.acquire(createRequest({ ownerId: 'competitor' }));
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 1,
            used: CAPACITY,
        });
        if (outcome === 'success') {
            work.resolve(42);
        } else {
            work.reject(error);
        }
        expect(await observed).toBe(outcome === 'success' ? 42 : error);
        const lease = await competitor;
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 0,
            used: lease.resources,
        });
        lease.release();
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('does not invoke queued scoped work after its caller aborts', async () => {
        const broker = new JobBroker(CAPACITY);
        const blocker = await broker.acquire(createRequest({ resources: CAPACITY }));
        const controller = new AbortController();
        let entered = false;
        const scoped = broker.run(createRequest({ signal: controller.signal }), async () => {
            entered = true;
        });
        controller.abort(new Error('queued operation closed'));
        await expect(scoped).rejects.toThrow('queued operation closed');
        blocker.release();
        expect(entered).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('rechecks cancellation between a synchronous grant and the work callback', async () => {
        const broker = new JobBroker(CAPACITY);
        const controller = new AbortController();
        let entered = false;
        const scoped = broker.run(
            createRequest({
                signal: controller.signal,
                resources: CAPACITY,
            }),
            async () => {
                entered = true;
            },
        );
        controller.abort(new Error('aborted just after grant'));
        await expect(scoped).rejects.toThrow('aborted just after grant');
        expect(entered).toBe(false);
        const next = await broker.acquire(createRequest({ resources: CAPACITY }));
        expect(next.release()).toBe(true);
    });

    it('retains the exact paid vector after a marked failure even if cancelOwner is called', async () => {
        const { markUnprovenNativeTermination } = await import('@electron/utils/nativeTerminationProof');
        const broker = new JobBroker(CAPACITY);
        const error = markUnprovenNativeTermination(new Error('native timeout'), 'native descendant still alive');
        await expect(
            broker.run(
                createRequest({
                    ownerId: 'unproven-owner',
                    resources: CAPACITY,
                }),
                async ({ onTerminationProof }) => {
                    onTerminationProof(new Promise<boolean>(() => {}));
                    throw error;
                },
            ),
        ).rejects.toBe(error);
        const ownerQueued = broker.acquire(createRequest({ ownerId: 'unproven-owner' }));
        const controller = new AbortController();
        let competitorGranted = false;
        const competitor = broker
            .acquire(
                createRequest({
                    ownerId: 'competitor',
                    signal: controller.signal,
                }),
            )
            .then((lease) => {
                competitorGranted = true;
                return lease;
            });

        broker.cancelOwner('unproven-owner', 'owner canceled after unproven termination');
        await expect(ownerQueued).rejects.toThrow('owner canceled after unproven termination');
        await Promise.resolve();
        expect(competitorGranted).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 1,
            used: CAPACITY,
            usedBulk: CAPACITY,
        });
        controller.abort(new Error('remove test competitor'));
        await expect(competitor).rejects.toThrow('remove test competitor');
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 0,
            used: CAPACITY,
        });
    });

    it('releases a retained lease when delayed termination proof resolves true and keeps it on false', async () => {
        const { markUnprovenNativeTermination } = await import('@electron/utils/nativeTerminationProof');
        const broker = new JobBroker(CAPACITY);

        const positiveProof = Promise.withResolvers<boolean>();
        const timeoutError = markUnprovenNativeTermination(new Error('watchdog expired'), 'still exiting');
        await expect(
            broker.run(
                createRequest({
                    ownerId: 'delayed-proof-owner',
                    resources: CAPACITY,
                }),
                async ({ onTerminationProof }) => {
                    onTerminationProof(positiveProof.promise);
                    throw timeoutError;
                },
            ),
        ).rejects.toBe(timeoutError);

        let competitorGranted = false;
        const competitor = broker.acquire(createRequest({ ownerId: 'competitor' })).then((lease) => {
            competitorGranted = true;
            return lease;
        });
        await Promise.resolve();
        expect(competitorGranted).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 1,
            used: CAPACITY,
        });

        positiveProof.resolve(true);
        const competitorLease = await competitor;
        expect(competitorGranted).toBe(true);
        expect(competitorLease.release()).toBe(true);
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });

        const negativeProof = Promise.withResolvers<boolean>();
        await expect(
            broker.run(
                createRequest({
                    ownerId: 'unproven-survivor',
                    resources: CAPACITY,
                }),
                async ({ onTerminationProof }) => {
                    onTerminationProof(negativeProof.promise);
                    throw timeoutError;
                },
            ),
        ).rejects.toBe(timeoutError);

        negativeProof.resolve(false);
        await Promise.resolve();
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 0,
            used: CAPACITY,
        });
    });

    it('isolates throwing memory reclaimers and lets later reclaimers free memory', async () => {
        const broker = new JobBroker(CAPACITY);
        const blocker = await broker.acquire(
            createRequest({
                ownerId: 'memory-holder',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 150,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );

        broker.registerMemoryReclaimer(() => {
            throw new Error('reclaimer boom');
        });
        broker.registerMemoryReclaimer(() => {
            throw Object.create(null);
        });
        broker.registerMemoryReclaimer(() => {
            blocker.release();
        });

        const waiting = await broker.acquire(
            createRequest({
                ownerId: 'queued-requester',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 150,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 0,
        });
        waiting.release();
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('does not let a parked memory-only lease trigger native leaf escape and reclaims it instead', async () => {
        const broker = new JobBroker(CAPACITY);
        const parked = await broker.acquire(
            createRequest({
                ownerId: 'parked-ocr-worker',
                kind: 'ocr-engine-pass',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: CAPACITY.estimatedResidentBytes,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            }),
        );
        expect(
            parked.shrink({
                cpuTokens: 0,
                estimatedResidentBytes: CAPACITY.estimatedResidentBytes,
                nativeProcesses: 0,
                ioWeight: 0,
            }),
        ).toBe(true);

        let reclaimedCount = 0;
        broker.registerMemoryReclaimer(() => {
            reclaimedCount += 1;
            parked.release();
        });

        const leaf = await broker.acquire(
            createRequest({
                ownerId: 'leaf-owner',
                admissionClass: 'leaf',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(reclaimedCount).toBe(1);
        expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(128);
        leaf.release();
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('admits pdf-conformance and pdf-opening-geometry on a 2-core 4 GiB host while preserving headroom', async () => {
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low'));
        expect(capacity).toEqual({
            cpuTokens: 1,
            estimatedResidentBytes: 2 * GIB,
            nativeProcesses: 1,
            ioWeight: 4,
        });
        const broker = new JobBroker(capacity, {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes: 2 * GIB,
                freeBytes: 512 * 1024 * 1024,
            }),
        });

        const conformanceLease = await broker.acquire({
            ownerId: 'pdf-conformance',
            kind: 'pdf-conformance',
            priority: 'background',
            memoryAdmissionTimeoutMs: null,
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        expect(broker.getSnapshot().active).toBe(1);
        conformanceLease.release();

        const geometryLease = await broker.acquire({
            ownerId: 'pdf-open:1',
            kind: 'pdf-opening-geometry',
            priority: 'foreground',
            perOwnerLimit: 1,
            memoryAdmissionTimeoutMs: null,
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 256 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 2,
            },
        });
        expect(broker.getSnapshot().active).toBe(1);
        geometryLease.release();
    });

    it('uses platform-accurate reclaimable memory on macOS, Linux, and Windows instead of raw free memory', async () => {
        // Healthy 36 GiB Mac: only ~3% raw free, ~61% available via fileBacked + purgeable.
        const macSnapshot = decodeSystemMemoryInfo({
            total: 36 * 1024 * 1024,
            free: 1 * 1024 * 1024,
            fileBacked: 20 * 1024 * 1024,
            purgeable: 1 * 1024 * 1024,
        });
        expect(macSnapshot).toEqual({
            totalBytes: 36 * GIB,
            availableBytes: 22 * GIB,
            freeBytes: 1 * GIB,
        });

        const linuxSnapshot = decodeSystemMemoryInfo({
            total: 16 * 1024 * 1024,
            free: 512 * 1024,
            available: 10 * 1024 * 1024,
        });
        expect(linuxSnapshot).toEqual({
            totalBytes: 16 * GIB,
            availableBytes: 10 * GIB,
            freeBytes: 512 * 1024 * 1024,
        });

        const windowsSnapshot = decodeSystemMemoryInfo({
            total: 8 * 1024 * 1024,
            free: 4 * 1024 * 1024,
        });
        expect(windowsSnapshot).toEqual({
            totalBytes: 8 * GIB,
            availableBytes: 4 * GIB,
            freeBytes: 4 * GIB,
        });

        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(16, 36 * GIB, 'high')), {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => macSnapshot,
        });
        const leases = await Promise.all(
            Array.from({ length: 8 }, (_, index) =>
                broker.acquire(
                    createRequest({
                        ownerId: `mac-worker-${index}`,
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 512 * 1024 * 1024,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    }),
                ),
            ),
        );
        expect(broker.getSnapshot().active).toBe(8);
        leases.forEach((lease) => lease.release());
    });

    it('admits a single 512 MiB job on an idle 4 GiB host at 900 MiB available so Save As preflight never stalls', async () => {
        const MIB = 1024 * 1024;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes: 900 * MIB,
                freeBytes: 256 * MIB,
            }),
        });

        const conformance = await broker.acquire(
            createRequest({
                ownerId: 'pdf-conformance',
                kind: 'pdf-conformance',
                priority: 'background',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(broker.getSnapshot().active).toBe(1);
        conformance.release();
    });

    it('does not double-count a parked warm OCR worker against OS available memory or evict it unnecessarily', async () => {
        const MIB = 1024 * 1024;
        let availableBytes = 1_500 * MIB;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 512 * MIB,
            }),
        });

        const ocrWorker = await broker.acquire(
            createRequest({
                ownerId: 'ocr-worker',
                kind: 'ocr-engine-pass',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 400 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            }),
        );
        // Worker allocates 400 MiB (OS available drops to 1,100 MiB) and parks idle.
        availableBytes = 1_100 * MIB;
        expect(
            ocrWorker.shrink({
                cpuTokens: 0,
                estimatedResidentBytes: 400 * MIB,
                nativeProcesses: 0,
                ioWeight: 0,
            }),
        ).toBe(true);

        let reclaimed = 0;
        broker.registerMemoryReclaimer(() => {
            reclaimed += 1;
            ocrWorker.release();
        });

        // 512 MiB fits within 1,100 MiB - 512 MiB reserve = 588 MiB without evicting the parked worker.
        const conformance = await broker.acquire(
            createRequest({
                ownerId: 'pdf-conformance',
                kind: 'pdf-conformance',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(reclaimed).toBe(0);
        expect(broker.isActive(ocrWorker)).toBe(true);
        conformance.release();
        ocrWorker.release();
    });

    describe('bounded memory-blocked admission deadline', () => {
        const MIB = 1024 * 1024;

        afterEach(() => {
            vi.useRealTimers();
        });

        it('rejects a memory-blocked request at 20s with a distinct typed low-memory admission error while keeping safety margins intact', async () => {
            vi.useFakeTimers();
            const availableBytes = 200 * MIB;
            const broker = new JobBroker(
                {
                    cpuTokens: 2,
                    estimatedResidentBytes: 2 * GIB,
                    nativeProcesses: 2,
                    ioWeight: 4,
                },
                {
                    maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                    interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                    readSystemMemoryInfo: () => ({
                        totalBytes: 4 * GIB,
                        availableBytes,
                        freeBytes: availableBytes,
                    }),
                },
            );

            const req = createRequest({
                ownerId: 'djvu-meta',
                kind: 'djvu-engine',
                admissionClass: 'interactive',
                memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 256 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            });
            const pending = broker.acquire(req);
            const outcome = pending.then(
                () => 'granted',
                (error: unknown) => error,
            );

            await vi.advanceTimersByTimeAsync(JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS - 1);
            expect(broker.isQueued(req)).toBe(true);

            await vi.advanceTimersByTimeAsync(1);
            const error = await outcome;
            expect(isJobBrokerLowMemoryAdmissionError(error)).toBe(true);
            expect(error).toBeInstanceOf(JobBrokerLowMemoryAdmissionError);
            expect(error).toMatchObject({
                code: 'JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT',
                kind: 'djvu-engine',
                timeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                requiredBytes: 256 * MIB,
                availableBytes,
            });
            expect(broker.isQueued(req)).toBe(false);
        });

        it('cancels the admission deadline on abort or grant and does not trip on non-memory CPU waits', async () => {
            vi.useFakeTimers();
            let availableBytes = 200 * MIB;
            const broker = new JobBroker(
                {
                    cpuTokens: 1,
                    estimatedResidentBytes: 2 * GIB,
                    nativeProcesses: 1,
                    ioWeight: 4,
                },
                {
                    readSystemMemoryInfo: () => ({
                        totalBytes: 4 * GIB,
                        availableBytes,
                        freeBytes: availableBytes,
                    }),
                },
            );

            // 1) Aborting before 20s rejects with AbortError, not low-memory error.
            const abortController = new AbortController();
            const aborted = broker.acquire(
                createRequest({
                    ownerId: 'aborted-owner',
                    kind: 'djvu-engine',
                    memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                    signal: abortController.signal,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1 },
                }),
            );
            await vi.advanceTimersByTimeAsync(5_000);
            abortController.abort(new DOMException('User canceled', 'AbortError'));
            await expect(aborted).rejects.toMatchObject({ name: 'AbortError' });

            // 2) Recovering memory before 20s grants cleanly and clears the timer.
            const grantedPromise = broker.acquire(
                createRequest({
                    ownerId: 'recover-owner',
                    kind: 'djvu-engine',
                    memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1 },
                }),
            );
            await vi.advanceTimersByTimeAsync(5_000);
            availableBytes = 1500 * MIB;
            await vi.advanceTimersByTimeAsync(1_000);
            const grantedLease = await grantedPromise;

            // 3) Waiting >20s ONLY for a CPU slot (ample memory) does NOT trigger low-memory admission timeout.
            const cpuBlocked = broker.acquire(
                createRequest({
                    ownerId: 'cpu-only-owner',
                    kind: 'djvu-engine',
                    memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
                }),
            );
            await vi.advanceTimersByTimeAsync(JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS + 5_000);
            expect(broker.getSnapshot().queued).toBe(1);

            grantedLease.release();
            const cpuLease = await cpuBlocked;
            cpuLease.release();
        });

        it('re-evaluates fresh OS memory at deadline expiry and grants instead of rejecting when RAM has recovered', async () => {
            vi.useFakeTimers();
            let availableBytes = 200 * MIB;
            const broker = new JobBroker(
                {
                    cpuTokens: 2,
                    estimatedResidentBytes: 2 * GIB,
                    nativeProcesses: 2,
                    ioWeight: 4,
                },
                {
                    maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                    interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                    // Disable periodic pressure polling so RAM recovery is observed for the first time on deadline expiry.
                    memoryPressurePollIntervalMs: 0,
                    readSystemMemoryInfo: () => ({
                        totalBytes: 4 * GIB,
                        availableBytes,
                        freeBytes: availableBytes,
                    }),
                },
            );

            const req = createRequest({
                ownerId: 'djvu-recover-at-deadline',
                kind: 'djvu-engine',
                admissionClass: 'interactive',
                memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 256 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            });
            const pending = broker.acquire(req);
            await vi.advanceTimersByTimeAsync(JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS - 1);
            expect(broker.isQueued(req)).toBe(true);

            // OS RAM recovers just before expiry.
            availableBytes = 1_500 * MIB;
            await vi.advanceTimersByTimeAsync(1);

            const lease = await pending;
            expect(broker.isActive(lease)).toBe(true);
            lease.release();
        });

        it('treats null as explicit unbounded wait, enforces positive finite timeouts, and rejects invalid timeout values', async () => {
            vi.useFakeTimers();
            let availableBytes = 200 * MIB;
            const broker = new JobBroker(
                {
                    cpuTokens: 2,
                    estimatedResidentBytes: 2 * GIB,
                    nativeProcesses: 2,
                    ioWeight: 4,
                },
                {
                    maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                    interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                    readSystemMemoryInfo: () => ({
                        totalBytes: 4 * GIB,
                        availableBytes,
                        freeBytes: availableBytes,
                    }),
                },
            );

            for (const invalidTimeout of [0, -1, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
                await expect(
                    broker.acquire(
                        createRequest({
                            ownerId: 'invalid-timeout-owner',
                            kind: 'djvu-engine',
                            memoryAdmissionTimeoutMs: invalidTimeout,
                            resources: { cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1 },
                        }),
                    ),
                ).rejects.toThrow(TypeError);
            }

            const unboundedRequest = createRequest({
                ownerId: 'batch-owner',
                kind: 'djvu-batch',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1 },
            });
            const boundedRequest = createRequest({
                ownerId: 'interactive-owner',
                kind: 'djvu-interactive',
                memoryAdmissionTimeoutMs: 5_000,
                resources: { cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1 },
            });

            const unboundedPending = broker.acquire(unboundedRequest);
            const boundedOutcome = broker.acquire(boundedRequest).then(
                () => 'granted',
                (error: unknown) => error,
            );

            await vi.advanceTimersByTimeAsync(5_000);
            expect(isJobBrokerLowMemoryAdmissionError(await boundedOutcome)).toBe(true);
            expect(broker.isQueued(boundedRequest)).toBe(false);
            expect(broker.isQueued(unboundedRequest)).toBe(true);

            // Unbounded (`null`) continues waiting well past the standard interactive timeout.
            await vi.advanceTimersByTimeAsync(JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS * 2);
            expect(broker.isQueued(unboundedRequest)).toBe(true);

            availableBytes = 1_500 * MIB;
            await vi.advanceTimersByTimeAsync(1_000);
            const unboundedLease = await unboundedPending;
            expect(broker.isActive(unboundedLease)).toBe(true);
            unboundedLease.release();
        });
    });
});
