import type { IPdfPage } from '@app/types/pdfDocument';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    runCoordinatedPdfPageOperation,
    runCoordinatedPdfPageRender,
} from '@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender';
import { cast } from '@tests/helpers/cast';
import { requirePageNumber } from '@contracts/pageNumbers';

async function flushAsync() {
    await new Promise<void>((resolve) => setImmediate(resolve));
}

function createCancelledRenderError() {
    const error = new Error('Rendering cancelled');
    error.name = 'RenderingCancelledException';
    return error;
}

function createRenderTask(options: { settleOnCancel?: boolean } = {}) {
    let resolveTask!: () => void;
    let rejectTask!: (error: unknown) => void;
    let settled = false;
    const promise = new Promise<void>((resolve, reject) => {
        resolveTask = () => {
            settled = true;
            resolve();
        };
        rejectTask = (error: unknown) => {
            settled = true;
            reject(error);
        };
    });
    return {
        promise,
        cancel: vi.fn(() => {
            if (!settled && options.settleOnCancel !== false) {
                rejectTask(createCancelledRenderError());
            }
        }),
        reject: rejectTask,
        resolve: resolveTask,
    };
}

function createDeferred<T = void>() {
    let resolve!: (value: T | PromiseLike<T>) => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<T>((resolvePromise, rejectPromise) => {
        resolve = resolvePromise;
        reject = rejectPromise;
    });

    return {
        promise,
        reject,
        resolve,
    };
}

