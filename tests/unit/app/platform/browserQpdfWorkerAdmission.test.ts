import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const MIB = 1024 ** 2;

class RecordingWorker extends EventTarget {
    public static instances: RecordingWorker[] = [];
    public readonly requests: Array<{ id: number; type: string; payload?: { input: Uint8Array } }> = [];
    public terminated = false;
    public readonly kind: 'qpdf' | 'djvu';

    public constructor(url: URL) {
        super();
        this.kind = url.pathname.endsWith('browserQpdfEngine.worker.ts') ? 'qpdf' : 'djvu';
        RecordingWorker.instances.push(this);
    }

    public postMessage(request: (typeof this.requests)[number]) {
        if (typeof request.id === 'number') {
            this.requests.push(request);
        }
    }

    public reply(data: unknown, peakMiB: number, retainedMiB: number) {
        const request = this.requests.at(-1)!;
        this.dispatchEvent(
            new MessageEvent('message', {
                data: {
                    id: request.id,
                    type: request.type,
                    ok: true,
                    data,
                    memory: {
                        scope: this.kind,
                        generation: this.requests.length,
                        peakLinearBytes: peakMiB * MIB,
                        retainedLinearBytes: retainedMiB * MIB,
                    },
                },
            }),
        );
    }

    public terminate() {
        this.terminated = true;
    }
}

const warningReply = { exitCode: 3, stdout: '', stderr: 'qpdf warning', output: null };

