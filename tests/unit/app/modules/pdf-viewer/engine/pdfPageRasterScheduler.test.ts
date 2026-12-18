import type { IPdfPage, IPdfRenderTask } from '@app/types/pdfDocument';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    createPdfPageRasterScheduler,
    type IPdfRasterDemand,
    type IPdfRasterDocumentFence,
    type IPdfRasterRenderTarget,
    type TPdfRasterLane,
} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import {
    resetCoordinatedPdfPageRendersForTest,
    runCoordinatedPdfPageOperation,
} from '@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender';
import { createWorkspaceSurfaceBudgetController } from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
import { cast } from '@tests/helpers/cast';
import { requirePageNumber } from '@contracts/pageNumbers';

const documentFence = {
    documentRevision: null,
    documentVersion: 1,
    loadToken: 1,
} satisfies IPdfRasterDocumentFence;

function createTask(promise: Promise<unknown> = Promise.resolve()) {
    return cast<IPdfRenderTask>({
        cancel: vi.fn(),
        promise,
    });
}

function createDemand(pageNumber: number, lane: TPdfRasterLane, generation = 1): IPdfRasterDemand {
    return {
        consumerGeneration: generation,
        documentFence,
        estimatedPixels: 100,
        lane,
        ordinal: pageNumber,
        pageNumber: requirePageNumber(pageNumber),
        renderKey: `${String(generation)}:${String(pageNumber)}`,
        retention: 'render-cache',
    };
}

function createHarness(
    options: {
        maxConcurrency?: number;
        prepare?: IPdfRasterRenderTarget<{ pageNumber: number }>['prepare'];
        surfaceBudgetBytes?: number;
    } = {},
) {
    const pages = new Map<number, IPdfPage>();
    const released: number[] = [];
    const committed: number[] = [];
    const discarded: number[] = [];
    const started: number[] = [];
    const target: IPdfRasterRenderTarget<{ pageNumber: number }> = {
        id: 'target',
        prepare: options.prepare ?? (async (demand) => ({ pageNumber: demand.pageNumber })),
        start: (prepared) => {
            started.push(prepared.pageNumber);
            return createTask();
        },
        commit: (prepared) => {
            committed.push(prepared.pageNumber);
            return true;
        },
        discard: (prepared) => discarded.push(prepared.pageNumber),
        release: (pageNumber) => released.push(pageNumber),
    };
    const scheduler = createPdfPageRasterScheduler({
        documentFence,
        leasePage: async (pageNumber) => ({
            page: pages.get(pageNumber) ?? cast<IPdfPage>({ pageNumber }),
            release: vi.fn(),
        }),
        maxConcurrency: options.maxConcurrency ?? 1,
        surfaceBudget: createWorkspaceSurfaceBudgetController(options.surfaceBudgetBytes ?? 1_000_000),
    });
    return {
        committed,
        discarded,
        pages,
        released,
        scheduler,
        started,
        target,
    };
}

async function flush() {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
}

