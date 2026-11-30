import type {IPdfPage, IPdfRenderTask} from '@app/types/pdfDocument';
import {afterEach, describe, expect, it, vi} from 'vitest';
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
import {createWorkspaceSurfaceBudgetController} from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
import {resolveWorkspaceMemoryBudget} from '@app/modules/document-viewer/runtime/workspaceMemoryBudget';
import {resolveWorkspaceResourcePressureLevel} from '@app/modules/workspace-shell/memory/resolveWorkspaceResourcePressureLevel';
import {
    createPdfRenderSupervisor,
    type IPdfRenderSupervisorEvent,
} from '@app/modules/pdf-viewer/engine/pdf-render-supervisor/pdfRenderSupervisor';
import {PDF_PAGE_RENDER_TIMEOUT_MS} from '@app/constants/timeouts';
import {cast} from '@tests/helpers/cast';
import {requirePageNumber} from '@contracts/pageNumbers';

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
        prepare?: IPdfRasterRenderTarget<{pageNumber: number}>['prepare'];
        surfaceBudgetBytes?: number;
    } = {},
) {
    const pages = new Map<number, IPdfPage>();
    const released: number[] = [];
    const committed: number[] = [];
    const discarded: number[] = [];
    const started: number[] = [];
    const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
        id: 'target',
        prepare: options.prepare ?? (async (demand) => ({pageNumber: demand.pageNumber})),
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
            page: pages.get(pageNumber) ?? cast<IPdfPage>({pageNumber}),
            release: vi.fn(),
        }),
        maxConcurrency: options.maxConcurrency ?? 1,
        surfaceBudget: createWorkspaceSurfaceBudgetController(options.surfaceBudgetBytes ?? 1_000_000),
    });
    return {
        committed,
        discarded,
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

    it('acknowledges published pixels while subsequent page layers are still hydrating', async () => {
        const harness = createHarness();
        let finishLayers!: () => void;
        const layers = new Promise<void>((resolve) => {
            finishLayers = resolve;
        });
        const receipts: string[] = [];
        harness.target.commit = async (prepared, _demand, publishRaster) => {
            harness.committed.push(prepared.pageNumber);
            if (!publishRaster()) {
                return false;
            }
            await layers;
            return true;
        };
        const requested = harness.scheduler
            .request({
                sourceId: 'accepted-page',
                demand: createDemand(1, 'viewport-visible'),
                target: harness.target,
            })
            .then((outcome) => {
                receipts.push(outcome.status);
                return outcome;
            });
        try {
            await vi.waitFor(() => expect(harness.committed).toEqual([1]));
            expect(receipts).toEqual(['committed']);
            const cancelled = harness.scheduler.cancelSource('accepted-page');
            await flush();
            expect(receipts).toEqual(['committed']);
            finishLayers();
            await cancelled;
            expect((await requested).status).toBe('committed');
        } finally {
            finishLayers();
            await harness.scheduler.dispose();
        }
    });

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

    it('deduplicates the same target, page, and render key', async () => {
        const harness = createHarness();
        const demand = createDemand(3, 'viewport-visible');
        const policy = {
            expand: () => [demand],
            compareWithinLane: () => 0,
        };

        harness.scheduler.setDemand({
            sourceId: 'viewport',
            input: null,
            policy,
            target: harness.target,
        });
        harness.scheduler.setDemand({
            sourceId: 'viewport',
            input: null,
            policy,
            target: harness.target,
        });
        await vi.waitFor(() => expect(harness.committed).toEqual([3]));
    });

    it('promotes resident demand and its surface priority without rerendering', async () => {
        const budget = createWorkspaceSurfaceBudgetController(800);
        const externalEvict = vi.fn();
        const start = vi.fn(() => createTask());
        const release = vi.fn();
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
            id: 'resident-promotion',
            prepare: async (demand) => ({pageNumber: demand.pageNumber}),
            start,
            commit: () => true,
            discard: vi.fn(),
            release,
        };
        const setDemand = (demand: IPdfRasterDemand) =>
            scheduler.setDemand({
                sourceId: 'viewport',
                input: [demand],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target,
            });

        setDemand(createDemand(1, 'viewport-nearby'));
        await vi.waitFor(() =>
            expect(scheduler.snapshot().residentPages).toEqual([
                {
                    lane: 'viewport-nearby',
                    pageNumber: 1,
                    sourceId: 'viewport',
                    targetId: 'resident-promotion',
                },
            ]),
        );
        budget.reserve({
            scopeId: 'external',
            category: 'djvu-preview',
            bytes: 400,
            priority: 400,
            evict: externalEvict,
        });

        setDemand(createDemand(1, 'viewport-visible'));
        budget.setPressureLevel('moderate');

        expect(scheduler.snapshot().residentPages).toEqual([
            {
                lane: 'viewport-visible',
                pageNumber: 1,
                sourceId: 'viewport',
                targetId: 'resident-promotion',
            },
        ]);
        expect(start).toHaveBeenCalledOnce();
        expect(externalEvict).toHaveBeenCalledOnce();
        expect(release).not.toHaveBeenCalled();
        expect(budget.getSnapshot().reservedBytes).toBe(400);
    });

    it('preempts lower-priority same-page work, waits for its PDF.js task to settle and then renders it again', async () => {
        const page = cast<IPdfPage>({pageNumber: 7});
        const lowTask = Promise.withResolvers<undefined>();
        const highTask = Promise.withResolvers<undefined>();
        // PDF.js rejects a cancelled render task with this error.
        const cancelLow = vi.fn(() => lowTask.reject(Object.assign(new Error('cancelled'), {name: 'RenderingCancelledException'})));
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
        const lowTarget: IPdfRasterRenderTarget<{kind: string}> = {
            id: 'low',
            prepare: async () => ({kind: 'low'}),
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
        const highTarget: IPdfRasterRenderTarget<{kind: string}> = {
            id: 'high',
            prepare: async () => ({kind: 'high'}),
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
        await expect(highRun).resolves.toMatchObject({status: 'committed'});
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
                page: cast<IPdfPage>({pageNumber}),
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

    it('cancels active source work and waits for its task before releasing the lease', async () => {
        const render = Promise.withResolvers<undefined>();
        const release = vi.fn();
        const cancel = vi.fn(() => {
            const error = new Error('cancelled');
            error.name = 'RenderingCancelledException';
            render.reject(error);
        });
        const commit = vi.fn(() => true);
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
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
                id: 'cancel',
                prepare: async () => ({}),
                start: () =>
                    cast<IPdfRenderTask>({
                        cancel,
                        promise: render.promise,
                    }),
                commit,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(scheduler.snapshot().inFlightPages).toHaveLength(1));

        await scheduler.cancelSource('viewport');

        expect(cancel).toHaveBeenCalledOnce();
        expect(commit).not.toHaveBeenCalled();
        expect(release).toHaveBeenCalledOnce();
    });

    it('retains the page lease and blocks disposal until cancelled preparation settles', async () => {
        const operatorList = Promise.withResolvers<{
            fnArray: number[];
            argsArray: unknown[][];
        }>();
        const release = vi.fn();
        const prepareStarted = vi.fn();
        const disposeSettled = vi.fn();
        const page = cast<IPdfPage>({
            pageNumber: 1,
            getOperatorList: vi.fn(() => operatorList.promise),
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
                            return leasedPage.getOperatorList();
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

        operatorList.resolve({
            fnArray: [],
            argsArray: [],
        });
        await disposal;

        expect(release).toHaveBeenCalledOnce();
        expect(disposeSettled).toHaveBeenCalledOnce();
    });

    it('cancels source A without waiting for an active same-page successor from source B', async () => {
        const page = cast<IPdfPage>({pageNumber: 1});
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
                page: cast<IPdfPage>({pageNumber}),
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
                    prepare: async (demand) => ({pageNumber: demand.pageNumber}),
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
                        signal.addEventListener('abort', () => resolve(null), {once: true});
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

        await expect(leftWaiting).resolves.toMatchObject({status: 'cancelled'});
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
        const prepareGate = Promise.withResolvers<{pageNumber: number} | null>();
        const harness = createHarness({prepare: () => prepareGate.promise});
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
        prepareGate.resolve({pageNumber: 1});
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
                return {pageNumber: demand.pageNumber};
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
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
            const harness = createHarness(stage === 'prepare' ? {prepare: async () => null} : {});
            const failure = new Error('page render failed');
            const onRenderUncommitted = vi.fn();
            const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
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
                page: cast<IPdfPage>({pageNumber}),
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
                prepare: async () => ({pageNumber: 1}),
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

    it.each([
        {
            expectedStallCalls: 1,
            lane: 'viewport-visible' as const,
        },
        {
            expectedStallCalls: 0,
            lane: 'prefetch' as const,
        },
    ])('cancels a wedged $lane task and reports it failed until demand renews', async ({expectedStallCalls, lane}) => {
        vi.useFakeTimers();
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const events: IPdfRenderSupervisorEvent[] = [];
        const leaseRelease = vi.fn();
        const onRenderStall = vi.fn();
        const firstRender = Promise.withResolvers<undefined>();
        const firstCancel = vi.fn(() => {
            const error = new Error('watchdog cancellation');
            error.name = 'RenderingCancelledException';
            firstRender.reject(error);
        });
        let startCount = 0;
        const onRenderUncommitted = vi.fn();
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release: leaseRelease,
            }),
            renderSupervisor: createPdfRenderSupervisor({onEvent: (event) => events.push(event)}),
            surfaceBudget: budget,
        });
        const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
            id: `watchdog-${lane}`,
            prepare: async (demand) => ({pageNumber: demand.pageNumber}),
            start: () => {
                startCount += 1;
                return startCount === 1
                    ? cast<IPdfRenderTask>({
                          cancel: firstCancel,
                          promise: firstRender.promise,
                      })
                    : createTask();
            },
            commit: () => true,
            discard: vi.fn(),
            onRenderStall,
            onRenderUncommitted,
            release: vi.fn(),
        };
        const publish = () =>
            scheduler.setDemand({
                sourceId: 'viewport',
                input: [createDemand(1, lane)],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target,
            });
        publish();
        await flush();
        expect(startCount).toBe(1);

        await vi.advanceTimersByTimeAsync(PDF_PAGE_RENDER_TIMEOUT_MS);
        await flush();

        expect(firstCancel).toHaveBeenCalledOnce();
        expect(onRenderStall).toHaveBeenCalledTimes(expectedStallCalls);
        expect(leaseRelease).toHaveBeenCalledOnce();
        expect(budget.getSnapshot().reservedBytes).toBe(0);
        expect(events).toContainEqual(
            expect.objectContaining({
                cause: 'page-stage-timeout',
                metadata: expect.objectContaining({
                    lane,
                    pageNumber: 1,
                    renderKey: '1:1',
                    stage: 'canvas-render',
                }),
            }),
        );

        expect(onRenderUncommitted).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                status: 'failed',
                error: expect.objectContaining({stage: 'canvas-render'}),
            }),
        );
        await vi.advanceTimersByTimeAsync(1_000);
        expect(startCount).toBe(1);
        expect(scheduler.snapshot().residentPages).toEqual([]);

        publish();
        await vi.advanceTimersByTimeAsync(0);
        expect(startCount).toBe(2);
        expect(scheduler.snapshot().residentPages).toHaveLength(1);
        expect(leaseRelease).toHaveBeenCalledTimes(2);

        await scheduler.dispose();
    });

    it('retains cancelled resources until settlement and renders renewed same-key demand', async () => {
        vi.useFakeTimers();
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const leaseRelease = vi.fn();
        const render = Promise.withResolvers<undefined>();
        const cancel = vi.fn();
        const onRenderStall = vi.fn();
        let attempts = 0;
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release: leaseRelease,
            }),
            surfaceBudget: budget,
        });
        const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
            id: 'watchdog-resource-ownership',
            prepare: async (demand) => ({pageNumber: demand.pageNumber}),
            start: () =>
                ++attempts === 1
                    ? cast<IPdfRenderTask>({
                          cancel,
                          promise: render.promise,
                      })
                    : createTask(),
            commit: () => true,
            discard: vi.fn(),
            onRenderStall,
            release: vi.fn(),
        };
        const setDemand = (demands: IPdfRasterDemand[]) =>
            scheduler.setDemand({
                sourceId: 'viewport',
                input: demands,
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target,
            });
        setDemand([createDemand(1, 'viewport-visible')]);
        await flush();

        await vi.advanceTimersByTimeAsync(PDF_PAGE_RENDER_TIMEOUT_MS);
        await flush();
        expect(cancel).toHaveBeenCalledOnce();
        expect(onRenderStall).toHaveBeenCalledOnce();
        expect(leaseRelease).not.toHaveBeenCalled();
        expect(budget.getSnapshot().reservedBytes).toBe(400);

        setDemand([]);
        await flush();
        expect(cancel).toHaveBeenCalledOnce();
        expect(leaseRelease).not.toHaveBeenCalled();
        expect(budget.getSnapshot().reservedBytes).toBe(400);

        setDemand([createDemand(1, 'viewport-visible')]);
        await flush();
        expect(leaseRelease).not.toHaveBeenCalled();
        expect(budget.getSnapshot().reservedBytes).toBe(400);

        const cancellation = new Error('late cancellation settlement');
        cancellation.name = 'RenderingCancelledException';
        render.reject(cancellation);
        await vi.advanceTimersByTimeAsync(0);
        expect(scheduler.snapshot().residentPages).toHaveLength(1);
        expect(leaseRelease).toHaveBeenCalledTimes(2);
        expect(budget.getSnapshot().reservedBytes).toBe(400);

        await scheduler.dispose();
    });

    it('evicts prefetch residency before required viewport residency', async () => {
        const budget = createWorkspaceSurfaceBudgetController(800);
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
            id: 'budget-order',
            prepare: async (demand) => ({pageNumber: demand.pageNumber}),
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
                page: cast<IPdfPage>({pageNumber}),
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
        const {budget, painted, publish, replacement, scheduler, sized} = createReplacementHarness();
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

    it('admits a thumbnail by reclaiming a nearby raster while a visible replacement stays charged', async () => {
        const {budget, painted, publish, replacement, scheduler, sized, target} = createReplacementHarness();
        try {
            publish([sized(createDemand(1, 'viewport-visible', 1), 100), sized(createDemand(2, 'viewport-nearby', 1), 100)]);
            await vi.waitFor(() => expect([painted.get(1), painted.get(2)]).toEqual([1, 1]));
            publish([sized(createDemand(1, 'viewport-visible', 2), 50), sized(createDemand(2, 'viewport-nearby', 1), 100)]);
            await vi.waitFor(() => expect(budget.getSnapshot().reservedBytes).toBe(1_000));
            const thumbnail = scheduler.request({
                sourceId: 'thumbnails',
                demand: sized(createDemand(3, 'thumbnail-visible'), 25),
                target,
            });
            expect((await thumbnail).status).toBe('committed');
            expect(painted.get(3)).toBe(1);
            expect(painted.get(1)).toBe(1);
            expect(painted.has(2)).toBe(false);
            expect(budget.getSnapshot().reservedBytes).toBe(700);
            replacement.resolve(undefined);
            await vi.waitFor(() => expect(painted.get(1)).toBe(2));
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
                page: cast<IPdfPage>({pageNumber}),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
            id: 'required-overflow',
            prepare: async (demand) => ({pageNumber: demand.pageNumber}),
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

    it('cancels viewport and thumbnail work on rapid source replacement', async () => {
        const renders = new Map<number, ReturnType<typeof Promise.withResolvers<undefined>>>();
        const cancelled: number[] = [];
        const committed: number[] = [];
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release: vi.fn(),
            }),
            maxConcurrency: 2,
            surfaceBudget: createWorkspaceSurfaceBudgetController(2_000),
        });
        const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
            id: 'replacement',
            prepare: async (demand) => ({pageNumber: demand.pageNumber}),
            start: ({pageNumber}) => {
                if (pageNumber > 2) {
                    return createTask();
                }
                const render = Promise.withResolvers<undefined>();
                renders.set(pageNumber, render);
                return cast<IPdfRenderTask>({
                    cancel: () => {
                        cancelled.push(pageNumber);
                        const error = new Error('replaced');
                        error.name = 'RenderingCancelledException';
                        render.reject(error);
                    },
                    promise: render.promise,
                });
            },
            commit: ({pageNumber}) => {
                committed.push(pageNumber);
                return true;
            },
            discard: vi.fn(),
            release: vi.fn(),
        };
        const setSource = (sourceId: string, demand: IPdfRasterDemand) =>
            scheduler.setDemand({
                sourceId,
                input: [demand],
                policy: {
                    expand: (input) => input,
                    compareWithinLane: () => 0,
                },
                target,
            });
        setSource('viewport', createDemand(1, 'viewport-visible'));
        setSource('thumbnails', createDemand(2, 'thumbnail-visible'));
        await vi.waitFor(() => expect(renders.size).toBe(2));

        setSource('viewport', createDemand(3, 'viewport-visible', 2));
        setSource('thumbnails', createDemand(4, 'thumbnail-current', 2));
        await vi.waitFor(() => expect(committed.sort()).toEqual([3, 4]));

        expect(cancelled.sort()).toEqual([1, 2]);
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
                page: cast<IPdfPage>({pageNumber}),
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
                prepare: async (demand) => ({pageNumber: demand.pageNumber}),
                start: ({pageNumber}) => {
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
        const wedgedPrepare = Promise.withResolvers<{pageNumber: number} | null>();
        const releaseA = vi.fn();
        const schedulerA = createPdfPageRasterScheduler({
            documentFence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release: releaseA,
            }),
            maxConcurrency: 1,
            surfaceBudget: budget,
        });
        const targetA: IPdfRasterRenderTarget<{pageNumber: number}> = {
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
                page: cast<IPdfPage>({pageNumber}),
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
                prepare: async () => ({pageNumber: 2}),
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
                page: cast<IPdfPage>({pageNumber}),
                release() {},
            }),
        });
        const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
            id: 'atomic-annotation',
            prepare: async (demand) => ({pageNumber: demand.pageNumber}),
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

    it('commits two visible pages with appearance resources on a 4 GiB host under critical pressure', async () => {
        const GIB = 1024 ** 3;
        const MIB = 1024 ** 2;
        const host = resolveWorkspaceMemoryBudget({
            environment: {
                totalMemoryBytes: 4 * GIB,
                hardwareConcurrency: 4,
            },
        });
        const budget = createWorkspaceSurfaceBudgetController(host.maxRasterSurfaceBytes);
        budget.setPressureLevel(
            resolveWorkspaceResourcePressureLevel({
                memoryInfo: {
                    availableBytes: 400 * MIB,
                    freeBytes: 400 * MIB,
                    totalBytes: 4 * GIB,
                },
                systemFreeReserveBytes: host.systemFreeReserveBytes,
            }),
        );
        expect(budget.getSnapshot().effectiveMaxBytes / MIB).toBeCloseTo(122.88, 2);
        const replacement = Promise.withResolvers<undefined>();
        const painted = new Map<number, number>();
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            maxConcurrency: 2,
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release() {},
            }),
        });
        const target: IPdfRasterRenderTarget<{
            pageNumber: number;
            generation: number;
        }> = {
            id: 'pressured-visible-pages',
            async prepare(demand, _page, _signal, _settlement, reserveAdditionalBytes) {
                reserveAdditionalBytes(MIB);
                if (demand.consumerGeneration === 2) {
                    await replacement.promise;
                }
                return {
                    pageNumber: demand.pageNumber,
                    generation: demand.consumerGeneration,
                };
            },
            start: () => createTask(),
            commit(prepared) {
                painted.set(prepared.pageNumber, prepared.generation);
                return true;
            },
            discard() {},
            release(pageNumber, reason) {
                if (reason === 'surface-budget-eviction') {
                    painted.delete(pageNumber);
                }
            },
        };
        const visible = (pages: ReadonlyArray<[number, number]>) =>
            scheduler.setDemand({
                sourceId: 'viewport',
                input: pages.map(([page, generation]) => ({
                    ...createDemand(page, 'viewport-visible', generation),
                    estimatedPixels: 16 * MIB,
                })),
                policy: {
                    expand: (input) => input,
                    compareWithinLane: (left, right) => left.ordinal - right.ordinal,
                },
                target,
            });
        try {
            visible([
                [1, 1],
                [2, 1],
            ]);
            await vi.waitFor(() =>
                expect([...painted]).toEqual([
                    [1, 1],
                    [2, 1],
                ]),
            );
            expect(budget.getSnapshot().reservedBytes).toBe(2 * 65 * MIB);

            visible([
                [1, 2],
                [2, 1],
            ]);
            await vi.waitFor(() => expect(budget.getSnapshot().reservedBytes).toBe(3 * 65 * MIB));
            expect(painted.get(1)).toBe(1);

            replacement.resolve(undefined);
            await vi.waitFor(() => expect(painted.get(1)).toBe(2));
            await vi.waitFor(() => expect(budget.getSnapshot().reservedBytes).toBe(2 * 65 * MIB));
            expect(painted.get(2)).toBe(1);
        } finally {
            replacement.resolve(undefined);
            await scheduler.dispose();
        }
    });

    it('refuses encoded appearance batches beyond the shared lease while retaining committed paint', async () => {
        vi.useFakeTimers();
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const painted = new Map<number, number>();
        const scheduler = createPdfPageRasterScheduler({
            documentFence,
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({pageNumber}),
                release() {},
            }),
        });
        const target: IPdfRasterRenderTarget<{
            pageNumber: number;
            generation: number;
        }> = {
            id: 'bounded-annotation',
            async prepare(demand, _page, _signal, _settlement, reserveAdditionalBytes) {
                if (demand.consumerGeneration === 2) {
                    reserveAdditionalBytes(900);
                }
                return {
                    pageNumber: demand.pageNumber,
                    generation: demand.consumerGeneration,
                };
            },
            start: () => createTask(),
            commit(prepared) {
                painted.set(prepared.pageNumber, prepared.generation);
                return true;
            },
            discard() {},
            release() {},
        };
        await scheduler.request({
            sourceId: 'view',
            demand: createDemand(1, 'viewport-visible'),
            target,
        });
        const replacement = scheduler.request({
            sourceId: 'view',
            demand: createDemand(1, 'viewport-visible', 2),
            target,
        });
        await vi.advanceTimersByTimeAsync(1_000);
        expect(await replacement).toMatchObject({status: 'failed'});
        expect(painted.get(1)).toBe(1);
        expect(budget.getSnapshot().reservedBytes).toBe(400);
        await scheduler.releaseSource('view');
        expect(budget.getSnapshot()).toMatchObject({
            reservedBytes: 0,
            leaseCount: 0,
        });
        await scheduler.dispose();
    });

    it('overlaps at most one committing page with the next raster render while preserving inFlight same-key exclusion', async () => {
        const commitResolvers = new Map<number, () => void>();
        const renderResolvers = new Map<number, () => void>();
        const started: number[] = [];
        const harness = createHarness({maxConcurrency: 2});
        harness.target.start = (prepared) => {
            started.push(prepared.pageNumber);
            const deferred = Promise.withResolvers<undefined>();
            renderResolvers.set(prepared.pageNumber, () => deferred.resolve(undefined));
            return createTask(deferred.promise);
        };
        harness.target.commit = async (prepared, _demand, commitRaster) => {
            await new Promise<void>((resolve) => {
                commitResolvers.set(prepared.pageNumber, resolve);
            });
            return commitRaster();
        };
        try {
            harness.scheduler.setDemand({
                sourceId: 'viewport',
                input: [1, 2, 3, 4].map((page) => createDemand(page, 'viewport-visible')),
                policy: {
                    expand: (input) => input,
                    compareWithinLane: (left, right) => left.ordinal - right.ordinal,
                },
                target: harness.target,
            });
            await vi.waitFor(() => expect(started).toEqual([1, 2]));
            // Page 1 enters committing -> 1 overlapping raster render (page 3) starts,
            // while page 1 remains inFlight (same-key excluded).
            renderResolvers.get(1)!();
            await vi.waitFor(() => expect(started).toEqual([1, 2, 3]));
            expect(harness.scheduler.snapshot().inFlightPages.map((entry) => entry.pageNumber)).toEqual([1, 2, 3]);
            // Same-key demand for committing page 1 reuses the live inFlight work instead of starting a duplicate.
            harness.scheduler.setDemand({
                sourceId: 'viewport',
                input: [1, 2, 3, 4].map((page) => createDemand(page, 'viewport-visible')),
                policy: {
                    expand: (input) => input,
                    compareWithinLane: (left, right) => left.ordinal - right.ordinal,
                },
                target: harness.target,
            });
            await flush();
            expect(started).toEqual([1, 2, 3]);
            // Page 2 also enters committing -> overlap stays capped at 1 (page 4 does NOT start yet).
            renderResolvers.get(2)!();
            await flush();
            expect(started).toEqual([1, 2, 3]);
            // Finishing page 1's commit frees a slot so page 4 starts.
            commitResolvers.get(1)!();
            await vi.waitFor(() => expect(started).toEqual([1, 2, 3, 4]));
            renderResolvers.get(3)!();
            renderResolvers.get(4)!();
            await vi.waitFor(() => expect(commitResolvers.has(3) && commitResolvers.has(4)).toBe(true));
            commitResolvers.get(2)!();
            commitResolvers.get(3)!();
            commitResolvers.get(4)!();
            await vi.waitFor(() => expect(harness.scheduler.snapshot().inFlightPages).toEqual([]));
        } finally {
            for (const resolve of renderResolvers.values()) {
                resolve();
            }
            for (const resolve of commitResolvers.values()) {
                resolve();
            }
            await harness.scheduler.dispose();
        }
    });

    it('demotes cancelled sources so a shared surface budget evicts warm visible canvases under pressure', async () => {
        const budget = createWorkspaceSurfaceBudgetController(400);
        const makeScheduler = (targetId: string) => {
            const released: Array<{pageNumber: number; reason: string}> = [];
            const committedKeys: string[] = [];
            const scheduler = createPdfPageRasterScheduler({
                documentFence,
                maxConcurrency: 1,
                surfaceBudget: budget,
                leasePage: async (pageNumber) => ({
                    page: cast<IPdfPage>({pageNumber}),
                    release() {},
                }),
            });
            const target: IPdfRasterRenderTarget<{pageNumber: number}> = {
                id: targetId,
                prepare: async (demand) => ({pageNumber: demand.pageNumber}),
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
                    released.push({pageNumber, reason});
                },
            };
            return {scheduler, target, released, committedKeys};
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
            await warm.scheduler.cancelSource('warm-source', {demoteResidents: true});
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
            await warm.scheduler.cancelSource('warm-source', {demoteResidents: true});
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
            expect(warm.released).toEqual([{pageNumber: 1, reason: 'surface-budget-eviction'}]);
            expect(budget.getSnapshot().reservedBytes).toBe(400);
        } finally {
            await Promise.all([warm.scheduler.dispose(), active.scheduler.dispose()]);
        }
    });
});
