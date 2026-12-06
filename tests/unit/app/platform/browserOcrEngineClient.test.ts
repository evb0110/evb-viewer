import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {createOcrPassInitKey, type TBrowserOcrEngineRequest} from '@contracts/browserOcrEngine';
import {OCR_LANGUAGE_MODEL_BYTES} from '@contracts/ocrLanguages';
import {encodePnm} from '@ocr-core/ppmRaster';

const MIB = 1024 ** 2;

class RecordingWorker extends EventTarget {
    public static instances: RecordingWorker[] = [];
    public readonly posts: {request: TBrowserOcrEngineRequest; transfer: Transferable[]}[] = [];
    public readonly terminate = vi.fn();

    public constructor() {
        super();
        RecordingWorker.instances.push(this);
    }

    public postMessage(request: TBrowserOcrEngineRequest, transfer: Transferable[]) {
        this.posts.push({request, transfer});
    }

    public reply(data: unknown) {
        this.dispatchEvent(new MessageEvent('message', {data}));
    }
}

function recognitionPayload(image = encodePnm(1, 1, 1, new Uint8Array(1))) {
    const model = {languages: ['eng'], models: ['eng'] as const, initVariables: []};
    const pass = {...model, models: [...model.models]};
    return {
        image,
        passes: [{...pass, initKey: createOcrPassInitKey(pass), runtime: {dpi: 300, hocrCharBoxes: false}, outputBase: '/work/test'}],
    };
}

const result = {passes: [{outputs: [new Uint8Array([65])], stderr: ''}]};

function recognitionReply(worker: RecordingWorker, residentMiB: number) {
    return {
        id: worker.posts.at(-1)!.request.id,
        ok: true,
        type: 'recognize',
        data: result,
        residentBytes: residentMiB * MIB,
        wasmMemoryBytes: 64 * MIB,
    };
}

