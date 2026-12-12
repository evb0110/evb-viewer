import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    createPdfRenderContinuationScheduler,
    type IContinuationSchedulerEnvironment,
} from '@app/modules/pdf-viewer/engine/pdf-render-continuation-scheduler/pdfRenderContinuationScheduler';

function createHarness(options: { inputPending?: boolean } = {}) {
    const tasks: Array<() => void> = [];
    const frames: Array<(timestamp: number) => void> = [];
    const frameHandles: number[] = [];
    const frameFallbacks: Array<() => void> = [];
    let inputPending = options.inputPending ?? false;
    let now = 0;
    let nextFrameHandle = 0;
    const environment: IContinuationSchedulerEnvironment = {
        isInputPending: () => inputPending,
        now: () => now,
        queueTask: (callback) => tasks.push(callback),
        queueFrameFallbackTask: (callback) => frameFallbacks.push(callback),
        requestAnimationFrame: (callback) => {
            frames.push(callback);
            nextFrameHandle += 1;
            frameHandles.push(nextFrameHandle);
            return nextFrameHandle;
        },
        cancelAnimationFrame: (handle) => {
            const index = frameHandles.indexOf(handle);
            if (index !== -1) {
                frames.splice(index, 1);
                frameHandles.splice(index, 1);
            }
        },
    };
    return {
        scheduler: createPdfRenderContinuationScheduler(environment),
        flushTask() {
            tasks.shift()?.();
        },
        flushFrame(frameStartedAt = now) {
            frameHandles.shift();
            frames.shift()?.(frameStartedAt);
        },
        flushFrameFallback() {
            frameFallbacks.shift()?.();
        },
        setInputPending(value: boolean) {
            inputPending = value;
        },
        setNow(value: number) {
            now = value;
        },
        frames,
        frameFallbacks,
        tasks,
    };
}

describe('PDF render continuation scheduler', () => {
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('preserves abort and higher-priority preemption across immediate macrotask yields', async () => {
        const yieldCalls: Array<() => void> = [];
        vi.stubGlobal('scheduler', {
            yield: () =>
                new Promise<void>((resolve) => {
                    yieldCalls.push(resolve);
                }),
        });
        const scheduler = createPdfRenderContinuationScheduler();
        const events: string[] = [];
        const abortController = new AbortController();

        scheduler.schedule({
            key: 'visible:1',
            priority: 'visible',
            signal: abortController.signal,
            continueRender: () => events.push('aborted-visible'),
        });
        scheduler.schedule({
            key: 'visible:2',
            priority: 'visible',
            continueRender: () => events.push('visible-2'),
        });
        scheduler.schedule({
            key: 'nav:9',
            priority: 'navigation-target',
            continueRender: () => events.push('navigation-target'),
        });
        abortController.abort();

        yieldCalls.shift()?.();
        await Promise.resolve();
        expect(events).toEqual(['navigation-target']);

        yieldCalls.shift()?.();
        await Promise.resolve();
        expect(events).toEqual(['navigation-target', 'visible-2']);
    });

    it('isolates synchronous callback throws under scheduler.yield and keeps draining queued work', async () => {
        const yieldCalls: Array<() => void> = [];
        vi.stubGlobal('scheduler', {
            yield: () =>
                new Promise<void>((resolve) => {
                    yieldCalls.push(resolve);
                }),
        });
        const scheduler = createPdfRenderContinuationScheduler();
        const second = vi.fn();

        scheduler.schedule({
            key: 'visible:throwing',
            priority: 'visible',
            continueRender: () => {
                throw new Error('continuation boom');
            },
        });
        scheduler.schedule({
            key: 'visible:next',
            priority: 'visible',
            continueRender: second,
        });

        yieldCalls.shift()?.();
        await Promise.resolve();
        await Promise.resolve();
        expect(yieldCalls).toHaveLength(1);

        yieldCalls.shift()?.();
        await Promise.resolve();
        expect(second).toHaveBeenCalledOnce();
    });

    it('serializes paints and runs navigation from a host task before queued background work', () => {
        const harness = createHarness();
        const events: string[] = [];
        harness.scheduler.schedule({
            key: 'prefetch:2',
            priority: 'prefetch',
            continueRender: () => events.push('prefetch'),
        });
        harness.scheduler.schedule({
            key: 'navigation:8',
            priority: 'navigation-target',
            continueRender: () => events.push('navigation'),
        });

        expect(harness.tasks).toHaveLength(1);
        // Promoting to the task pump cancels the armed background frame.
        expect(harness.frames).toHaveLength(0);
        harness.flushTask();
        expect(events).toEqual(['navigation']);
        expect(harness.frames).toHaveLength(1);
        harness.flushFrame();
        expect(events).toEqual(['navigation', 'prefetch']);
    });

    it('runs visible work from a host task without a frame and deduplicates keys', async () => {
        const harness = createHarness();
        const stale = vi.fn();
        const current = vi.fn();
        harness.scheduler.schedule({
            key: 'viewer:1',
            priority: 'visible',
            continueRender: stale,
        });
        harness.scheduler.schedule({
            key: 'viewer:1',
            priority: 'navigation-target',
            continueRender: current,
        });

        expect(harness.tasks).toHaveLength(1);
        expect(harness.frames).toHaveLength(0);
        await Promise.resolve();
        expect(stale).not.toHaveBeenCalled();
        expect(current).not.toHaveBeenCalled();
        harness.flushTask();
        expect(stale).not.toHaveBeenCalled();
        expect(current).toHaveBeenCalledOnce();
    });
});