describe('runCoordinatedPdfPageRender', () => {
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it.each([
        {
            waitingPriority: 100,
            priorityRelationship: 'equal',
        },
    ])(
        'claims same-page render ownership before a $priorityRelationship-priority synchronous caller can overlap',
        async ({ waitingPriority }) => {
            const page = cast<IPdfPage>({ pageNumber: requirePageNumber(1) });
            const events: string[] = [];
            const firstTask = createRenderTask();
            const secondTask = createRenderTask();

            const firstRun = runCoordinatedPdfPageRender({
                owner: 'first',
                pageNumber: requirePageNumber(1),
                pdfPage: page,
                priority: 100,
                startRender: () => {
                    events.push('start first');
                    return firstTask;
                },
            });
            const secondRun = runCoordinatedPdfPageRender({
                owner: 'second',
                pageNumber: requirePageNumber(1),
                pdfPage: page,
                priority: waitingPriority,
                startRender: () => {
                    events.push('start second');
                    return secondTask;
                },
            });

            await flushAsync();
            expect(events).toEqual(['start first']);
            expect(firstTask.cancel).not.toHaveBeenCalled();

            firstTask.resolve();
            await firstRun;
            await flushAsync();
            expect(events).toEqual(['start first', 'start second']);

            secondTask.resolve();
            await secondRun;
        },
    );

    it('releases same-page ownership when shouldStart rejects a render', async () => {
        const page = cast<IPdfPage>({ pageNumber: requirePageNumber(1) });
        const rejectedStart = vi.fn(() => createRenderTask());

        await expect(
            runCoordinatedPdfPageRender({
                owner: 'stale-viewer',
                pageNumber: requirePageNumber(1),
                pdfPage: page,
                priority: 100,
                shouldStart: () => false,
                startRender: rejectedStart,
            }),
        ).rejects.toMatchObject({ name: 'RenderingCancelledException' });
        expect(rejectedStart).not.toHaveBeenCalled();

        const nextTask = createRenderTask();
        const nextStart = vi.fn(() => nextTask);
        const nextRun = runCoordinatedPdfPageRender({
            owner: 'current-viewer',
            pageNumber: requirePageNumber(1),
            pdfPage: page,
            priority: 100,
            startRender: nextStart,
        });

        await flushAsync();
        expect(nextStart).toHaveBeenCalledOnce();

        nextTask.resolve();
        await nextRun;
    });

    it('preempts a lower-priority thumbnail render when the viewer needs the same page', async () => {
        const page = cast<IPdfPage>({ pageNumber: requirePageNumber(1) });
        const events: string[] = [];
        const thumbnailTask = createRenderTask();
        const viewerTask = createRenderTask();

        const thumbnailRun = runCoordinatedPdfPageRender({
            owner: 'thumbnail',
            pageNumber: requirePageNumber(1),
            pdfPage: page,
            priority: 10,
            startRender: () => {
                events.push('start thumbnail');
                return thumbnailTask;
            },
        }).catch((error) => error as Error);

        await flushAsync();
        expect(events).toEqual(['start thumbnail']);

        const viewerRun = runCoordinatedPdfPageRender({
            owner: 'viewer',
            pageNumber: requirePageNumber(1),
            pdfPage: page,
            priority: 100,
            startRender: () => {
                events.push('start viewer');
                return viewerTask;
            },
        });

        await flushAsync();
        expect(thumbnailTask.cancel).toHaveBeenCalledOnce();
        expect(events).toEqual(['start thumbnail', 'start viewer']);

        viewerTask.resolve();
        await viewerRun;
        const thumbnailError = await thumbnailRun;
        expect(thumbnailError).toBeInstanceOf(Error);
        expect((thumbnailError as Error).name).toBe('RenderingCancelledException');
    });

    it('aborts a queued render while it waits for the coordinated page turn', async () => {
        const page = cast<IPdfPage>({ pageNumber: requirePageNumber(1) });
        const events: string[] = [];
        const viewerTask = createRenderTask();
        const queuedTask = createRenderTask();
        const queuedAbortController = new AbortController();

        const viewerRun = runCoordinatedPdfPageRender({
            owner: 'viewer',
            pageNumber: requirePageNumber(1),
            pdfPage: page,
            priority: 100,
            startRender: () => {
                events.push('start viewer');
                return viewerTask;
            },
        });
        await flushAsync();

        const queuedRun = runCoordinatedPdfPageRender({
            owner: 'thumbnail',
            pageNumber: requirePageNumber(1),
            pdfPage: page,
            priority: 10,
            signal: queuedAbortController.signal,
            startRender: () => {
                events.push('start queued');
                return queuedTask;
            },
        }).catch((error) => error as Error);
        await flushAsync();

        queuedAbortController.abort();

        const queuedError = await queuedRun;
        expect(queuedError).toBeInstanceOf(Error);
        if (!(queuedError instanceof Error)) {
            throw new Error('Expected queued render to reject with an Error');
        }
        expect(queuedError.name).toBe('RenderingCancelledException');
        expect(events).toEqual(['start viewer']);
        expect(queuedTask.cancel).not.toHaveBeenCalled();

        viewerTask.resolve();
        await viewerRun;
    });

    it('keeps coordinated operation ownership after abort until the operation settles', async () => {
        const page = cast<IPdfPage>({ pageNumber: requirePageNumber(1) });
        const events: string[] = [];
        const operation = createDeferred<string>();
        const operationAbortController = new AbortController();
        const viewerTask = createRenderTask();

        const operationRun = runCoordinatedPdfPageOperation({
            owner: 'viewer-filter',
            pageNumber: requirePageNumber(1),
            pdfPage: page,
            priority: 100,
            signal: operationAbortController.signal,
            operation: async () => {
                events.push('start filter');
                return operation.promise;
            },
        }).catch((error) => error as Error);
        await flushAsync();
        expect(events).toEqual(['start filter']);

        operationAbortController.abort();
        const operationError = await operationRun;
        if (!(operationError instanceof Error)) {
            throw new Error('Expected operation abort to reject');
        }
        expect(operationError.name).toBe('RenderingCancelledException');

        const renderRun = runCoordinatedPdfPageRender({
            owner: 'viewer',
            pageNumber: requirePageNumber(1),
            pdfPage: page,
            priority: 100,
            startRender: () => {
                events.push('start viewer');
                return viewerTask;
            },
        });
        await flushAsync();

        expect(events).toEqual(['start filter']);

        operation.resolve('late');
        await flushAsync();
        expect(events).toEqual(['start filter', 'start viewer']);
        viewerTask.resolve();
        await renderRun;
        await flushAsync();
    });
});