describe('PdfPageRasterScheduler', () => {
    afterEach(() => {
        vi.useRealTimers();
        resetCoordinatedPdfPageRendersForTest();
    });

    it('charges retained strips independently, evicting only offscreen pixels before a reversal', async () => {
        const { scheduler, target } = createHarness({ surfaceBudgetBytes: 1_200 });
        const release = vi.fn();
        const onScreen = new Set<string>();
        target.release = release;
        target.regionRetention = (demand) => (onScreen.has(demand.renderKey) ? 'visible' : 'cached');
        const page = requirePageNumber(1);
        const paint = (generation: number) => {
            const demand = createDemand(page, 'viewport-detail', generation);
            onScreen.add(demand.renderKey);
            return scheduler.request({ sourceId: 'detail', target, demand });
        };
        await paint(1);
        await paint(2);
        await paint(3);
        expect(scheduler.snapshot().reservedPixels).toBe(300);
        expect(release).not.toHaveBeenCalled();
        onScreen.delete('2:1');
        scheduler.surfaceBudget!.setBudget({ maxBytes: 800, pressureLevel: 'none' });
        expect(release).toHaveBeenCalledExactlyOnceWith(page, 'surface-budget-eviction', '2:1');
        expect(scheduler.snapshot().reservedPixels).toBe(200);
        scheduler.invalidate({ pages: [page], reason: 'content-changed' });
        expect(scheduler.snapshot().reservedPixels).toBe(0);
        await scheduler.dispose();
    });

    it('acknowledges a raster only after its complete page commit settles', async () => {
        const harness = createHarness();
        let finish!: () => void;
        const ready = new Promise<void>((resolve) => {
            finish = resolve;
        });
        const committed: string[] = [];
        harness.target.commit = vi.fn(async () => {
            await ready;
            return true;
        });
        const requested = harness.scheduler
            .request({
                sourceId: 'complete-page',
                demand: createDemand(1, 'viewport-visible'),
                target: harness.target,
            })
            .then((outcome) => {
                committed.push(outcome.status);
                return outcome;
            });
        try {
            await vi.waitFor(() => expect(harness.target.commit).toHaveBeenCalledOnce());
            expect(committed).toEqual([]);
            finish();
            expect((await requested).status).toBe('committed');
        } finally {
            finish();
            await harness.scheduler.dispose();
        }
    });

    it.each([
        { largeContentSpan: false, elapsed: 15_001, status: 'failed' },
        { largeContentSpan: true, elapsed: 20_000, status: 'committed' },
        { largeContentSpan: true, elapsed: 60_001, status: 'failed' },
    ])(
        'settles a single worker paint after $elapsed ms with largeContentSpan=$largeContentSpan',
        async ({ largeContentSpan, elapsed, status }) => {
            vi.useFakeTimers();
            const harness = createHarness();
            harness.pages.set(1, cast<IPdfPage>({ pageNumber: 1, largeContentSpan }));
            const paint = Promise.withResolvers<undefined>();
            const cancel = vi.fn(() => paint.resolve(undefined));
            harness.target.start = () => ({ ...createTask(paint.promise), cancel });
            const requested = harness.scheduler.request({
                sourceId: 'drawing',
                demand: createDemand(1, 'viewport-visible'),
                target: harness.target,
            });
            try {
                await vi.advanceTimersByTimeAsync(elapsed);
                paint.resolve(undefined);
                const result = await requested;
                expect(result.status).toBe(status);
                if (status === 'failed') {
                    expect(result).toMatchObject({ error: { name: 'PdfPageRenderTimeoutError', stage: 'canvas-render' } });
                    expect(cancel).toHaveBeenCalledOnce();
                } else {
                    expect(harness.committed).toEqual([1]);
                    expect(cancel).not.toHaveBeenCalled();
                }
            } finally {
                paint.resolve(undefined);
                await harness.scheduler.dispose();
            }
        },
    );

    it('orders navigation and viewport demand ahead of thumbnails and prefetch', async () => {
        const harness = createHarness();
        const demands = [
            createDemand(1, 'prefetch'),
            createDemand(2, 'thumbnail-current'),
            createDemand(3, 'viewport-visible'),
            createDemand(4, 'navigation-target'),
        ];
        harness.scheduler.setDemand({
            sourceId: 'all',
            input: demands,
            policy: {
                expand: (input) => input,
                compareWithinLane: (left, right) => left.ordinal - right.ordinal,
            },
            target: harness.target,
        });

        await flush();
        await vi.waitFor(() => expect(harness.committed).toHaveLength(4));

        expect(harness.started).toEqual([4, 3, 2, 1]);
    });

    it('preempts lower-priority same-page work, waits for its PDF.js task to settle and then renders it again', async () => {
        const page = cast<IPdfPage>({ pageNumber: 7 });
        const lowTask = Promise.withResolvers<undefined>();
        const highTask = Promise.withResolvers<undefined>();
        // PDF.js rejects a cancelled render task with this error.
        const cancelLow = vi.fn(() => lowTask.reject(Object.assign(new Error('cancelled'), { name: 'RenderingCancelledException' })));
        const lowCommits = vi.fn(() => true);
        const starts: string[] = [];
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async () => ({
                page,
                release: vi.fn(),
            }),
            maxConcurrency: 2,
            surfaceBudget: createWorkspaceSurfaceBudgetController(1_000),
        });
        const lowTarget: IPdfRasterRenderTarget<{ kind: string }> = {
            id: 'low',
            prepare: async () => ({ kind: 'low' }),
            start: () => {
                starts.push('low');
                return starts.length === 1
                    ? cast<IPdfRenderTask>({
                          cancel: cancelLow,
                          promise: lowTask.promise,
                      })
                    : createTask();
            },
            commit: lowCommits,
            discard: vi.fn(),
            release: vi.fn(),
        };
        const highTarget: IPdfRasterRenderTarget<{ kind: string }> = {
            id: 'high',
            prepare: async () => ({ kind: 'high' }),
            start: () => {
                starts.push('high');
                return createTask(highTask.promise);
            },
            commit: () => true,
            discard: vi.fn(),
            release: vi.fn(),
        };
        const lowDemand = createDemand(7, 'thumbnail-current');
        scheduler.setDemand({
            sourceId: 'thumbnails',
            input: [lowDemand],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: lowTarget,
        });
        await vi.waitFor(() => expect(starts).toEqual(['low']));

        const highRun = scheduler.request({
            sourceId: 'navigation',
            demand: {
                ...createDemand(7, 'navigation-target'),
                renderKey: 'navigation:7',
            },
            target: highTarget,
        });
        await vi.waitFor(() => expect(cancelLow).toHaveBeenCalledOnce());
        await vi.waitFor(() => expect(starts).toEqual(['low', 'high']));
        expect(lowCommits).not.toHaveBeenCalled();
        highTask.resolve(undefined);
        await expect(highRun).resolves.toMatchObject({ status: 'committed' });
        // The pre-empted page is still wanted, so it renders once the page is free.
        await vi.waitFor(() => expect(lowCommits).toHaveBeenCalledOnce());
        expect(starts).toEqual(['low', 'high', 'low']);
    });

    it('releases a page lease exactly once and only after render settlement', async () => {
        const render = Promise.withResolvers<undefined>();
        const release = vi.fn();
        const started = vi.fn();
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release,
            }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(1_000),
        });
        const outcome = scheduler.request({
            sourceId: 'navigation',
            demand: createDemand(1, 'navigation-target'),
            target: {
                id: 'lease-order',
                prepare: async () => ({}),
                start: () => {
                    started();
                    return createTask(render.promise);
                },
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(started).toHaveBeenCalledOnce());
        expect(release).not.toHaveBeenCalled();

        render.resolve(undefined);
        await outcome;
        expect(release).toHaveBeenCalledOnce();
    });

    it('retains the page lease and blocks disposal until cancelled preparation settles', async () => {
        const sourceDpi = Promise.withResolvers<number | undefined>();
        const release = vi.fn();
        const prepareStarted = vi.fn();
        const disposeSettled = vi.fn();
        const page = cast<IPdfPage>({
            pageNumber: 1,
            getSourceDpi: vi.fn(() => sourceDpi.promise),
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async () => ({
                page,
                release,
            }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(1_000),
        });
        scheduler.setDemand({
            sourceId: 'viewport',
            input: [createDemand(1, 'viewport-visible')],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                id: 'cancelled-prepare',
                prepare: async (_demand, leasedPage, signal, captureSettlement) =>
                    runCoordinatedPdfPageOperation({
                        owner: 'cancelled-prepare',
                        pageNumber: leasedPage.pageNumber,
                        pdfPage: leasedPage,
                        priority: 100,
                        signal,
                        captureSettlement,
                        operation: async () => {
                            prepareStarted();
                            return leasedPage.getSourceDpi();
                        },
                    }).then(
                        () => null,
                        () => null,
                    ),
                start: () => createTask(),
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(prepareStarted).toHaveBeenCalledOnce());

        const disposal = scheduler.dispose();
        void disposal.then(disposeSettled);
        await flush();

        expect(release).not.toHaveBeenCalled();
        expect(disposeSettled).not.toHaveBeenCalled();

        sourceDpi.resolve(144);
        await disposal;

        expect(release).toHaveBeenCalledOnce();
        expect(disposeSettled).toHaveBeenCalledOnce();
    });

    it('cancels source A without waiting for an active same-page successor from source B', async () => {
        const page = cast<IPdfPage>({ pageNumber: 1 });
        const operationA = Promise.withResolvers<string>();
        const operationB = Promise.withResolvers<string>();
        const operationAStarted = vi.fn();
        const operationBStarted = vi.fn();
        const leaseReleases = [vi.fn(), vi.fn()];
        let leaseIndex = 0;
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async () => ({
                page,
                release: leaseReleases[leaseIndex++]!,
            }),
            maxConcurrency: 2,
            surfaceBudget: createWorkspaceSurfaceBudgetController(1_000),
        });
        const createPreparingTarget = (
            id: string,
            started: () => void,
            operation: Promise<string>,
        ): IPdfRasterRenderTarget<Record<string, never>> => ({
            id,
            prepare: async (_demand, leasedPage, signal, captureSettlement) =>
                runCoordinatedPdfPageOperation({
                    owner: id,
                    pageNumber: leasedPage.pageNumber,
                    pdfPage: leasedPage,
                    priority: 100,
                    signal,
                    captureSettlement,
                    operation: async () => {
                        started();
                        await operation;
                        return {};
                    },
                }).catch(() => null),
            start: () => createTask(),
            commit: () => true,
            discard: vi.fn(),
            release: vi.fn(),
        });
        const targetA = createPreparingTarget('source-a-target', operationAStarted, operationA.promise);
        const targetB = createPreparingTarget('source-b-target', operationBStarted, operationB.promise);
        const policy = {
            expand: (input: readonly IPdfRasterDemand[]) => input,
            compareWithinLane: () => 0,
        };

        scheduler.setDemand({
            sourceId: 'source-a',
            input: [createDemand(1, 'viewport-visible')],
            policy,
            target: targetA,
        });
        await vi.waitFor(() => expect(operationAStarted).toHaveBeenCalledOnce());
        scheduler.setDemand({
            sourceId: 'source-b',
            input: [
                {
                    ...createDemand(1, 'viewport-visible'),
                    renderKey: 'source-b:1',
                },
            ],
            policy,
            target: targetB,
        });
        await vi.waitFor(() => expect(scheduler.snapshot().inFlightPages).toHaveLength(2));

        const sourceACancellation = scheduler.cancelSource('source-a');
        operationA.resolve('source-a-settled');
        await vi.waitFor(() => expect(operationBStarted).toHaveBeenCalledOnce());
        await sourceACancellation;

        expect(leaseReleases[0]).toHaveBeenCalledOnce();
        expect(leaseReleases[1]).not.toHaveBeenCalled();

        const disposalSettled = vi.fn();
        const disposal = scheduler.dispose();
        void disposal.then(disposalSettled);
        await flush();
        expect(disposalSettled).not.toHaveBeenCalled();
        expect(leaseReleases[1]).not.toHaveBeenCalled();

        operationB.resolve('source-b-settled');
        await disposal;
        expect(leaseReleases[1]).toHaveBeenCalledOnce();
        expect(disposalSettled).toHaveBeenCalledOnce();
    });

    it("releases one source's rasters and keeps another source's rasters of the same pages", async () => {
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release: vi.fn(),
            }),
            maxConcurrency: 2,
            surfaceBudget: createWorkspaceSurfaceBudgetController(1_000_000),
        });
        const released: Record<'left' | 'right', number[]> = {
            left: [],
            right: [],
        };
        const policy = {
            expand: (input: readonly IPdfRasterDemand[]) => input,
            compareWithinLane: () => 0,
        };
        for (const view of ['left', 'right'] as const) {
            scheduler.setDemand({
                sourceId: `viewport:${view}`,
                input: [createDemand(1, 'viewport-visible'), createDemand(2, 'viewport-visible')],
                policy,
                target: {
                    id: `viewport:${view}`,
                    prepare: async (demand) => ({ pageNumber: demand.pageNumber }),
                    start: () => createTask(),
                    commit: () => true,
                    discard: vi.fn(),
                    release: (pageNumber) => released[view].push(pageNumber),
                },
            });
        }
        await vi.waitFor(() => expect(scheduler.snapshot().residentPages).toHaveLength(4));
        const leftWaiting = scheduler.request({
            sourceId: 'viewport:left',
            demand: createDemand(3, 'navigation-target'),
            target: {
                id: 'viewport:left',
                // Still preparing when its view leaves; it gives up on abort.
                prepare: (_demand, _page, signal) =>
                    new Promise<null>((resolve) => {
                        signal.addEventListener('abort', () => resolve(null), { once: true });
                    }),
                start: () => createTask(),
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });

        // A source ID nobody uses names no source, not every source.
        await scheduler.releaseSource('');
        expect(scheduler.snapshot().residentPages).toHaveLength(4);
        await vi.waitFor(() =>
            expect(scheduler.snapshot().inFlightPages).toEqual([
                expect.objectContaining({
                    pageNumber: 3,
                    sourceId: 'viewport:left',
                }),
            ]),
        );

        await scheduler.releaseSource('viewport:left');

        await expect(leftWaiting).resolves.toMatchObject({ status: 'cancelled' });
        expect(released).toEqual({
            left: [1, 2],
            right: [],
        });
        expect(scheduler.snapshot()).toMatchObject({
            accepting: true,
            residentPages: [
                expect.objectContaining({
                    pageNumber: 1,
                    sourceId: 'viewport:right',
                }),
                expect.objectContaining({
                    pageNumber: 2,
                    sourceId: 'viewport:right',
                }),
            ],
            reservedPixels: 200,
        });
    });

    it('discards a stale consumer generation without committing it', async () => {
        const prepareGate = Promise.withResolvers<{ pageNumber: number } | null>();
        const harness = createHarness({ prepare: () => prepareGate.promise });
        harness.scheduler.setDemand({
            sourceId: 'viewport',
            input: [createDemand(1, 'viewport-visible', 1)],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: harness.target,
        });
        await flush();
        harness.scheduler.setDemand({
            sourceId: 'viewport',
            input: [createDemand(1, 'viewport-visible', 2)],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: harness.target,
        });
        prepareGate.resolve({ pageNumber: 1 });
        await flush();

        expect(harness.committed).toEqual([]);
        expect(harness.discarded).toEqual([1]);
    });

    it('releases a reservation when prepare fails and rasters the renewed demand', async () => {
        vi.useFakeTimers();
        let attempts = 0;
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const harness = createHarness({
            prepare: async (demand) => {
                attempts += 1;
                if (attempts === 1) {
                    throw new Error('prepare failed');
                }
                return { pageNumber: demand.pageNumber };
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const publish = () =>
            scheduler.setDemand({
                sourceId: 'viewport',
                input: [createDemand(1, 'viewport-visible')],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target: harness.target,
            });
        publish();
        await vi.advanceTimersByTimeAsync(1_000);
        expect(attempts).toBe(1);
        expect(budget.getSnapshot().reservedBytes).toBe(0);

        publish();
        await flush();

        expect(attempts).toBe(2);
        expect(budget.getSnapshot().reservedBytes).toBe(400);
    });

    it.each(['render', 'lease', 'prepare', 'commit'] as const)(
        'settles a current page whose %s attempt ends without a raster, once',
        async (stage) => {
            vi.useFakeTimers();
            const harness = createHarness(stage === 'prepare' ? { prepare: async () => null } : {});
            const failure = new Error('page render failed');
            const onRenderUncommitted = vi.fn();
            const target: IPdfRasterRenderTarget<{ pageNumber: number }> = {
                ...harness.target,
                start: (prepared) => {
                    harness.started.push(prepared.pageNumber);
                    return createTask(stage === 'render' ? Promise.reject(failure) : Promise.resolve());
                },
                commit: stage === 'commit' ? () => false : harness.target.commit,
                onRenderUncommitted,
            };
            const scheduler =
                stage === 'lease'
                    ? createPdfPageRasterScheduler({
                          documentFence,
                          leasePage: async () => {
                              throw failure;
                          },
                          surfaceBudget: createWorkspaceSurfaceBudgetController(1_000_000),
                      })
                    : harness.scheduler;
            const demand = createDemand(1, 'viewport-visible');
            const publish = (input: IPdfRasterDemand[]) =>
                scheduler.setDemand({
                    sourceId: 'viewport',
                    input,
                    policy: {
                        expand: (demands) => demands,
                        compareWithinLane: () => 0,
                    },
                    target,
                });
            publish([demand]);
            await vi.advanceTimersByTimeAsync(1_000);

            if (stage === 'render' || stage === 'lease') {
                expect(onRenderUncommitted).toHaveBeenCalledExactlyOnceWith({
                    status: 'failed',
                    demand,
                    error: failure,
                });
            } else {
                expect(onRenderUncommitted).toHaveBeenCalledExactlyOnceWith({
                    status: 'discarded',
                    demand,
                });
                expect(harness.released).toEqual([1]);
            }
            expect(harness.committed).toEqual([]);

            // A page the viewport no longer asks for is not a failure to report.
            onRenderUncommitted.mockClear();
            publish([createDemand(2, 'viewport-visible')]);
            publish([]);
            await vi.advanceTimersByTimeAsync(1_000);
            expect(onRenderUncommitted).not.toHaveBeenCalled();

            // A report that throws stays the target's problem: rasters go on.
            onRenderUncommitted.mockImplementation(() => {
                throw new Error('report failed');
            });
            publish([createDemand(3, 'viewport-visible')]);
            await vi.advanceTimersByTimeAsync(1_000);
            expect(onRenderUncommitted).toHaveBeenCalledOnce();
            publish([createDemand(4, 'viewport-visible')]);
            await vi.advanceTimersByTimeAsync(1);
            if (stage !== 'lease' && stage !== 'prepare') {
                expect(harness.started.at(-1)).toBe(4);
            }
        },
    );

    it('settles a rejected commit once without leaking a lease or reservation', async () => {
        vi.useFakeTimers();
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const release = vi.fn();
        const discard = vi.fn();
        let commitAttempts = 0;
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release,
            }),
            surfaceBudget: budget,
        });
        scheduler.setDemand({
            sourceId: 'viewport',
            input: [createDemand(1, 'viewport-visible')],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                id: 'commit-reject',
                prepare: async () => ({ pageNumber: 1 }),
                start: () => createTask(),
                commit: () => {
                    commitAttempts += 1;
                    return false;
                },
                discard,
                release: vi.fn(),
            },
        });
        // A declined commit settles; only a demand change asks again.
        await vi.advanceTimersByTimeAsync(1_000);
        expect(commitAttempts).toBe(1);
        expect(discard).toHaveBeenCalledOnce();
        expect(release).toHaveBeenCalledOnce();
        expect(budget.getSnapshot().reservedBytes).toBe(0);
        expect(scheduler.snapshot().residentPages).toEqual([]);
    });

    it('evicts prefetch residency before required viewport residency', async () => {
        const budget = createWorkspaceSurfaceBudgetController(800);
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const target: IPdfRasterRenderTarget<{ pageNumber: number }> = {
            id: 'budget-order',
            prepare: async (demand) => ({ pageNumber: demand.pageNumber }),
            start: () => createTask(),
            commit: () => true,
            discard: vi.fn(),
            release: vi.fn(),
        };
        const setOne = (sourceId: string, demand: IPdfRasterDemand) => {
            scheduler.setDemand({
                sourceId,
                input: [demand],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target,
            });
        };
        setOne('required-1', createDemand(1, 'viewport-visible'));
        await vi.waitFor(() => expect(scheduler.snapshot().residentPages).toHaveLength(1));
        setOne('prefetch-2', createDemand(2, 'prefetch'));
        await vi.waitFor(() => expect(scheduler.snapshot().residentPages).toHaveLength(2));
        setOne('required-3', createDemand(3, 'viewport-visible'));
        await vi.waitFor(() =>
            expect(
                scheduler
                    .snapshot()
                    .residentPages.map((entry) => entry.pageNumber)
                    .sort(),
            ).toEqual([1, 3]),
        );

        expect(budget.getSnapshot().reservedBytes).toBe(800);
    });

    function createReplacementHarness() {
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const replacement = Promise.withResolvers<undefined>();
        const painted = new Map<number, number>();
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            maxConcurrency: 3,
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release() {},
            }),
        });
        const target: IPdfRasterRenderTarget<{
            pageNumber: number;
            generation: number;
        }> = {
            id: 'held-visible-replacement',
            prepare: async (demand) => {
                if (demand.consumerGeneration === 2) {
                    await replacement.promise;
                }
                return {
                    pageNumber: demand.pageNumber,
                    generation: demand.consumerGeneration,
                };
            },
            start: () => createTask(),
            commit: (prepared) => {
                painted.set(prepared.pageNumber, prepared.generation);
                return true;
            },
            discard() {},
            // Like the viewport, a raster taken for budget is disposed with its charge.
            release(pageNumber, reason) {
                if (reason === 'surface-budget-eviction') {
                    painted.delete(pageNumber);
                }
            },
        };
        const publish = (demands: readonly IPdfRasterDemand[]) =>
            scheduler.setDemand({
                sourceId: 'viewport',
                input: demands,
                policy: {
                    expand: (input) => input,
                    compareWithinLane: (left, right) => left.ordinal - right.ordinal,
                },
                target,
            });
        const sized = (demand: IPdfRasterDemand, estimatedPixels: number) => ({
            ...demand,
            estimatedPixels,
        });
        return {
            budget,
            painted,
            publish,
            replacement,
            scheduler,
            sized,
            target,
        };
    }

    it('keeps a replaced visible raster charged until its replacement commits', async () => {
        const { budget, painted, publish, replacement, scheduler, sized } = createReplacementHarness();
        try {
            publish([sized(createDemand(1, 'viewport-visible', 1), 100)]);
            await vi.waitFor(() => expect(painted.get(1)).toBe(1));
            publish([sized(createDemand(1, 'viewport-visible', 2), 50)]);
            await vi.waitFor(() => expect(budget.getSnapshot().reservedBytes).toBe(600));
            expect(
                budget.tryReserve({
                    scopeId: 'other-surface',
                    category: 'pdf-thumbnail-canvas',
                    bytes: 600,
                }),
            ).toBeNull();
            expect(budget.getSnapshot().reservedBytes).toBe(600);
            replacement.resolve(undefined);
            await vi.waitFor(() => expect(painted.get(1)).toBe(2));
            await vi.waitFor(() => expect(budget.getSnapshot().reservedBytes).toBe(200));
        } finally {
            replacement.resolve(undefined);
            await scheduler.dispose();
        }
    });

    it('admits every required visible page while releasing overflow when visibility contracts', async () => {
        const budget = createWorkspaceSurfaceBudgetController(800);
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const target: IPdfRasterRenderTarget<{ pageNumber: number }> = {
            id: 'required-overflow',
            prepare: async (demand) => ({ pageNumber: demand.pageNumber }),
            start: () => createTask(),
            commit: () => true,
            discard: vi.fn(),
            release: vi.fn(),
        };
        const setVisible = (pages: number[]) =>
            scheduler.setDemand({
                sourceId: 'viewport',
                input: pages.map((page) => createDemand(page, 'viewport-visible')),
                policy: {
                    expand: (input) => input,
                    compareWithinLane: (left, right) => left.pageNumber - right.pageNumber,
                },
                target,
            });

        setVisible([1, 2, 3]);
        await vi.waitFor(() => expect(scheduler.snapshot().residentPages).toHaveLength(3));
        expect(budget.getSnapshot().reservedBytes).toBe(1_200);

        setVisible([3]);
        await vi.waitFor(() =>
            expect(scheduler.snapshot().residentPages).toEqual([
                {
                    lane: 'viewport-visible',
                    pageNumber: 3,
                    sourceId: 'viewport',
                    targetId: 'required-overflow',
                },
            ]),
        );
        expect(budget.getSnapshot().reservedBytes).toBe(400);
    });

    it('releases its surface scope once across concurrent disposal after a whole-document invalidation', async () => {
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const releaseScope = vi.spyOn(budget, 'releaseScope');
        const render = Promise.withResolvers<undefined>();
        const cancel = vi.fn();
        const release = vi.fn();
        const started: number[] = [];
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release,
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        scheduler.setDemand({
            sourceId: 'viewport',
            input: [createDemand(1, 'viewport-visible')],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                id: 'wedged-render',
                prepare: async (demand) => ({ pageNumber: demand.pageNumber }),
                start: ({ pageNumber }) => {
                    started.push(pageNumber);
                    return cast<IPdfRenderTask>({
                        cancel,
                        promise: render.promise,
                    });
                },
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(started).toEqual([1]));
        expect(budget.getSnapshot().reservedBytes).toBe(400);

        scheduler.invalidate({
            documentFence,
            reason: 'document-reloaded',
        });
        expect(scheduler.snapshot().accepting).toBe(false);

        let disposed = false;
        const disposals = Promise.all([scheduler.dispose(), scheduler.dispose()]).then(() => {
            disposed = true;
        });
        await flush();

        expect(disposed).toBe(false);
        expect(cancel).toHaveBeenCalledOnce();
        expect(release).not.toHaveBeenCalled();
        expect(releaseScope).not.toHaveBeenCalled();

        render.resolve(undefined);
        await disposals;
        await scheduler.dispose();

        expect(release).toHaveBeenCalledOnce();
        expect(releaseScope).toHaveBeenCalledOnce();
        expect(budget.getSnapshot()).toMatchObject({
            leaseCount: 0,
            reservedBytes: 0,
        });
    });

    it('reclaims a cancelled preparation budget without releasing its page lease', async () => {
        const budget = createWorkspaceSurfaceBudgetController(800);
        const wedgedPrepare = Promise.withResolvers<{ pageNumber: number } | null>();
        const releaseA = vi.fn();
        const schedulerA = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release: releaseA,
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const targetA: IPdfRasterRenderTarget<{ pageNumber: number }> = {
            id: 'a',
            prepare: () => wedgedPrepare.promise,
            start: () => createTask(),
            commit: () => true,
            discard: vi.fn(),
            release: vi.fn(),
        };
        schedulerA.setDemand({
            sourceId: 'viewport-a',
            input: [createDemand(1, 'viewport-visible')],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: targetA,
        });
        await flush();
        expect(budget.getSnapshot().reservedBytes).toBe(400);

        schedulerA.invalidate({
            documentFence,
            reason: 'document-a-invalidated',
        });
        expect(budget.getSnapshot().reservedBytes).toBe(0);
        expect(releaseA).not.toHaveBeenCalled();

        const fenceB = {
            ...documentFence,
            documentVersion: 2,
            loadToken: 2,
        };
        const committedB = vi.fn(() => true);
        const schedulerB = createPdfPageRasterScheduler({
            documentFence: fenceB,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const demandB = {
            ...createDemand(2, 'viewport-visible'),
            documentFence: fenceB,
        };
        schedulerB.setDemand({
            sourceId: 'viewport-b',
            input: [demandB],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                ...targetA,
                id: 'b',
                prepare: async () => ({ pageNumber: 2 }),
                commit: committedB,
            },
        });
        await vi.waitFor(() => expect(committedB).toHaveBeenCalledOnce());

        expect(budget.getSnapshot().reservedBytes).toBe(400);
        expect(schedulerB.snapshot()).toMatchObject({
            queueDepth: 0,
            inFlightPages: [],
            residentPages: [
                {
                    pageNumber: 2,
                    sourceId: 'viewport-b',
                },
            ],
        });

        wedgedPrepare.resolve(null);
        await schedulerA.dispose();
        expect(releaseA).toHaveBeenCalledOnce();
        await schedulerB.dispose();
    });
    it('keeps a published raster reservation through cancelled layer hydration and releases it once', async () => {
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const hydration = Promise.withResolvers<undefined>();
        const published = Promise.withResolvers<undefined>();
        const painted = new Set<number>();
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release() {},
            }),
        });
        const target: IPdfRasterRenderTarget<{ pageNumber: number }> = {
            id: 'atomic-annotation',
            prepare: async (demand) => ({ pageNumber: demand.pageNumber }),
            start: () => createTask(),
            async commit(prepared, _demand, commitRaster) {
                painted.add(prepared.pageNumber);
                if (!commitRaster()) {
                    return false;
                }
                published.resolve(undefined);
                await hydration.promise;
                return false;
            },
            discard() {},
            release: (page) => {
                painted.delete(page);
            },
        };
        scheduler.setDemand({
            sourceId: 'view',
            input: [createDemand(1, 'viewport-visible')],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target,
        });
        await published.promise;
        expect(painted.has(1)).toBe(true);
        expect(budget.getSnapshot().reservedBytes).toBe(400);
        const cancelling = scheduler.cancelSource('view');
        expect(scheduler.snapshot().residentPages).toHaveLength(1);
        expect(budget.getSnapshot().reservedBytes).toBe(400);
        const releasing = scheduler.releaseSource('view');
        expect(painted.size).toBe(0);
        expect(budget.getSnapshot().reservedBytes).toBe(0);
        hydration.resolve(undefined);
        await Promise.all([cancelling, releasing]);
        expect(scheduler.snapshot().residentPages).toHaveLength(0);
        expect(budget.getSnapshot()).toMatchObject({
            reservedBytes: 0,
            leaseCount: 0,
        });
        await scheduler.dispose();
    });

    it('demotes cancelled sources so a shared surface budget evicts warm visible canvases under pressure', async () => {
        const budget = createWorkspaceSurfaceBudgetController(400);
        const makeScheduler = (targetId: string) => {
            const released: Array<{ pageNumber: number; reason: string }> = [];
            const committedKeys: string[] = [];
            const scheduler = createPdfPageRasterScheduler({
                documentFence,
                maxConcurrency: 1,
                surfaceBudget: budget,
                leasePage: async (pageNumber) => ({
                    page: cast<IPdfPage>({ pageNumber }),
                    release() {},
                }),
            });
            const target: IPdfRasterRenderTarget<{ pageNumber: number }> = {
                id: targetId,
                prepare: async (demand) => ({ pageNumber: demand.pageNumber }),
                start: () => ({
                    cancel() {},
                    promise: Promise.resolve(),
                }),
                commit: (_prepared, demand, commitRaster) => {
                    const committed = commitRaster();
                    if (committed) {
                        committedKeys.push(demand.renderKey);
                    }
                    return committed;
                },
                discard() {},
                release(pageNumber, reason) {
                    released.push({ pageNumber, reason });
                },
            };
            return { scheduler, target, released, committedKeys };
        };

        const warm = makeScheduler('warm-view');
        const active = makeScheduler('active-view');
        try {
            const initialDemand = createDemand(1, 'viewport-visible');
            warm.scheduler.setDemand({
                sourceId: 'warm-source',
                input: [initialDemand],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target: warm.target,
            });
            await vi.waitFor(() => expect(warm.scheduler.snapshot().residentPages).toHaveLength(1));
            expect(budget.getSnapshot().reservedBytes).toBe(400);

            // Cancelling active work without demotion keeps visible residents protected.
            await warm.scheduler.cancelSource('warm-source');
            expect(warm.scheduler.snapshot().residentPages).toEqual([
                expect.objectContaining({
                    lane: 'viewport-visible',
                    pageNumber: 1,
                }),
            ]);
            expect(
                budget.tryReserve({
                    scopeId: 'pressure',
                    category: 'pdf-page-canvas',
                    bytes: 400,
                }),
            ).toBeNull();

            // Explicit demotion on deactivation lets an active view evict the warm resident.
            await warm.scheduler.cancelSource('warm-source', { demoteResidents: true });
            expect(warm.scheduler.snapshot().residentPages).toEqual([
                expect.objectContaining({
                    lane: 'prefetch',
                    pageNumber: 1,
                }),
            ]);

            // Returning to the warm tab with a replacement render key protects the
            // still-displayed canvas even if that replacement is actively cancelled.
            const replacementDemand = {
                ...createDemand(1, 'viewport-visible'),
                renderKey: 'replacement-scale',
            };
            warm.scheduler.setDemand({
                sourceId: 'warm-source',
                input: [replacementDemand],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target: warm.target,
            });
            await warm.scheduler.cancelSource('warm-source');
            expect(warm.committedKeys).toEqual([initialDemand.renderKey]);
            expect(warm.released).toEqual([]);
            expect(warm.scheduler.snapshot().residentPages).toEqual([
                expect.objectContaining({
                    lane: 'viewport-visible',
                    pageNumber: 1,
                }),
            ]);
            expect(
                budget.tryReserve({
                    scopeId: 'pressure',
                    category: 'pdf-page-canvas',
                    bytes: 400,
                }),
            ).toBeNull();

            // Demoting again when deactivated lets another active view evict it.
            await warm.scheduler.cancelSource('warm-source', { demoteResidents: true });
            expect(warm.scheduler.snapshot().residentPages).toEqual([
                expect.objectContaining({
                    lane: 'prefetch',
                    pageNumber: 1,
                }),
            ]);

            active.scheduler.setDemand({
                sourceId: 'active-source',
                input: [createDemand(1, 'viewport-visible')],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target: active.target,
            });
            await vi.waitFor(() => expect(active.scheduler.snapshot().residentPages).toHaveLength(1));

            expect(warm.scheduler.snapshot().residentPages).toEqual([]);
            expect(warm.released).toEqual([{ pageNumber: 1, reason: 'surface-budget-eviction' }]);
            expect(budget.getSnapshot().reservedBytes).toBe(400);
        } finally {
            await Promise.all([warm.scheduler.dispose(), active.scheduler.dispose()]);
        }
    });

    it('reclaims in-flight speculative work first and bounds mandatory navigation without dropping committed pixels', async () => {
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const speculativePrepare = Promise.withResolvers<{ pageNumber: number; pixels: number } | null>();
        const replacementPrepare = Promise.withResolvers<{ pageNumber: number; pixels: number } | null>();
        const receivedMaxGrantedPixels: Array<{ pageNumber: number; maxGrantedPixels: number | undefined }> = [];
        const released: Array<{ pageNumber: number; reason: string }> = [];
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            maxConcurrency: 3,
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release() {},
            }),
        });
        const target: IPdfRasterRenderTarget<{ pageNumber: number; pixels: number }> = {
            id: 'bounded-overlap',
            acceptsBoundedGrant: true,
            async prepare(demand, _page, signal, _capture, _reserveAdditional, prepareContext) {
                receivedMaxGrantedPixels.push({
                    pageNumber: demand.pageNumber,
                    maxGrantedPixels: prepareContext?.maxGrantedPixels,
                });
                if (demand.lane === 'prefetch') {
                    return new Promise((resolve) => {
                        signal.addEventListener('abort', () => resolve(null), { once: true });
                        void speculativePrepare.promise.then(resolve);
                    });
                }
                if (demand.pageNumber === 3) {
                    const granted = prepareContext?.maxGrantedPixels ?? demand.estimatedPixels;
                    await replacementPrepare.promise;
                    return { pageNumber: demand.pageNumber, pixels: Math.min(demand.estimatedPixels, granted) };
                }
                return { pageNumber: demand.pageNumber, pixels: demand.estimatedPixels };
            },
            start: () => createTask(),
            commit: () => true,
            grantedPixels: (prepared) => prepared.pixels,
            discard() {},
            release(pageNumber, reason) {
                released.push({ pageNumber, reason });
            },
        };
        const sized = (pageNumber: number, lane: TPdfRasterLane, estimatedPixels: number, generation = 1): IPdfRasterDemand => ({
            ...createDemand(pageNumber, lane, generation),
            estimatedPixels,
        });

        try {
            // Two committed spread pages hold 2 * 360 = 720 bytes out of 1,000 bytes (280 bytes free).
            scheduler.setDemand({
                sourceId: 'viewport',
                input: [sized(1, 'viewport-visible', 90), sized(2, 'viewport-visible', 90)],
                policy: { expand: (input) => input, compareWithinLane: (left, right) => left.pageNumber - right.pageNumber },
                target,
            });
            await vi.waitFor(() => expect(scheduler.snapshot().residentPages).toHaveLength(2));
            expect(budget.getSnapshot().reservedBytes).toBe(720);

            // Start a speculative prefetch holding 200 bytes (50 px) so total reserved is 920 bytes.
            scheduler.setDemand({
                sourceId: 'prefetch-source',
                input: [sized(4, 'prefetch', 50)],
                policy: { expand: (input) => input, compareWithinLane: () => 0 },
                target,
            });
            await vi.waitFor(() => expect(budget.getSnapshot().reservedBytes).toBe(920));

            // Mandatory navigation to page 3 requests 100 px (400 bytes), which exceeds the 280 bytes
            // left after reclaiming the speculative prefetch. Prefetch must be reclaimed first while
            // committed pages 1 & 2 stay alive, and page 3 receives a bounded grant of 70 px (280 bytes).
            const navRequest = scheduler.request({
                sourceId: 'navigation',
                demand: sized(3, 'navigation-target', 100, 2),
                target,
            });
            await vi.waitFor(() =>
                expect(receivedMaxGrantedPixels).toContainEqual({
                    pageNumber: 3,
                    maxGrantedPixels: 70,
                }),
            );
            // Committed spread pages 1 & 2 were NEVER evicted (no blank replacement frame).
            expect(released.filter((entry) => entry.pageNumber === 1 || entry.pageNumber === 2)).toEqual([]);
            expect(budget.getSnapshot().reservedBytes).toBe(1_000);

            replacementPrepare.resolve({ pageNumber: 3, pixels: 70 });
            await expect(navRequest).resolves.toMatchObject({ status: 'committed' });
            expect(budget.getSnapshot().reservedBytes).toBe(1_000);
        } finally {
            speculativePrepare.resolve(null);
            replacementPrepare.resolve(null);
            await scheduler.dispose();
        }
    });

    it('keeps base plus post-annotation appearance bytes within workspace headroom even when the base alone initially fits', async () => {
        const budget = createWorkspaceSurfaceBudgetController(400);
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release() {},
            }),
            maxConcurrency: 2,
            surfaceBudget: budget,
        });
        let observedGrantBytes: number | undefined;
        const target: IPdfRasterRenderTarget<{ pageNumber: number; pixels: number; additionalBytes: number }> = {
            id: 'bounded-appearance',
            acceptsBoundedGrant: true,
            async prepare(demand, _page, _signal, _capture, reserveAdditional, prepareContext) {
                if (demand.pageNumber === 2) {
                    // Base alone (320 bytes) fits inside 330 bytes headroom, but adding 20 bytes
                    // of appearance copies would exceed 400 bytes total unless base shrinks inside
                    // the 330-byte replacement grant.
                    reserveAdditional(20);
                    observedGrantBytes = prepareContext?.readReplacementGrantBytes?.() ?? prepareContext?.replacementGrantBytes;
                    const shrunkBasePixels = Math.floor(((observedGrantBytes ?? 320) - 20) / 4);
                    return { pageNumber: 2, pixels: shrunkBasePixels, additionalBytes: 20 };
                }
                return { pageNumber: demand.pageNumber, pixels: demand.estimatedPixels, additionalBytes: 0 };
            },
            start: () => createTask(),
            commit: () => true,
            grantedPixels: (prepared) => prepared.pixels,
            additionalResourceBytes: (prepared) => prepared.additionalBytes,
            discard() {},
            release() {},
        };
        const sized = (pageNumber: number, lane: TPdfRasterLane, estimatedPixels: number): IPdfRasterDemand => ({
            ...createDemand(pageNumber, lane),
            estimatedPixels,
        });

        try {
            // Page 1 holds 70 bytes (18 px -> 72 bytes, so 328 bytes remain free out of 400).
            scheduler.setDemand({
                sourceId: 'viewport',
                input: [sized(1, 'viewport-visible', 18)],
                policy: { expand: (input) => input, compareWithinLane: () => 0 },
                target,
            });
            await vi.waitFor(() => expect(budget.getSnapshot().reservedBytes).toBe(72));

            // Page 2 requests 80 px (320 bytes <= 328 bytes free) + 20 appearance bytes (340 > 328).
            const result = await scheduler.request({
                sourceId: 'navigation',
                demand: sized(2, 'navigation-target', 80),
                target,
            });
            expect(result.status).toBe('committed');
            expect(observedGrantBytes).toBe(328);
            expect(budget.getSnapshot().reservedBytes).toBeLessThanOrEqual(400);
        } finally {
            await scheduler.dispose();
        }
    });
});