describe('browser OCR worker memory and lifecycle', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.useFakeTimers();
        vi.stubGlobal('Worker', RecordingWorker);
        vi.stubGlobal('navigator', {hardwareConcurrency: 4, deviceMemory: 8, userAgent: 'Chrome'});
        vi.stubGlobal('crossOriginIsolated', false);
        RecordingWorker.instances = [];
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('charges two OCR lanes and their transfers, and admits foreground work only after idle termination', async () => {
        const {browserHeavyWorkerAdmission: admission} = await import('@app/platform/browser-api/browserWorkerAdmission');
        const {runBrowserOcrEngine} = await import('@app/platform/browser-api/browserOcrEngineClient');
        const backing = new Uint8Array(2 * MIB);
        const raster = encodePnm(1, 1, 1, new Uint8Array(1));
        backing.set(raster);
        const signal = new AbortController().signal;
        const first = runBrowserOcrEngine(recognitionPayload(backing.subarray(0, raster.length)), signal);
        const second = runBrowserOcrEngine(recognitionPayload(), signal);
        const [oldWorker, otherWorker] = RecordingWorker.instances as [RecordingWorker, RecordingWorker];
        const engineEstimate = 192 * MIB + 12 + OCR_LANGUAGE_MODEL_BYTES.eng * 3;
        expect(oldWorker.posts[0]?.transfer).toEqual([backing.buffer]);
        expect(admission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: {ocr: 2},
            activeResidentBytes: engineEstimate * 2 + backing.byteLength + raster.byteLength,
            parkedResidentBytes: 0,
        });

        const foreground = admission.acquireLane({category: 'qpdf', estimateBytes: 490 * MIB});
        expect(admission.snapshot().queuedInteractive).toBe(1);
        expect(oldWorker.terminate).not.toHaveBeenCalled();
        oldWorker.terminate.mockImplementation(() => {
            expect(admission.snapshot()).toMatchObject({
                activeByCategory: {ocr: 1, qpdf: 0},
                parkedResidentBytes: 100 * MIB,
                queuedInteractive: 1,
            });
        });
        oldWorker.reply(recognitionReply(oldWorker, 100));
        await expect(first).resolves.toEqual(result);
        const foregroundLease = await foreground;
        expect(oldWorker.terminate).toHaveBeenCalledOnce();
        expect(otherWorker.terminate).not.toHaveBeenCalled();
        expect(admission.snapshot()).toMatchObject({activeByCategory: {ocr: 1, qpdf: 1}, parkedResidentBytes: 0});

        otherWorker.reply(recognitionReply(otherWorker, 140));
        await expect(second).resolves.toEqual(result);
        expect(admission.snapshot()).toMatchObject({parkedLanes: 1, parkedResidentBytes: 140 * MIB});
        foregroundLease.release();
        const warm = runBrowserOcrEngine(recognitionPayload(), signal);
        expect(RecordingWorker.instances).toHaveLength(2);
        expect(admission.snapshot()).toMatchObject({activeByCategory: {ocr: 1}, parkedResidentBytes: 0});
        otherWorker.reply(recognitionReply(otherWorker, 80));
        await expect(warm).resolves.toEqual(result);
        expect(admission.snapshot().parkedResidentBytes).toBe(140 * MIB);
        await vi.advanceTimersByTimeAsync(60_000);
        expect(admission.snapshot().parkedResidentBytes).toBe(0);
    });

    it('keeps an unproven idle termination charged while a replacement runs', async () => {
        const {browserHeavyWorkerAdmission: admission} = await import('@app/platform/browser-api/browserWorkerAdmission');
        const {runBrowserOcrEngine} = await import('@app/platform/browser-api/browserOcrEngineClient');
        const signal = new AbortController().signal;
        const first = runBrowserOcrEngine(recognitionPayload(), signal);
        const [worker] = RecordingWorker.instances as [RecordingWorker];
        worker.reply(recognitionReply(worker, 100));
        await first;

        worker.terminate.mockImplementation(() => {
            throw new Error('termination proof missing');
        });
        const pressure = new AbortController();
        const blocked = admission.acquireLane({category: 'qpdf', estimateBytes: 720 * MIB, signal: pressure.signal});
        expect(worker.terminate).toHaveBeenCalledOnce();
        expect(admission.snapshot()).toMatchObject({queuedInteractive: 1, parkedResidentBytes: 100 * MIB});
        pressure.abort();
        await expect(blocked).rejects.toMatchObject({name: 'AbortError'});

        const replacement = runBrowserOcrEngine(recognitionPayload(), signal);
        const newWorker = RecordingWorker.instances[1]!;
        expect(admission.snapshot()).toMatchObject({activeByCategory: {ocr: 1}, parkedResidentBytes: 100 * MIB});
        newWorker.reply(recognitionReply(newWorker, 80));
        await replacement;
        await vi.advanceTimersByTimeAsync(60_000);
        expect(admission.snapshot()).toMatchObject({parkedLanes: 1, parkedResidentBytes: 100 * MIB});
    });

    it('cancels a memory-queued OCR without posting, then discards replies for a superseded request', async () => {
        const {browserHeavyWorkerAdmission: admission} = await import('@app/platform/browser-api/browserWorkerAdmission');
        const {runBrowserOcrEngine} = await import('@app/platform/browser-api/browserOcrEngineClient');
        const foreground = await admission.acquireLane({category: 'qpdf', estimateBytes: 500 * MIB});
        const queuedAbort = new AbortController();
        const queued = runBrowserOcrEngine(recognitionPayload(), queuedAbort.signal);
        expect(admission.snapshot().queuedBatch).toBe(1);
        expect(RecordingWorker.instances).toHaveLength(0);
        queuedAbort.abort();
        await expect(queued).rejects.toMatchObject({name: 'AbortError'});
        foreground.release();
        expect(admission.snapshot()).toMatchObject({active: 0, queuedBatch: 0});

        const publish = vi.fn();
        const supersededAbort = new AbortController();
        const superseded = runBrowserOcrEngine(recognitionPayload(), supersededAbort.signal).then(publish);
        const oldWorker = RecordingWorker.instances[0]!;
        const stale = recognitionReply(oldWorker, 400);
        supersededAbort.abort();
        const current = runBrowserOcrEngine(recognitionPayload(), new AbortController().signal).then(publish);
        const newWorker = RecordingWorker.instances[1]!;
        oldWorker.reply(stale);
        newWorker.reply(stale);
        await expect(superseded).rejects.toMatchObject({name: 'AbortError'});
        expect(oldWorker.terminate).toHaveBeenCalledOnce();
        expect(publish).not.toHaveBeenCalled();
        expect(admission.snapshot()).toMatchObject({activeByCategory: {ocr: 1}, parkedResidentBytes: 0});
        newWorker.reply(recognitionReply(newWorker, 80));
        await current;
        expect(publish).toHaveBeenCalledExactlyOnceWith(result);
        expect(admission.snapshot().parkedResidentBytes).toBe(80 * MIB);
    });

    it('preserves the browser preprocessing deadline, timeout text and abort reason', async () => {
        const {preprocessBrowserOcrRaster} = await import('@app/platform/browser-api/browserOcrEngineClient');
        const payload = {image: recognitionPayload().image, mode: 'clean' as const, dpi: 300};
        const stalled = preprocessBrowserOcrRaster(payload, new AbortController().signal);
        const timeout = expect(stalled).rejects.toThrow('OCR preprocessing did not finish within its time limit');
        await vi.advanceTimersByTimeAsync(179_999);
        const first = RecordingWorker.instances[0]!;
        expect(first.terminate).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        await timeout;
        expect(first.terminate).toHaveBeenCalledOnce();

        const controller = new AbortController();
        const slow = preprocessBrowserOcrRaster(payload, controller.signal);
        await vi.advanceTimersByTimeAsync(30_000);
        const second = RecordingWorker.instances[1]!;
        expect(second.terminate).not.toHaveBeenCalled();
        const reason = new DOMException('superseded preprocessing', 'AbortError');
        controller.abort(reason);
        await expect(slow).rejects.toBe(reason);
        expect(second.terminate).toHaveBeenCalledOnce();
    });
});
