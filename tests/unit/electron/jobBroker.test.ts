import {describe, expect, it, vi} from 'vitest';
import {
    JobBroker,
    chainJobBrokerRunContext,
    getActiveJobBrokerLease,
    mapJobBrokerRunTerminationProof,
    type IJobBrokerRequest,
    type IJobBrokerRunContext,
    MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
    MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES,
    type IJobBrokerLease,
    type IJobResourceVector,
    resolveMainJobBrokerCapacity,
} from '@electron/resources/jobBroker';
import {decodeSystemMemoryInfo} from '@electron/resources/systemMemoryInfo';
import type {IHostResourceProfileSnapshot, THostResourceTier} from '@contracts/hostResourceProfile';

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
    it.each([1, 2, 4, 6, 8])('admits the largest supported single job on a %i-CPU host', async (cpuCount) => {
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(cpuCount, 8 * GIB, 'low'));
        const broker = new JobBroker(capacity);
        const lease = await broker.acquire(createRequest({resources: {...MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES}}));

        expect(capacity.cpuTokens).toBeGreaterThanOrEqual(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.cpuTokens);
        expect(capacity.estimatedResidentBytes).toBeGreaterThanOrEqual(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes);
        expect(capacity.nativeProcesses).toBeGreaterThanOrEqual(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.nativeProcesses);
        expect(capacity.ioWeight).toBeGreaterThanOrEqual(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.ioWeight);
        expect(lease.release()).toBe(true);
    });

    it('preserves medium and high capacity formulas while applying tier floors', () => {
        expect(resolveMainJobBrokerCapacity(createResourceProfile(3, 16 * GIB, 'medium'))).toEqual({
            cpuTokens: 2,
            estimatedResidentBytes: 13.6 * GIB,
            nativeProcesses: 2,
            ioWeight: 4,
        });
        expect(resolveMainJobBrokerCapacity(createResourceProfile(8, 16 * GIB, 'high'))).toEqual({
            cpuTokens: 6,
            estimatedResidentBytes: 13.6 * GIB,
            nativeProcesses: 4,
            ioWeight: 4,
        });
    });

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
        const page = await broker.acquire(createRequest({resources: capacity}));
        const queuedPage = broker.acquire(createRequest({ownerId: 'second-page'}));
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
            host: '8 GiB, 4 cores',
            cpus: 4,
            ramGiB: 8,
            tier: 'low',
            expected: {
                cpuTokens: 3,
                estimatedResidentBytes: 6 * GIB,
                nativeProcesses: 2,
                ioWeight: 4,
            },
        },
        {
            host: '16 GiB, 8 cores',
            cpus: 8,
            ramGiB: 16,
            tier: 'high',
            expected: {
                cpuTokens: 6,
                estimatedResidentBytes: 13.6 * GIB,
                nativeProcesses: 4,
                ioWeight: 4,
            },
        },
        {
            host: '32 GiB, 16 cores',
            cpus: 16,
            ramGiB: 32,
            tier: 'high',
            expected: {
                cpuTokens: 12,
                estimatedResidentBytes: 28 * GIB,
                nativeProcesses: 8,
                ioWeight: 8,
            },
        },
        {
            host: '64 GiB, 32 cores',
            cpus: 32,
            ramGiB: 64,
            tier: 'high',
            expected: {
                cpuTokens: 24,
                estimatedResidentBytes: 60 * GIB,
                nativeProcesses: 16,
                ioWeight: 16,
            },
        },
        {
            host: '128 GiB, 64 cores',
            cpus: 64,
            ramGiB: 128,
            tier: 'high',
            expected: {
                cpuTokens: 48,
                estimatedResidentBytes: 124 * GIB,
                nativeProcesses: 32,
                ioWeight: 32,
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
    }>)('scales the main budget on a $host host', ({cpus, ramGiB, tier, expected}) => {
        expect(resolveMainJobBrokerCapacity(createResourceProfile(cpus, ramGiB * GIB, tier))).toEqual(expected);
    });

    it('keeps half of a 4 GiB host for the system and the app', () => {
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(8, 4 * GIB, 'high'));

        expect(capacity.estimatedResidentBytes).toBe(2 * GIB);
        expect(capacity.nativeProcesses).toBe(4);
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
        const bulk = broker.acquire(createRequest({ownerId: 'bulk'}));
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
            ...(signal ? {signal} : {}),
        });
    }

    async function flushMicrotasks() {
        for (let step = 0; step < 10; step += 1) {
            await Promise.resolve();
        }
    }

    // Sol's probe: each leaf's child is never proven gone, so each stays charged.
    async function runLeavesWithUnprovenChildren(broker: JobBroker, attempts: number) {
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
        const proofs: Array<PromiseWithResolvers<boolean>> = [];
        const queued: AbortController[] = [];
        for (let attempt = 0; attempt < attempts; attempt += 1) {
            const controller = new AbortController();
            const proof = Promise.withResolvers<boolean>();
            let admitted = false;
            const run = broker
                .run(createLeafRequest(controller.signal), async ({onTerminationProof}) => {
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

        const {proofs, queued} = await runLeavesWithUnprovenChildren(broker, 12);
        proofs.forEach((proof) => proof.resolve(false));
        await flushMicrotasks();

        expect(proofs).toHaveLength(CAPACITY.nativeProcesses);
        expect(broker.getSnapshot()).toMatchObject({
            active: CAPACITY.nativeProcesses,
            queued: 1,
            used: {nativeProcesses: CAPACITY.nativeProcesses},
        });
        queued.forEach((controller) => controller.abort());
    });

    it('lets retained leaves overrun the process budget by one slot at most inside an outer lease', async () => {
        const broker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 100,
            nativeProcesses: 1,
            ioWeight: 1,
        });
        const outer = await broker.acquire(
            createRequest({
                ownerId: 'outer',
                resources: broker.getSnapshot().capacity,
            }),
        );

        const {proofs, queued} = await runLeavesWithUnprovenChildren(broker, 12);

        // The first leaf escapes the full budget; with it retained, the next waits.
        expect(proofs).toHaveLength(1);
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 1,
            used: {nativeProcesses: 2},
        });
        // Once that child is proven gone, the waiting leaf escapes in turn.
        proofs[0]!.resolve(true);
        await flushMicrotasks();
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 0,
        });
        queued.forEach((controller) => controller.abort());
        outer.release();
    });

    it('releases a lease granted as its signal aborts with an unproven reason, before its work starts', async () => {
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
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
            used: {nativeProcesses: 0},
        });
    });

    it('keeps only the lease whose own child is unproven when a shared job signal stops a sibling', async () => {
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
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
                    jobAbort.signal.addEventListener('abort', () => reject(jobAbort.signal.reason), {once: true});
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
            async ({onTerminationProof}) => {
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

    it('admits an aged full-I/O job behind a continuous stream of one-I/O leaves', async () => {
        let now = 0;
        const broker = new JobBroker(
            {
                cpuTokens: 8,
                estimatedResidentBytes: 1_000,
                nativeProcesses: 2,
                ioWeight: 4,
            },
            {now: () => now},
        );
        const running: IJobBrokerLease[] = [];
        const admit = (request: Promise<IJobBrokerLease>) => {
            void request.then((lease) => running.push(lease));
        };
        admit(broker.acquire(createLeafRequest()));
        admit(broker.acquire(createLeafRequest()));
        await flushMicrotasks();
        let saveLease: IJobBrokerLease | undefined;
        void broker
            .acquire(
                createRequest({
                    ownerId: 'save',
                    kind: 'save',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 1,
                        nativeProcesses: 0,
                        ioWeight: 4,
                    },
                }),
            )
            .then((lease) => {
                saveLease = lease;
            });

        let replacements = 0;
        while (saveLease === undefined && replacements < 50) {
            // Each finished leaf is replaced by a new one a second later.
            now += 1_000;
            running.shift()?.release();
            admit(broker.acquire(createLeafRequest()));
            replacements += 1;
            await flushMicrotasks();
        }

        // Aged after five replacements; the two leaves then running drain first.
        expect(saveLease).toBeDefined();
        expect(replacements).toBeLessThanOrEqual(7);
        // Beside it, at most the one leaf that may escape a running lease.
        expect(broker.getSnapshot().used.ioWeight).toBeLessThanOrEqual(4 + 1);
        saveLease!.release();
        await flushMicrotasks();
        running.splice(0).forEach((lease) => lease.release());
        await flushMicrotasks();
        running.splice(0).forEach((lease) => lease.release());
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('lets an escaping leaf ask for one process at most and charge the budget plus one', async () => {
        const broker = new JobBroker(CAPACITY);
        const outer = await broker.acquire(
            createRequest({
                ownerId: 'outer',
                resources: CAPACITY,
            }),
        );
        let wideGranted = false;
        const wide = broker
            .acquire(
                createRequest({
                    ownerId: 'wide-leaf',
                    kind: 'native-command',
                    admissionClass: 'leaf',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 1,
                        nativeProcesses: 2,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                wideGranted = true;
                return lease;
            });
        await flushMicrotasks();
        // Sol's probe: a two-process leaf would have raised the charge to 4.
        expect(wideGranted).toBe(false);
        expect(broker.getSnapshot().used.nativeProcesses).toBe(2);

        const narrow = await broker.acquire(createLeafRequest());
        expect(broker.getSnapshot().used.nativeProcesses).toBe(3);
        narrow.release();
        outer.release();
        (await wide).release();
    });

    it.each(['abort', 'cancelOwner'] as const)('runs work a blocked head held back once that head leaves by %s', async (leave) => {
        let now = 0;
        const broker = new JobBroker(CAPACITY, {now: () => now});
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

    it('admits an aged full-I/O save behind a continuous stream of one-I/O interactive jobs', async () => {
        let now = 0;
        const broker = new JobBroker(
            {
                cpuTokens: 8,
                estimatedResidentBytes: 1_000,
                nativeProcesses: 8,
                ioWeight: 4,
            },
            {
                now: () => now,
                maxInteractiveJobResources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 10,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
                interactiveReserve: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 20,
                    nativeProcesses: 2,
                    ioWeight: 2,
                },
            },
        );
        const interactiveRequest = () =>
            createRequest({
                ownerId: 'visible-pages',
                kind: 'render',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 1,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            });
        const running: IJobBrokerLease[] = [];
        const admit = (request: Promise<IJobBrokerLease>) => {
            void request.then((lease) => running.push(lease));
        };
        for (let index = 0; index < 4; index += 1) {
            admit(broker.acquire(interactiveRequest()));
        }
        await flushMicrotasks();
        expect(running).toHaveLength(4);
        let saveLease: IJobBrokerLease | undefined;
        void broker
            .acquire(
                createRequest({
                    ownerId: 'save',
                    kind: 'save',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 1,
                        nativeProcesses: 1,
                        ioWeight: 4,
                    },
                }),
            )
            .then((lease) => {
                saveLease = lease;
            });

        let replacements = 0;
        while (saveLease === undefined && replacements < 30) {
            now += 1_000;
            running.shift()?.release();
            admit(broker.acquire(interactiveRequest()));
            replacements += 1;
            await flushMicrotasks();
        }

        // Its priority catches up after ten seconds; the jobs then running drain.
        expect(saveLease).toBeDefined();
        expect(replacements).toBeLessThanOrEqual(14);
        saveLease!.release();
        await flushMicrotasks();
        running.splice(0).forEach((lease) => lease.release());
        await flushMicrotasks();
        running.splice(0).forEach((lease) => lease.release());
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

    it('delivers termination proofs to the owning broker even if a chained local observer throws', async () => {
        const broker = new JobBroker(CAPACITY);
        const proofGate = Promise.withResolvers<boolean>();

        await broker.run(createRequest(), async (brokerRun) => {
            const chained = chainJobBrokerRunContext(brokerRun, () => {
                throw new Error('local observer failed');
            });
            expect(() => chained.onTerminationProof(proofGate.promise)).toThrow('local observer failed');
        });

        expect(broker.getSnapshot().active).toBe(1);
        proofGate.resolve(true);
        await flushMicrotasks();
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('preserves broker and lease across chained and mapped run contexts while forwarding proofs', async () => {
        const broker = new JobBroker(CAPACITY);
        const localProofs: Array<Promise<boolean>> = [];
        const proofGate = Promise.withResolvers<boolean>();

        await broker.run(createRequest(), async (brokerRun) => {
            const chained = chainJobBrokerRunContext(brokerRun, (proof) => {
                localProofs.push(proof);
            });
            expect(chained.broker).toBe(broker);
            expect(chained.lease).toBe(brokerRun.lease);
            expect(getActiveJobBrokerLease(chained)).toBe(brokerRun.lease);

            const mapped = mapJobBrokerRunTerminationProof(chained, (outerSink) => (proof) => {
                outerSink(proof.then(() => false));
            });
            expect(mapped.broker).toBe(broker);
            expect(mapped.lease).toBe(brokerRun.lease);
            expect(getActiveJobBrokerLease(mapped)).toBe(brokerRun.lease);

            mapped.onTerminationProof(proofGate.promise);
        });

        expect(localProofs).toHaveLength(1);
        expect(broker.getSnapshot().active).toBe(1);
        proofGate.resolve(true);
        await expect(localProofs[0]).resolves.toBe(false);
        await flushMicrotasks();
        // Mapped proof resolved false (unproven), so the lease stays retained.
        expect(broker.getSnapshot().active).toBe(1);
    });

    it('keeps nested native-process leases admissible on the low tier', async () => {
        const twoCoreBroker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')));
        const zeroOuter = await twoCoreBroker.acquire({
            ownerId: 'djvu-job',
            kind: 'djvu-output',
            priority: 'user',
            resources: {
                cpuTokens: 0,
                estimatedResidentBytes: 0,
                nativeProcesses: 0,
                ioWeight: 0,
            },
        });
        const innerOnTwoCore = await twoCoreBroker.acquire({
            ownerId: 'djvu-job',
            kind: 'djvu-conversion',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 1,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        innerOnTwoCore.release();
        zeroOuter.release();

        const fourCoreBroker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(4, 8 * GIB, 'low')));
        const outer = await fourCoreBroker.acquire({
            ownerId: 'djvu-job',
            kind: 'djvu-output',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 1,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        const inner = await fourCoreBroker.acquire({
            ownerId: 'djvu-job',
            kind: 'djvu-conversion',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 1,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        inner.release();
        outer.release();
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
        const first = await broker.acquire(createRequest({resources: CAPACITY}));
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
        [4, 'low'],
        [8, 'medium'],
        [11, 'high'],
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

    it('uses cached resource totals while releasing a burst of queued work', async () => {
        const broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 400,
            nativeProcesses: 4,
            ioWeight: 4,
        });
        const blocker = await broker.acquire(
            createRequest({
                resources: {
                    cpuTokens: 4,
                    estimatedResidentBytes: 400,
                    nativeProcesses: 4,
                    ioWeight: 4,
                },
            }),
        );
        const queued = Array.from({length: 4}, (_, index) => broker.acquire(createRequest({ownerId: `queued-owner-${String(index)}`})));
        const reduce = vi.spyOn(Array.prototype, 'reduce');

        blocker.release();

        expect(broker.getSnapshot().active).toBe(4);
        expect(reduce).not.toHaveBeenCalled();
        const leases = await Promise.all(queued);
        leases.forEach((lease) => lease.release());
        reduce.mockRestore();
    });

    it('enforces per-owner feature caps while allowing another renderer through', async () => {
        const broker = new JobBroker(CAPACITY);
        const first = await broker.acquire(createRequest({perOwnerLimit: 1}));
        let sameOwnerGranted = false;
        const sameOwner = broker.acquire(createRequest({perOwnerLimit: 1})).then((lease) => {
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
        const active = await broker.acquire(createRequest({ownerId: 'closing-owner'}));
        const ownerQueued = broker.acquire(createRequest({ownerId: 'closing-owner'}));
        let competitorGranted = false;
        const competitorQueued = broker.acquire(createRequest({ownerId: 'next-owner'})).then((lease) => {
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

    it('keeps a long-held lease accounted until its holder releases it', async () => {
        const HOUR_MS = 60 * 60 * 1_000;
        let now = 0;
        const broker = new JobBroker(
            {
                ...CAPACITY,
                cpuTokens: 1,
            },
            {now: () => now},
        );
        const longRun = await broker.acquire(createRequest({ownerId: 'long-run'}));
        let queuedGranted = false;
        const queued = broker.acquire(createRequest({ownerId: 'next-owner'})).then((lease) => {
            queuedGranted = true;
            return lease;
        });

        now = 2 * HOUR_MS;
        const dispatchTrigger = broker.acquire(createRequest({ownerId: 'dispatch-trigger'}));
        await Promise.resolve();

        expect(queuedGranted).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 2,
            used: longRun.resources,
        });

        expect(longRun.release()).toBe(true);
        const next = await queued;
        expect(next.release()).toBe(true);
        const triggerLease = await dispatchTrigger;
        expect(triggerLease.release()).toBe(true);
    });

    it('enforces an admission-only owner cap without consuming nested-work resources', async () => {
        const broker = new JobBroker(CAPACITY);
        const admissionResources = {
            cpuTokens: 0,
            estimatedResidentBytes: 0,
            nativeProcesses: 0,
            ioWeight: 0,
        };
        const first = await broker.acquire(
            createRequest({
                kind: 'combine-pdf',
                perOwnerLimit: 1,
                resources: admissionResources,
            }),
        );
        let secondGranted = false;
        const secondPromise = broker
            .acquire(
                createRequest({
                    kind: 'combine-pdf',
                    perOwnerLimit: 1,
                    resources: admissionResources,
                }),
            )
            .then((lease) => {
                secondGranted = true;
                return lease;
            });

        await Promise.resolve();
        expect(secondGranted).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 1,
            used: admissionResources,
        });

        first.release();
        const second = await secondPromise;
        expect(secondGranted).toBe(true);
        second.release();
    });

    it('removes aborted queued requests', async () => {
        const broker = new JobBroker({
            ...CAPACITY,
            cpuTokens: 1,
        });
        const blocker = await broker.acquire(createRequest());
        const controller = new AbortController();
        const queued = broker.acquire(createRequest({signal: controller.signal}));

        controller.abort(new Error('navigation ended'));
        await expect(queued).rejects.toThrow('navigation ended');
        expect(broker.getSnapshot().queued).toBe(0);
        blocker.release();
    });

    it('ages background work so sustained newer foreground work cannot starve it', async () => {
        let now = 0;
        const broker = new JobBroker(
            {
                ...CAPACITY,
                cpuTokens: 1,
            },
            {
                agingIntervalMs: 100,
                now: () => now,
            },
        );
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

        now = 400;
        const foreground = broker
            .acquire(
                createRequest({
                    ownerId: 'foreground-owner',
                    priority: 'foreground',
                }),
            )
            .then((lease) => {
                order.push('foreground');
                return lease;
            });

        blocker.release();
        const backgroundLease = await background;
        expect(order).toEqual(['background']);
        backgroundLease.release();
        const foregroundLease = await foreground;
        foregroundLease.release();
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
        const firstQueued = broker.acquire(createRequest({ownerId: 'owner-1'}));
        const secondQueued = broker.acquire(createRequest({ownerId: 'owner-2'}));

        await expect(broker.acquire(createRequest({ownerId: 'owner-3'}))).rejects.toThrow('queue is full (2 jobs)');
        expect(broker.getSnapshot().queued).toBe(2);

        blocker.release();
        const firstLease = await firstQueued;
        firstLease.release();
        const secondLease = await secondQueued;
        secondLease.release();
    });

    it('bounds queued jobs per owner without blocking other owners', async () => {
        const broker = new JobBroker(
            {
                ...CAPACITY,
                cpuTokens: 1,
            },
            {
                maxQueuedJobs: 4,
                maxQueuedJobsPerOwner: 1,
            },
        );
        const blocker = await broker.acquire(createRequest());
        const queued = broker.acquire(createRequest({ownerId: 'owner-1'}));

        await expect(broker.acquire(createRequest({ownerId: 'owner-1'}))).rejects.toThrow('owner queue is full (1 jobs for owner-1)');
        const otherOwner = broker.acquire(createRequest({ownerId: 'owner-2'}));

        blocker.release();
        const queuedLease = await queued;
        queuedLease.release();
        const otherLease = await otherOwner;
        otherLease.release();
    });

    it('reserves the whole single-job vector on an unconfigured host', () => {
        expect(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES).toEqual({
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 4,
        });
        expect(resolveMainJobBrokerCapacity(createResourceProfile(1, 1, 'low'))).toMatchObject({
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
        });
    });

    it.each(['success', 'ordinary-failure'] as const)('holds the scoped vector until work settles: %s', async (outcome) => {
        const broker = new JobBroker(CAPACITY);
        const work = Promise.withResolvers<number>();
        const request = createRequest({resources: CAPACITY});
        const error = new Error('confirmed ordinary failure');
        const scoped = broker.run(request, () => work.promise);
        const observed = scoped.catch((failure: unknown) => failure);
        const competitor = broker.acquire(createRequest({ownerId: 'competitor'}));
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
        const blocker = await broker.acquire(createRequest({resources: CAPACITY}));
        const controller = new AbortController();
        let entered = false;
        const scoped = broker.run(createRequest({signal: controller.signal}), async () => {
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
        const next = await broker.acquire(createRequest({resources: CAPACITY}));
        expect(next.release()).toBe(true);
    });

    it('retains the exact paid vector after a marked failure even if cancelOwner is called', async () => {
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
        const broker = new JobBroker(CAPACITY);
        const error = markUnprovenNativeTermination(new Error('native timeout'), 'native descendant still alive');
        await expect(
            broker.run(
                createRequest({
                    ownerId: 'unproven-owner',
                    resources: CAPACITY,
                }),
                async ({onTerminationProof}) => {
                    onTerminationProof(new Promise<boolean>(() => {}));
                    throw error;
                },
            ),
        ).rejects.toBe(error);
        const ownerQueued = broker.acquire(createRequest({ownerId: 'unproven-owner'}));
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
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
        const broker = new JobBroker(CAPACITY);

        const positiveProof = Promise.withResolvers<boolean>();
        const timeoutError = markUnprovenNativeTermination(new Error('watchdog expired'), 'still exiting');
        await expect(
            broker.run(
                createRequest({
                    ownerId: 'delayed-proof-owner',
                    resources: CAPACITY,
                }),
                async ({onTerminationProof}) => {
                    onTerminationProof(positiveProof.promise);
                    throw timeoutError;
                },
            ),
        ).rejects.toBe(timeoutError);

        let competitorGranted = false;
        const competitor = broker.acquire(createRequest({ownerId: 'competitor'})).then((lease) => {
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
                async ({onTerminationProof}) => {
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

    it('retains a lease across normal return when a registered termination proof is still pending or false', async () => {
        const broker = new JobBroker(CAPACITY);

        const delayedProof = Promise.withResolvers<boolean>();
        await expect(
            broker.run(
                createRequest({
                    ownerId: 'fallback-after-delayed-proof',
                    resources: CAPACITY,
                }),
                async ({onTerminationProof}) => {
                    onTerminationProof(delayedProof.promise);
                    return 'fallback-ok';
                },
            ),
        ).resolves.toBe('fallback-ok');

        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            queued: 0,
            used: CAPACITY,
        });

        delayedProof.resolve(true);
        await Promise.resolve();
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });

        await expect(
            broker.run(
                createRequest({
                    ownerId: 'fallback-after-false-proof',
                    resources: CAPACITY,
                }),
                async ({onTerminationProof}) => {
                    onTerminationProof(Promise.resolve(false));
                    return 'fallback-unproven';
                },
            ),
        ).resolves.toBe('fallback-unproven');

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

    it('admits an escaping leaf even when bulk capacity and interactive reserve processes are both occupied', async () => {
        const broker = new JobBroker(
            {
                cpuTokens: 4,
                estimatedResidentBytes: 1_000,
                nativeProcesses: 2,
                ioWeight: 8,
            },
            {
                maxInteractiveJobResources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 100,
                    nativeProcesses: 2,
                    ioWeight: 1,
                },
                interactiveReserve: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 200,
                    nativeProcesses: 2,
                    ioWeight: 2,
                },
            },
        );

        const bulk = await broker.acquire(
            createRequest({
                ownerId: 'bulk-owner',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 100,
                    nativeProcesses: 2,
                    ioWeight: 1,
                },
            }),
        );
        const interactive = await broker.acquire(
            createRequest({
                ownerId: 'interactive-owner',
                admissionClass: 'interactive',
                priority: 'visible',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 100,
                    nativeProcesses: 2,
                    ioWeight: 1,
                },
            }),
        );

        const leaf = await broker.acquire(
            createRequest({
                ownerId: 'leaf-owner',
                admissionClass: 'leaf',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 100,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(broker.getSnapshot().used.nativeProcesses).toBe(5);
        leaf.release();
        interactive.release();
        bulk.release();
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
            Array.from({length: 8}, (_, index) =>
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

    it('fires memory reclaimers and wakes queued work via timer when live pressure eases without a lease release', async () => {
        vi.useFakeTimers();
        try {
            const MIB = 1024 * 1024;
            let availableBytes = 400 * MIB;
            const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => ({
                    totalBytes: 4 * GIB,
                    availableBytes,
                    freeBytes: 200 * MIB,
                }),
                memoryPressurePollIntervalMs: 250,
            });

            let reclaimCalls = 0;
            broker.registerMemoryReclaimer(() => {
                reclaimCalls += 1;
            });

            let granted = false;
            const queued = broker
                .acquire(
                    createRequest({
                        ownerId: 'bulk-pressure-job',
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 512 * MIB,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    }),
                )
                .then((lease) => {
                    granted = true;
                    return lease;
                });

            await flushMicrotasks();
            expect(granted).toBe(false);
            expect(reclaimCalls).toBe(1);
            expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 1});

            // External process frees RAM without any broker lease releasing.
            availableBytes = 1_536 * MIB;
            await vi.advanceTimersByTimeAsync(250);
            const lease = await queued;
            expect(granted).toBe(true);
            lease.release();
            expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 0});
        } finally {
            vi.useRealTimers();
        }
    });

    it('immediately grants queued work when a synchronous memory reclaimer frees live OS headroom', async () => {
        const MIB = 1024 * 1024;
        let availableBytes = 400 * MIB;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 100 * MIB,
            }),
            memoryPressurePollIntervalMs: 500,
        });

        let reclaimCalls = 0;
        broker.registerMemoryReclaimer(() => {
            reclaimCalls += 1;
            availableBytes = 1_536 * MIB;
        });

        const lease = await broker.acquire(
            createRequest({
                ownerId: 'reclaimed-job',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(reclaimCalls).toBe(1);
        lease.release();
    });

    it('guarantees forward progress for a fitting job behind an aged larger job blocked by external memory pressure', async () => {
        const MIB = 1024 * 1024;
        let now = 0;
        // 4 GiB host -> idle OOM floor 128 MiB -> idle live headroom = 472 MiB (< 512 MiB, >= 256 MiB).
        let availableBytes = 600 * MIB;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            now: () => now,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 256 * MIB,
            }),
            memoryPressurePollIntervalMs: 0,
        });

        let largeGranted = false;
        const largePromise = broker
            .acquire(
                createRequest({
                    ownerId: 'large-job',
                    priority: 'foreground',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 512 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                largeGranted = true;
                return lease;
            });

        await flushMicrotasks();
        expect(largeGranted).toBe(false);

        // Age the large job so it would normally block smaller work on CPU.
        now += 10_000;

        // A 256 MiB job fits in 388 MiB headroom and must make forward progress immediately.
        const fittingLease = await broker.acquire(
            createRequest({
                ownerId: 'fitting-job',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 256 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(largeGranted).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 1});

        // Once external headroom rises enough for the aged 512 MiB job, another 256 MiB job
        // must not starve it, and releasing the fitting job admits the large job first.
        availableBytes = 1_536 * MIB;
        let trailingGranted = false;
        const trailingPromise = broker
            .acquire(
                createRequest({
                    ownerId: 'trailing-job',
                    priority: 'user',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 256 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                trailingGranted = true;
                return lease;
            });

        fittingLease.release();
        const largeLease = await largePromise;
        expect(largeGranted).toBe(true);
        expect(trailingGranted).toBe(false);
        largeLease.release();
        const trailingLease = await trailingPromise;
        expect(trailingGranted).toBe(true);
        trailingLease.release();
    });

    it('keeps leaf escape bounded under live OOM pressure and wakes it when headroom returns', async () => {
        vi.useFakeTimers();
        try {
            const MIB = 1024 * 1024;
            // 4 GiB host -> live bulk reserve 512 MiB, live leaf/interactive reserve 256 MiB.
            let availableBytes = 300 * MIB;
            const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => ({
                    totalBytes: 4 * GIB,
                    availableBytes,
                    freeBytes: 100 * MIB,
                }),
                memoryPressurePollIntervalMs: 200,
            });

            // Start an outer lease while headroom is healthy.
            availableBytes = 2 * GIB;
            const outer = await broker.acquire(
                createRequest({
                    ownerId: 'outer',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 512 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            );

            // Drop available memory into OOM danger (only 44 MiB above the 256 MiB leaf floor).
            availableBytes = 300 * MIB;
            let reclaimCalls = 0;
            broker.registerMemoryReclaimer(() => {
                reclaimCalls += 1;
            });
            let leafGranted = false;
            const leafPromise = broker
                .acquire(
                    createRequest({
                        ownerId: 'native-command',
                        kind: 'native-command',
                        admissionClass: 'leaf',
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 128 * MIB,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    }),
                )
                .then((lease) => {
                    leafGranted = true;
                    return lease;
                });

            await flushMicrotasks();
            expect(leafGranted).toBe(false);
            expect(reclaimCalls).toBe(1);

            // Once 128 MiB fits above the 256 MiB leaf safety floor, the leaf escapes to prevent deadlock.
            availableBytes = 400 * MIB;
            await vi.advanceTimersByTimeAsync(200);
            const leafLease = await leafPromise;
            expect(leafGranted).toBe(true);
            leafLease.release();
            outer.release();
        } finally {
            vi.useRealTimers();
        }
    });

    it('sustains high-core 16 and 32 core parallel throughput under live memory admission', async () => {
        const MIB = 1024 * 1024;
        for (const [cpus, ramGiB, expectedProcesses] of [
            [16, 32, 8],
            [32, 64, 16],
        ] as const) {
            const capacity = resolveMainJobBrokerCapacity(createResourceProfile(cpus, ramGiB * GIB, 'high'));
            expect(capacity.nativeProcesses).toBe(expectedProcesses);
            const broker = new JobBroker(capacity, {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => ({
                    totalBytes: ramGiB * GIB,
                    availableBytes: Math.floor(ramGiB * 0.75) * GIB,
                    freeBytes: Math.floor(ramGiB * 0.25) * GIB,
                }),
            });

            const activeLeases = await Promise.all(
                Array.from({length: expectedProcesses}, (_, index) =>
                    broker.acquire(
                        createRequest({
                            ownerId: `worker-${index}`,
                            kind: 'ocr-page',
                            resources: {
                                cpuTokens: 1,
                                estimatedResidentBytes: 256 * MIB,
                                nativeProcesses: 1,
                                ioWeight: 1,
                            },
                        }),
                    ),
                ),
            );
            expect(broker.getSnapshot().active).toBe(expectedProcesses);

            const order: string[] = [];
            const queuedPromises = Array.from({length: expectedProcesses}, (_, index) =>
                broker
                    .acquire(
                        createRequest({
                            ownerId: `worker-${index % expectedProcesses}`,
                            kind: 'ocr-page',
                            priority: index % 2 === 0 ? 'foreground' : 'user',
                            resources: {
                                cpuTokens: 1,
                                estimatedResidentBytes: 256 * MIB,
                                nativeProcesses: 1,
                                ioWeight: 1,
                            },
                        }),
                    )
                    .then((lease) => {
                        order.push(index % 2 === 0 ? 'foreground' : 'user');
                        return lease;
                    }),
            );

            activeLeases.forEach((lease) => lease.release());
            const nextLeases = await Promise.all(queuedPromises);
            expect(broker.getSnapshot().active).toBe(expectedProcesses);
            expect(order.slice(0, expectedProcesses / 2).every((priority) => priority === 'foreground')).toBe(true);
            nextLeases.forEach((lease) => lease.release());
            expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 0});
        }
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

    it('does not stall a fitting interactive PDF open behind an aged CPU-blocked bulk job under live memory', async () => {
        const MIB = 1024 * 1024;
        let now = 0;
        const availableBytes = 1_152 * MIB;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            now: () => now,
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 512 * MIB,
            }),
            memoryPressurePollIntervalMs: 100,
        });

        // A retained 128 MiB native lease occupies the sole bulk CPU and process slot.
        const retainedProof = Promise.withResolvers<boolean>();
        await broker.run(
            createRequest({
                ownerId: 'retained-native',
                kind: 'native-command',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
            async ({onTerminationProof}) => {
                onTerminationProof(retainedProof.promise);
            },
        );

        let conformanceGranted = false;
        const conformancePromise = broker
            .acquire(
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
            )
            .then((lease) => {
                conformanceGranted = true;
                return lease;
            });

        // Age conformance past the fairness threshold while still blocked on bulk CPU.
        now += 15_000;

        // Interactive PDF working copy uses 0 CPU / 0 nativeProcesses and must run immediately.
        const workingCopy = await broker.acquire(
            createRequest({
                ownerId: 'pdf-open:1',
                kind: 'pdf-working-copy',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 64 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            }),
        );
        expect(conformanceGranted).toBe(false);
        workingCopy.release();
        retainedProof.resolve(true);
        const conformance = await conformancePromise;
        expect(conformanceGranted).toBe(true);
        conformance.release();
    });

    it('bounds same-turn pending allocations on leaf escape so concurrent grants cannot overcommit OS RAM', async () => {
        vi.useFakeTimers();
        try {
            const MIB = 1024 * 1024;
            let now = 0;
            const availableBytes = 1_100 * MIB;
            const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
                now: () => now,
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => ({
                    totalBytes: 4 * GIB,
                    availableBytes,
                    freeBytes: 512 * MIB,
                }),
                memoryPressurePollIntervalMs: 200,
                pendingAllocationSettleMs: 1_000,
            });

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
            const copy = await broker.acquire(
                createRequest({
                    ownerId: 'pdf-open:1',
                    kind: 'pdf-working-copy',
                    admissionClass: 'interactive',
                    priority: 'foreground',
                    resources: {
                        cpuTokens: 0,
                        estimatedResidentBytes: 64 * MIB,
                        nativeProcesses: 0,
                        ioWeight: 1,
                    },
                }),
            );

            // Same-turn 512 MiB leaf would push pending allocations to 1,088 MiB (> 1,100 - 256 = 844 MiB).
            let leafGranted = false;
            const leafPromise = broker
                .acquire(
                    createRequest({
                        ownerId: 'image-combine',
                        kind: 'native-command',
                        admissionClass: 'leaf',
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 512 * MIB,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    }),
                )
                .then((lease) => {
                    leafGranted = true;
                    return lease;
                });

            await flushMicrotasks();
            expect(leafGranted).toBe(false);

            // Once the settling window elapses without OS RAM dropping further, the leaf wakes up via timer.
            now += 1_000;
            await vi.advanceTimersByTimeAsync(200);
            const leaf = await leafPromise;
            expect(leafGranted).toBe(true);
            leaf.release();
            copy.release();
            conformance.release();
        } finally {
            vi.useRealTimers();
        }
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

    it('reconciles OS drop before parking OCR so a sibling pending allocation is not erased', async () => {
        const MIB = 1024 * 1024;
        let availableBytes = 1_424 * MIB;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(4, 4 * GIB, 'low')), {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 512 * MIB,
            }),
            memoryPressurePollIntervalMs: 0,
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
        const pdfJob = await broker.acquire(
            createRequest({
                ownerId: 'pdf-job',
                kind: 'pdf-conformance',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );

        // Only OCR allocates 400 MiB and parks; PDF job has not allocated yet.
        availableBytes = 1_024 * MIB;
        expect(
            ocrWorker.shrink({
                cpuTokens: 0,
                estimatedResidentBytes: 400 * MIB,
                nativeProcesses: 0,
                ioWeight: 0,
            }),
        ).toBe(true);

        // A 512 MiB leaf must still see PDF's 512 MiB pending allocation (512 + 512 > 1,024 - 256 = 768).
        let leafGranted = false;
        const leafAbort = new AbortController();
        const leafPromise = broker
            .acquire(
                createRequest({
                    ownerId: 'image-combine',
                    kind: 'native-command',
                    admissionClass: 'leaf',
                    signal: leafAbort.signal,
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 512 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                leafGranted = true;
                return lease;
            });

        await flushMicrotasks();
        expect(leafGranted).toBe(false);
        leafAbort.abort();
        await expect(leafPromise).rejects.toThrow();
        pdfJob.release();
        ocrWorker.release();
    });

    it('uses the idle OOM floor when only a warm parked OCR worker is present at 900 MiB available', async () => {
        const MIB = 1024 * 1024;
        let availableBytes = 1_100 * MIB;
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
                    estimatedResidentBytes: 200 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            }),
        );
        availableBytes = 900 * MIB;
        ocrWorker.shrink({
            cpuTokens: 0,
            estimatedResidentBytes: 200 * MIB,
            nativeProcesses: 0,
            ioWeight: 0,
        });

        let reclaimed = 0;
        broker.registerMemoryReclaimer(() => {
            reclaimed += 1;
            ocrWorker.release();
        });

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

    it('keeps live-memory polling armed when static fairness holds a grantable open behind a protected waiter', async () => {
        vi.useFakeTimers();
        try {
            const MIB = 1024 * 1024;
            let now = 0;
            let availableBytes = 1_400 * MIB;
            const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
                now: () => now,
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => ({
                    totalBytes: 4 * GIB,
                    availableBytes,
                    freeBytes: 512 * MIB,
                }),
                memoryPressurePollIntervalMs: 200,
            });

            const activeSave = await broker.acquire(
                createRequest({
                    ownerId: 'save-1',
                    kind: 'save',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 256 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 4,
                    },
                }),
            );
            const queuedSaveAbort = new AbortController();
            const queuedSave = broker
                .acquire(
                    createRequest({
                        ownerId: 'save-2',
                        kind: 'save',
                        priority: 'user',
                        signal: queuedSaveAbort.signal,
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 512 * MIB,
                            nativeProcesses: 1,
                            ioWeight: 4,
                        },
                    }),
                )
                .catch(() => undefined);

            // Age the queued save past the fairness threshold so static I/O fairness protects it.
            now += 15_000;

            let copyGranted = false;
            const copyPromise = broker
                .acquire(
                    createRequest({
                        ownerId: 'pdf-open:1',
                        kind: 'pdf-working-copy',
                        priority: 'foreground',
                        admissionClass: 'interactive',
                        resources: {
                            cpuTokens: 0,
                            estimatedResidentBytes: 64 * MIB,
                            nativeProcesses: 0,
                            ioWeight: 1,
                        },
                    }),
                )
                .then((lease) => {
                    copyGranted = true;
                    return lease;
                });

            await flushMicrotasks();
            expect(copyGranted).toBe(false);

            // External RAM drops to 600 MiB -> queued 512 MiB save can no longer fit even at the idle
            // floor (600 - 128 = 472 MiB), so the wakeup timer lets the 64 MiB interactive copy run ahead.
            availableBytes = 600 * MIB;
            await vi.advanceTimersByTimeAsync(200);
            const copy = await copyPromise;
            expect(copyGranted).toBe(true);
            copy.release();
            queuedSaveAbort.abort();
            await queuedSave;
            activeSave.release();
        } finally {
            vi.useRealTimers();
        }
    });

    it('admits a 128 MiB native command probe on an idle 4 GiB host at 380 MiB available', async () => {
        const MIB = 1024 * 1024;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes: 380 * MIB,
                freeBytes: 128 * MIB,
            }),
        });

        const probe = await broker.acquire(
            createRequest({
                ownerId: 'native-command',
                kind: 'native-command',
                admissionClass: 'leaf',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(broker.getSnapshot().active).toBe(1);
        probe.release();
    });

    it.each(['shrink', 'release'] as const)(
        'credits OS memory drop to the parking or releasing lease first even when granted after another pending job (%s)',
        async (transition) => {
            const MIB = 1024 * 1024;
            let availableBytes = 1_424 * MIB;
            const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(4, 4 * GIB, 'low')), {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => ({
                    totalBytes: 4 * GIB,
                    availableBytes,
                    freeBytes: 512 * MIB,
                }),
                memoryPressurePollIntervalMs: 0,
            });

            // Reversed order: PDF conformance granted BEFORE OCR worker.
            const pdfJob = await broker.acquire(
                createRequest({
                    ownerId: 'pdf-job',
                    kind: 'pdf-conformance',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 512 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            );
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

            // Only OCR allocates 400 MiB and then parks or releases; PDF's 512 MiB is still pending.
            availableBytes = 1_024 * MIB;
            if (transition === 'shrink') {
                expect(
                    ocrWorker.shrink({
                        cpuTokens: 0,
                        estimatedResidentBytes: 400 * MIB,
                        nativeProcesses: 0,
                        ioWeight: 0,
                    }),
                ).toBe(true);
            } else {
                expect(ocrWorker.release()).toBe(true);
            }

            // A 512 MiB leaf must still see PDF's full 512 MiB pending allocation (512 + 512 > 1,024 - 256 = 768).
            let leafGranted = false;
            const leafAbort = new AbortController();
            const leafPromise = broker
                .acquire(
                    createRequest({
                        ownerId: 'image-combine',
                        kind: 'native-command',
                        admissionClass: 'leaf',
                        signal: leafAbort.signal,
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 512 * MIB,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    }),
                )
                .then((lease) => {
                    leafGranted = true;
                    return lease;
                });

            await flushMicrotasks();
            expect(leafGranted).toBe(false);
            leafAbort.abort();
            await expect(leafPromise).rejects.toThrow();
            pdfJob.release();
            ocrWorker.release();
        },
    );

    it('prevents overlapping interactive PDF opens from starving an aged bulk job that fits at the idle floor', async () => {
        const MIB = 1024 * 1024;
        let now = 0;
        const availableBytes = 900 * MIB;
        const broker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            now: () => now,
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 256 * MIB,
            }),
            memoryPressurePollIntervalMs: 0,
        });

        const firstCopy = await broker.acquire(
            createRequest({
                ownerId: 'pdf-open:1',
                kind: 'pdf-working-copy',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 64 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            }),
        );

        let conformanceGranted = false;
        const conformancePromise = broker
            .acquire(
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
            )
            .then((lease) => {
                conformanceGranted = true;
                return lease;
            });

        // Age conformance to highest priority while firstCopy is active.
        now += 20_000;

        let secondCopyGranted = false;
        const secondCopyPromise = broker
            .acquire(
                createRequest({
                    ownerId: 'pdf-open:2',
                    kind: 'pdf-working-copy',
                    priority: 'foreground',
                    admissionClass: 'interactive',
                    resources: {
                        cpuTokens: 0,
                        estimatedResidentBytes: 64 * MIB,
                        nativeProcesses: 0,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                secondCopyGranted = true;
                return lease;
            });

        await flushMicrotasks();
        // secondCopy must NOT keep the broker non-idle and starve aged conformance.
        expect(secondCopyGranted).toBe(false);
        expect(conformanceGranted).toBe(false);

        firstCopy.release();
        const conformance = await conformancePromise;
        expect(conformanceGranted).toBe(true);
        conformance.release();
        const secondCopy = await secondCopyPromise;
        expect(secondCopyGranted).toBe(true);
        secondCopy.release();
    });

    it('lets memory-heavier interactive work burst CPU and process slots on 2c/4GiB while staying inside bulk static memory', async () => {
        const MIB = 1024 * 1024;
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low'));
        // Omit readSystemMemoryInfo here so static bulk memory ceiling checks are exercised in isolation.
        const broker = new JobBroker(capacity, {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        });

        const conversion = await broker.acquire(
            createRequest({
                ownerId: 'scan-cleanup:1:conversion',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 640_000_000,
                    nativeProcesses: 1,
                    ioWeight: 3,
                },
            }),
        );

        // Visible 640 MB preview bursts CPU/process via interactiveReserve while charging bulk memory.
        const preview = await broker.acquire(
            createRequest({
                ownerId: 'scan-cleanup:2:preview',
                kind: 'scan-cleanup-preview',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 640_000_000,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 0,
            used: {
                cpuTokens: 2,
                estimatedResidentBytes: 1_280_000_000,
                nativeProcesses: 2,
                ioWeight: 4,
            },
            usedBulk: {
                cpuTokens: 1,
                estimatedResidentBytes: 1_280_000_000,
                nativeProcesses: 1,
                ioWeight: 4,
            },
        });

        // A heavy interactive request that would push bulk static memory past 2 GiB must queue
        // even when it is the sole heavy interactive job (never drawing from interactiveReserve.estimatedResidentBytes).
        preview.release();
        const heavyBulk = await broker.acquire(
            createRequest({
                ownerId: 'ocr:retained',
                kind: 'ocr-engine-retained-heap',
                priority: 'user',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 1_000 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            }),
        );
        let staticCappedGranted = false;
        const staticCappedAbort = new AbortController();
        const staticCappedPromise = broker
            .acquire(
                createRequest({
                    ownerId: 'scan-cleanup:3:preview',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    admissionClass: 'interactive',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 640_000_000,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                    signal: staticCappedAbort.signal,
                }),
            )
            .then((lease) => {
                staticCappedGranted = true;
                return lease;
            });
        await flushMicrotasks();
        expect(staticCappedGranted).toBe(false);
        staticCappedAbort.abort();
        await expect(staticCappedPromise).rejects.toThrow();
        heavyBulk.release();

        // Shrinking a heavy interactive lease into the small interactive memory limit reconciles usedBulk cleanly.
        const shrinkablePreview = await broker.acquire(
            createRequest({
                ownerId: 'scan-cleanup:4:preview',
                kind: 'scan-cleanup-preview',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 640_000_000,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(
            shrinkablePreview.shrink({
                cpuTokens: 1,
                estimatedResidentBytes: 128 * MIB,
                nativeProcesses: 1,
                ioWeight: 1,
            }),
        ).toBe(true);
        expect(broker.getSnapshot().usedBulk).toMatchObject({
            estimatedResidentBytes: 640_000_000,
            ioWeight: 3,
        });

        shrinkablePreview.release();
        conversion.release();
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
            used: {cpuTokens: 0, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 0},
            usedBulk: {cpuTokens: 0, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 0},
        });

        // Interactive requests still reject when non-memory limits are exceeded or memory is disallowed.
        const zeroMemoryInteractiveBroker = new JobBroker(capacity, {
            maxInteractiveJobResources: {
                cpuTokens: 1,
                estimatedResidentBytes: 0,
                nativeProcesses: 1,
                ioWeight: 1,
            },
            interactiveReserve: {
                cpuTokens: 2,
                estimatedResidentBytes: 0,
                nativeProcesses: 2,
                ioWeight: 2,
            },
        });
        await expect(
            zeroMemoryInteractiveBroker.acquire(
                createRequest({
                    admissionClass: 'interactive',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 64 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            ),
        ).rejects.toThrow('exceeds broker interactive job limit');
    });

    it('preserves interactive PDF opens regardless of preview and Save validation admission order', async () => {
        const MIB = 1024 * 1024;
        // 1. On 2c/4GiB during detection (ioWeight: 2), at most one heavy preview bursts CPU/process
        // so both pdf-working-copy and native-pdf-preview remain immediately admissible.
        const twoCoreBroker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        });
        const detection = await twoCoreBroker.acquire(
            createRequest({
                ownerId: 'scan-cleanup:1:detect',
                kind: 'scan-cleanup-detect-all',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 640_000_000,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            }),
        );
        const firstPreview = await twoCoreBroker.acquire(
            createRequest({
                ownerId: 'scan-cleanup:1:preview',
                kind: 'scan-cleanup-preview',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 640_000_000,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        let secondPreviewGranted = false;
        const secondPreviewPromise = twoCoreBroker
            .acquire(
                createRequest({
                    ownerId: 'scan-cleanup:2:preview',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    admissionClass: 'interactive',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 640_000_000,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                secondPreviewGranted = true;
                return lease;
            });
        await flushMicrotasks();
        expect(secondPreviewGranted).toBe(false);

        const workingCopy = await twoCoreBroker.acquire(
            createRequest({
                ownerId: 'pdf-open:1',
                kind: 'pdf-working-copy',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 64 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            }),
        );
        const nativePdfPreview = await twoCoreBroker.acquire(
            createRequest({
                ownerId: 'pdf-open:1',
                kind: 'native-pdf-preview',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        expect(secondPreviewGranted).toBe(false);

        nativePdfPreview.release();
        firstPreview.release();
        const secondPreview = await secondPreviewPromise;
        expect(secondPreviewGranted).toBe(true);
        workingCopy.release();
        secondPreview.release();
        detection.release();

        // 2. On 4c/4GiB, starting two heavy previews before Save validation (ioWeight: 4)
        // must keep Save queued behind bulk I/O instead of saturating interactiveReserve.ioWeight.
        const fourCoreBroker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(4, 4 * GIB, 'low')), {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
        });
        const previewA = await fourCoreBroker.acquire(
            createRequest({
                ownerId: 'scan-cleanup:1:preview',
                kind: 'scan-cleanup-preview',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 640_000_000,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        const previewB = await fourCoreBroker.acquire(
            createRequest({
                ownerId: 'scan-cleanup:2:preview',
                kind: 'scan-cleanup-preview',
                priority: 'visible',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 640_000_000,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        );
        let saveGranted = false;
        const savePromise = fourCoreBroker
            .acquire(
                createRequest({
                    ownerId: 'document-save:1',
                    kind: 'document-save-utility',
                    priority: 'user',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 256 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 4,
                    },
                }),
            )
            .then((lease) => {
                saveGranted = true;
                return lease;
            });
        await flushMicrotasks();
        expect(saveGranted).toBe(false);

        const pdfOpen = await fourCoreBroker.acquire(
            createRequest({
                ownerId: 'pdf-open:2',
                kind: 'pdf-working-copy',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 64 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            }),
        );
        pdfOpen.release();
        previewA.release();
        previewB.release();
        const saveLease = await savePromise;
        expect(saveGranted).toBe(true);
        saveLease.release();

        // 3. On 2c/4GiB under tight live RAM (950 MiB available), a memory-blocked visible preview
        // waiting during Save validation OR conversion must NOT head-of-line block a 64 MiB PDF open.
        for (const activeBulk of [
            {
                kind: 'document-save-utility',
                resources: {cpuTokens: 1, estimatedResidentBytes: 256 * MIB, nativeProcesses: 1, ioWeight: 4},
            },
            {
                kind: 'scan-cleanup',
                resources: {cpuTokens: 1, estimatedResidentBytes: 640_000_000, nativeProcesses: 1, ioWeight: 3},
            },
        ]) {
            let now = 0;
            const tightBroker = new JobBroker(resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low')), {
                now: () => now,
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => ({
                    totalBytes: 4 * GIB,
                    availableBytes: 950 * MIB,
                    freeBytes: 256 * MIB,
                }),
                memoryPressurePollIntervalMs: 0,
                pendingAllocationSettleMs: 1_000,
            });
            const bulk = await tightBroker.acquire(
                createRequest({
                    ownerId: 'bulk-owner',
                    kind: activeBulk.kind,
                    priority: 'user',
                    resources: activeBulk.resources,
                }),
            );
            now += 2_000;
            const previewAbort = new AbortController();
            const blockedPreview = tightBroker.acquire(
                createRequest({
                    ownerId: 'scan-cleanup:1:preview',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    admissionClass: 'interactive',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 640_000_000,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                    signal: previewAbort.signal,
                }),
            );
            await flushMicrotasks();
            expect(tightBroker.getSnapshot().queued).toBe(1);

            const immediatePdfOpen = await tightBroker.acquire(
                createRequest({
                    ownerId: 'pdf-open:3',
                    kind: 'pdf-working-copy',
                    priority: 'foreground',
                    admissionClass: 'interactive',
                    resources: {
                        cpuTokens: 0,
                        estimatedResidentBytes: 64 * MIB,
                        nativeProcesses: 0,
                        ioWeight: 1,
                    },
                }),
            );
            immediatePdfOpen.release();
            previewAbort.abort();
            await expect(blockedPreview).rejects.toThrow();
            bulk.release();
        }
    });

    it('keeps the bulk live-memory safety floor for heavy interactive previews on 2c/4GiB', async () => {
        const MIB = 1024 * 1024;
        let now = 0;
        let availableBytes = 950 * MIB;
        const capacity = resolveMainJobBrokerCapacity(createResourceProfile(2, 4 * GIB, 'low'));
        const broker = new JobBroker(capacity, {
            now: () => now,
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 256 * MIB,
            }),
            memoryPressurePollIntervalMs: 0,
            pendingAllocationSettleMs: 1_000,
        });

        // A settled PDF working-copy keeps the broker non-idle with 0 pending bytes.
        const workingCopy = await broker.acquire(
            createRequest({
                ownerId: 'pdf-open:1',
                kind: 'pdf-working-copy',
                priority: 'foreground',
                admissionClass: 'interactive',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 64 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
            }),
        );
        now += 2_000;

        // At 950 MiB available, bulk live floor (512 MiB) leaves 438 MiB (< 610 MiB preview),
        // whereas the 256 MiB small-interactive floor would have wrongly admitted it (694 MiB >= 610 MiB).
        let previewGranted = false;
        const previewPromise = broker
            .acquire(
                createRequest({
                    ownerId: 'scan-cleanup:1:preview',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    admissionClass: 'interactive',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 640_000_000,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                }),
            )
            .then((lease) => {
                previewGranted = true;
                return lease;
            });
        await flushMicrotasks();
        expect(previewGranted).toBe(false);

        // Once live available RAM clears the 512 MiB bulk floor + 610 MiB preview, recheck admits it.
        availableBytes = 1_200 * MIB;
        broker.recheck();
        const preview = await previewPromise;
        expect(previewGranted).toBe(true);

        preview.release();
        workingCopy.release();
    });
});