describe('qpdf and DjVu browser worker admission', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.useFakeTimers();
        vi.stubGlobal('window', new EventTarget());
        vi.stubGlobal('navigator', { hardwareConcurrency: 2, deviceMemory: 4 });
        vi.stubGlobal('Worker', RecordingWorker);
        RecordingWorker.instances = [];
    });

    afterEach(() => {
        window.dispatchEvent(new Event('pagehide'));
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it.each([
        { ending: 'viewer closes', retainedMiB: 300 },
        { ending: 'qpdf deadline', retainedMiB: 300 },
        { ending: 'qpdf deadline', retainedMiB: 600 },
    ])('preserves a pinned $retainedMiB MiB DjVu at two slots until $ending', async ({ ending, retainedMiB }) => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { createBrowserDjvuWorker } = await import('@app/platform/browser-api/browserDjvuWorkerClient');
        const { runBrowserQpdfCommand } = await import('@app/platform/browser-api/browserQpdfEngineClient');

        const djvu = createBrowserDjvuWorker();
        try {
            const opened = djvu.open(new ArrayBuffer(4), false);
            await vi.advanceTimersByTimeAsync(0);
            const viewer = RecordingWorker.instances[0]!;
            expect(viewer.requests.map(({ type }) => type)).toEqual(['open']);
            expect(admission.snapshot()).toMatchObject({ limit: 2, active: 1, activeByCategory: { djvu: 1 } });
            viewer.reply(null, retainedMiB, retainedMiB);
            await opened;
            expect(admission.snapshot()).toMatchObject({ active: 0, parkedResidentBytes: retainedMiB * MIB });

            const input = Uint8Array.of(0, 25, 50, 0).subarray(1, 3);
            const copy = vi.spyOn(input, 'slice');
            const pending = runBrowserQpdfCommand('check', input, { timeoutMs: 100 });
            const outcome = pending.then(
                (result) => ({ result }),
                (error: unknown) => ({ error }),
            );
            const settled = vi.fn();
            void outcome.then(settled);
            await vi.advanceTimersByTimeAsync(25);
            expect(copy).not.toHaveBeenCalled();
            expect(RecordingWorker.instances.map(({ kind }) => kind)).toEqual(['djvu']);
            expect(admission.snapshot()).toMatchObject({ active: 0, parkedResidentBytes: retainedMiB * MIB, queuedInteractive: 1 });

            // Even with qpdf waiting, a command on the already resident document can use its lane.
            const metadata = djvu.getMetadata();
            void metadata.catch(() => undefined);
            await vi.advanceTimersByTimeAsync(0);
            expect(viewer.requests.map(({ type }) => type)).toEqual(['open', 'getMetadata']);
            expect(admission.snapshot()).toMatchObject({
                active: 1,
                activeByCategory: { djvu: 1 },
                activeResidentBytes: retainedMiB * MIB,
                parkedResidentBytes: 0,
                queuedInteractive: 1,
            });
            viewer.reply({ title: 'Still open' }, retainedMiB, retainedMiB);
            await expect(metadata).resolves.toEqual({ title: 'Still open' });

            if (ending === 'qpdf deadline') {
                await vi.advanceTimersByTimeAsync(75);
                expect(settled).toHaveBeenCalledWith({
                    error: expect.objectContaining({ name: 'BrowserQpdfEngineTimeoutError', timeoutMs: 100 }),
                });
                expect(viewer.terminated).toBe(false);
                expect(copy).not.toHaveBeenCalled();
                expect(admission.snapshot()).toMatchObject({ active: 0, queuedInteractive: 0, parkedResidentBytes: retainedMiB * MIB });
            } else {
                djvu.terminate();
                await vi.advanceTimersByTimeAsync(0);
                const qpdf = RecordingWorker.instances[1]!;
                expect(qpdf.requests).toHaveLength(1);
                expect(qpdf.requests[0]?.payload?.input).toEqual(Uint8Array.of(25, 50));
                expect(copy).toHaveBeenCalledTimes(1);
                expect(admission.snapshot()).toMatchObject({ active: 1, activeByCategory: { qpdf: 1 }, parkedResidentBytes: 0 });
                qpdf.reply(warningReply, 176, 0);
                await expect(outcome).resolves.toEqual({ result: warningReply });
                expect(admission.snapshot()).toMatchObject({ active: 0, parkedResidentBytes: 176 * MIB });
                const next = runBrowserQpdfCommand('check', Uint8Array.of(1));
                expect(qpdf.requests).toHaveLength(2);
                expect(RecordingWorker.instances).toHaveLength(2);
                qpdf.reply(warningReply, 32, 0);
                await next;
                expect(admission.snapshot()).toMatchObject({ active: 0, parkedResidentBytes: 176 * MIB });
                await vi.advanceTimersByTimeAsync(15_000);
                expect(qpdf.terminated).toBe(true);
                expect(admission.snapshot().parkedResidentBytes).toBe(0);
            }
        } finally {
            djvu.terminate();
        }
    });

    it('spends one deadline across aggregate waiting and worker execution', async () => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { runBrowserQpdfCommand } = await import('@app/platform/browser-api/browserQpdfEngineClient');
        const releaseOcr = await admission.acquire({ category: 'ocr', priority: 'batch' });
        const releasePageOps = await admission.acquire({ category: 'page-ops', priority: 'interactive' });
        const run = runBrowserQpdfCommand('check', Uint8Array.of(1), { timeoutMs: 100 });
        const rejected = expect(run).rejects.toMatchObject({ name: 'BrowserQpdfEngineTimeoutError', timeoutMs: 100 });
        expect(RecordingWorker.instances).toHaveLength(0);
        await vi.advanceTimersByTimeAsync(70);
        releaseOcr();
        await vi.advanceTimersByTimeAsync(0);
        const worker = RecordingWorker.instances[0]!;
        expect(worker.requests).toHaveLength(1);
        await vi.advanceTimersByTimeAsync(29);
        expect(worker.terminated).toBe(false);
        await vi.advanceTimersByTimeAsync(1);
        await rejected;
        expect(worker.terminated).toBe(true);
        expect(admission.snapshot()).toMatchObject({ active: 1, activeResidentBytes: 0, parkedResidentBytes: 0 });
        releasePageOps();
    });

    it('times out in the local queue without ending the active qpdf operation', async () => {
        const { runBrowserQpdfCommand } = await import('@app/platform/browser-api/browserQpdfEngineClient');
        const active = runBrowserQpdfCommand('check', Uint8Array.of(1));
        void active.catch(() => undefined);
        const worker = RecordingWorker.instances[0]!;
        const next = runBrowserQpdfCommand('check', Uint8Array.of(2), { timeoutMs: 100 });
        const settled = vi.fn();
        void next.then(() => settled('resolved'), settled);
        await vi.advanceTimersByTimeAsync(100);
        expect(settled).toHaveBeenCalledWith(expect.objectContaining({ name: 'BrowserQpdfEngineTimeoutError', timeoutMs: 100 }));
        expect(worker.requests).toHaveLength(1);
        expect(worker.terminated).toBe(false);
        worker.reply(warningReply, 64, 0);
        await expect(active).resolves.toEqual(warningReply);
        expect(worker.requests).toHaveLength(1);
    });

    it('reclaims qpdf after the reply when a queued combine needs its parked bytes', async () => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { runBrowserQpdfCommand } = await import('@app/platform/browser-api/browserQpdfEngineClient');
        const read = runBrowserQpdfCommand('check', Uint8Array.of(1));
        const qpdf = RecordingWorker.instances[0]!;
        const controller = new AbortController();
        const next = admission.acquireLane({
            category: 'pdf-image-combine',
            estimateBytes: 256 * MIB,
            priority: 'batch',
            signal: controller.signal,
        });
        void next.catch(() => undefined);
        expect(admission.snapshot()).toMatchObject({ active: 1, queuedBatch: 1 });

        try {
            qpdf.reply(warningReply, 176, 0);
            await expect(read).resolves.toEqual(warningReply);
            expect(qpdf.terminated).toBe(true);
            expect(admission.snapshot()).toMatchObject({ active: 1, queuedBatch: 0, parkedResidentBytes: 0 });
            (await next).release();
        } finally {
            controller.abort();
        }
    });

    it('aborts before copying a queued input or starting a worker', async () => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { runBrowserQpdfCommand } = await import('@app/platform/browser-api/browserQpdfEngineClient');
        const releaseOcr = await admission.acquire({ category: 'ocr', priority: 'batch' });
        const input = Uint8Array.of(0, 1, 0).subarray(1, 2);
        const copy = vi.spyOn(input, 'slice');
        const controller = new AbortController();
        const run = runBrowserQpdfCommand('lossless-rewrite', input, { priority: 'batch', signal: controller.signal });
        expect(admission.snapshot()).toMatchObject({ queuedBatch: 1, queuedInteractive: 0 });
        const rejected = expect(run).rejects.toMatchObject({ name: 'AbortError' });
        controller.abort();
        await rejected;
        releaseOcr();
        expect(copy).not.toHaveBeenCalled();
        expect(RecordingWorker.instances).toHaveLength(0);
        expect(admission.snapshot()).toMatchObject({ active: 0, queuedBatch: 0, parkedResidentBytes: 0 });
    });
});
