import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createOcrPassInitKey, type TBrowserOcrEngineRequest, type TBrowserOcrImage } from '@contracts/browserOcrEngine';
import { OCR_LANGUAGE_MODEL_BYTES } from '@contracts/ocrLanguages';
import { encodePnm } from '@ocr-core/ppmRaster';

const MIB = 1024 ** 2;

class RecordingWorker extends EventTarget {
    public static instances: RecordingWorker[] = [];
    public readonly posts: { request: TBrowserOcrEngineRequest; transfer: Transferable[] }[] = [];
    public readonly terminate = vi.fn();

    public constructor() {
        super();
        RecordingWorker.instances.push(this);
    }

    public postMessage(request: TBrowserOcrEngineRequest, transfer: Transferable[]) {
        this.posts.push({ request, transfer });
    }

    public reply(data: unknown) {
        this.dispatchEvent(new MessageEvent('message', { data }));
    }
}

function recognitionPayload(image: TBrowserOcrImage = encodePnm(1, 1, 1, new Uint8Array(1))) {
    const model = { languages: ['eng'], models: ['eng'] as const, initVariables: [] };
    const pass = { ...model, models: [...model.models] };
    return {
        image,
        passes: [{ ...pass, initKey: createOcrPassInitKey(pass), runtime: { dpi: 300, hocrCharBoxes: false }, outputBase: '/work/test' }],
    };
}

const result = { passes: [{ outputs: [new Uint8Array([65])], stderr: '' }] };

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
        vi.stubGlobal('navigator', { hardwareConcurrency: 4, deviceMemory: 8, userAgent: 'Chrome' });
        vi.stubGlobal('crossOriginIsolated', false);
        RecordingWorker.instances = [];
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('charges two OCR lanes and their transfers, and admits foreground work only after idle termination', async () => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { runBrowserOcrEngine } = await import('@app/platform/browser-api/browserOcrEngineClient');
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
            activeByCategory: { ocr: 2 },
            activeResidentBytes: engineEstimate * 2 + backing.byteLength + raster.byteLength,
            parkedResidentBytes: 0,
        });

        const foreground = admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 490 * MIB });
        expect(admission.snapshot().queuedInteractive).toBe(1);
        expect(oldWorker.terminate).not.toHaveBeenCalled();
        oldWorker.terminate.mockImplementation(() => {
            expect(admission.snapshot()).toMatchObject({
                activeByCategory: { ocr: 1, 'panel-prewarm': 0 },
                parkedResidentBytes: 100 * MIB,
                queuedInteractive: 1,
            });
        });
        oldWorker.reply(recognitionReply(oldWorker, 100));
        await expect(first).resolves.toEqual(result);
        const foregroundLease = await foreground;
        expect(oldWorker.terminate).toHaveBeenCalledOnce();
        expect(otherWorker.terminate).not.toHaveBeenCalled();
        expect(admission.snapshot()).toMatchObject({ activeByCategory: { ocr: 1, 'panel-prewarm': 1 }, parkedResidentBytes: 0 });

        otherWorker.reply(recognitionReply(otherWorker, 140));
        await expect(second).resolves.toEqual(result);
        expect(admission.snapshot()).toMatchObject({ parkedLanes: 1, parkedResidentBytes: 140 * MIB });
        foregroundLease.release();
        const warm = runBrowserOcrEngine(recognitionPayload(), signal);
        expect(RecordingWorker.instances).toHaveLength(2);
        expect(admission.snapshot()).toMatchObject({ activeByCategory: { ocr: 1 }, parkedResidentBytes: 0 });
        otherWorker.reply(recognitionReply(otherWorker, 80));
        await expect(warm).resolves.toEqual(result);
        expect(admission.snapshot().parkedResidentBytes).toBe(140 * MIB);
        await vi.advanceTimersByTimeAsync(60_000);
        expect(admission.snapshot().parkedResidentBytes).toBe(0);
    });

    it('keeps an unproven idle termination charged while a replacement runs', async () => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { runBrowserOcrEngine } = await import('@app/platform/browser-api/browserOcrEngineClient');
        const signal = new AbortController().signal;
        const first = runBrowserOcrEngine(recognitionPayload(), signal);
        const [worker] = RecordingWorker.instances as [RecordingWorker];
        worker.reply(recognitionReply(worker, 100));
        await first;

        worker.terminate.mockImplementation(() => {
            throw new Error('termination proof missing');
        });
        const pressure = new AbortController();
        const blocked = admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 720 * MIB, signal: pressure.signal });
        expect(worker.terminate).toHaveBeenCalledOnce();
        expect(admission.snapshot()).toMatchObject({ queuedInteractive: 1, parkedResidentBytes: 100 * MIB });
        pressure.abort();
        await expect(blocked).rejects.toMatchObject({ name: 'AbortError' });

        const replacement = runBrowserOcrEngine(recognitionPayload(), signal);
        const newWorker = RecordingWorker.instances[1]!;
        expect(admission.snapshot()).toMatchObject({ activeByCategory: { ocr: 1 }, parkedResidentBytes: 100 * MIB });
        newWorker.reply(recognitionReply(newWorker, 80));
        await replacement;
        await vi.advanceTimersByTimeAsync(60_000);
        expect(admission.snapshot()).toMatchObject({ parkedLanes: 1, parkedResidentBytes: 100 * MIB });
    });

    it('cancels a memory-queued OCR without posting, then discards replies for a superseded request', async () => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { runBrowserOcrEngine } = await import('@app/platform/browser-api/browserOcrEngineClient');
        const foreground = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 500 * MIB });
        const queuedAbort = new AbortController();
        const queued = runBrowserOcrEngine(recognitionPayload(), queuedAbort.signal);
        expect(admission.snapshot().queuedBatch).toBe(1);
        expect(RecordingWorker.instances).toHaveLength(0);
        queuedAbort.abort();
        await expect(queued).rejects.toMatchObject({ name: 'AbortError' });
        foreground.release();
        expect(admission.snapshot()).toMatchObject({ active: 0, queuedBatch: 0 });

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
        await expect(superseded).rejects.toMatchObject({ name: 'AbortError' });
        expect(oldWorker.terminate).toHaveBeenCalledOnce();
        expect(publish).not.toHaveBeenCalled();
        expect(admission.snapshot()).toMatchObject({ activeByCategory: { ocr: 1 }, parkedResidentBytes: 0 });
        newWorker.reply(recognitionReply(newWorker, 80));
        await current;
        expect(publish).toHaveBeenCalledExactlyOnceWith(result);
        expect(admission.snapshot().parkedResidentBytes).toBe(80 * MIB);
    });

    it('preserves the browser preprocessing deadline, timeout text and abort reason', async () => {
        const { preprocessBrowserOcrRaster } = await import('@app/platform/browser-api/browserOcrEngineClient');
        const payload = { image: recognitionPayload().image, mode: 'clean' as const, dpi: 300 };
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

    it('defers copyBrowserOcrImage behind worker memory admission, skips copies on queued abort, and cleans up mid-copy aborts', async () => {
        const makeBitmap = () => {
            const bitmap = {
                width: 100,
                height: 100,
                close: vi.fn(),
            };
            return bitmap as unknown as ImageBitmap;
        };
        const clonedBitmaps: Array<{ close: ReturnType<typeof vi.fn> }> = [];
        let pendingBitmapDeferred: ReturnType<typeof Promise.withResolvers<ImageBitmap>> | null = null;
        const createImageBitmapMock = vi.fn(async () => {
            if (pendingBitmapDeferred !== null) {
                return pendingBitmapDeferred.promise;
            }
            const copy = makeBitmap();
            clonedBitmaps.push(copy as unknown as { close: ReturnType<typeof vi.fn> });
            return copy;
        });
        vi.stubGlobal('createImageBitmap', createImageBitmapMock);

        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { runBrowserOcrEngine } = await import('@app/platform/browser-api/browserOcrEngineClient');

        // Block OCR admission with foreground memory reservation.
        const foreground = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 500 * MIB });
        const sourceTile = makeBitmap();
        const tiledImage = { width: 100, height: 100, tiles: [sourceTile] };

        // 1. Queued request does NOT copy the bitmap while waiting for admission, and aborting it performs zero copies.
        const queuedAbort = new AbortController();
        const queued = runBrowserOcrEngine(recognitionPayload(tiledImage), queuedAbort.signal, { copyImage: true });
        expect(admission.snapshot().queuedBatch).toBe(1);
        expect(createImageBitmapMock).not.toHaveBeenCalled();
        queuedAbort.abort();
        await expect(queued).rejects.toMatchObject({ name: 'AbortError' });
        expect(createImageBitmapMock).not.toHaveBeenCalled();
        expect(sourceTile.close as ReturnType<typeof vi.fn>).not.toHaveBeenCalled();

        // 2. A second queued request copies ONLY after foreground releases and admission grants a lane.
        const admittedAbort = new AbortController();
        const admittedPromise = runBrowserOcrEngine(recognitionPayload(tiledImage), admittedAbort.signal, { copyImage: true });
        expect(admission.snapshot().queuedBatch).toBe(1);
        expect(createImageBitmapMock).not.toHaveBeenCalled();

        foreground.release();
        for (let tick = 0; tick < 8; tick += 1) {
            await Promise.resolve();
        }
        expect(RecordingWorker.instances).toHaveLength(1);
        expect(createImageBitmapMock).toHaveBeenCalledOnce();
        const worker = RecordingWorker.instances[0]!;
        expect(worker.posts[0]?.transfer).toEqual([clonedBitmaps[0]]);
        expect(sourceTile.close as ReturnType<typeof vi.fn>).not.toHaveBeenCalled();
        worker.reply(recognitionReply(worker, 90));
        await expect(admittedPromise).resolves.toEqual(result);

        // 3. Aborting mid-copy on a multi-tile image immediately closes already-cloned tiles,
        // skips remaining tiles, keeps the admission charge until the single in-flight clone closes,
        // and settles the lane cleanly once that clone is closed.
        const tile1 = makeBitmap();
        const tile2 = makeBitmap();
        const tile3 = makeBitmap();
        const multiTileImage = { width: 100, height: 300, tiles: [tile1, tile2, tile3] };
        const firstTileCopy = makeBitmap();
        pendingBitmapDeferred = Promise.withResolvers<ImageBitmap>();
        let callIndex = 0;
        createImageBitmapMock.mockImplementation(async () => {
            callIndex += 1;
            if (callIndex === 1) {
                return firstTileCopy;
            }
            return pendingBitmapDeferred!.promise;
        });
        const midCopyAbort = new AbortController();
        const midCopyPromise = runBrowserOcrEngine(recognitionPayload(multiTileImage), midCopyAbort.signal, { copyImage: true });
        for (let tick = 0; tick < 8; tick += 1) {
            await Promise.resolve();
        }
        expect(callIndex).toBe(2);
        midCopyAbort.abort();
        // Completed clone for tile 1 is closed immediately; tile 3 is never started;
        // admission stays held while tile 2's in-flight clone has not settled yet.
        expect(firstTileCopy.close as ReturnType<typeof vi.fn>).toHaveBeenCalledOnce();
        expect(callIndex).toBe(2);
        expect(admission.snapshot().activeByCategory.ocr).toBe(1);

        const lateCopy = makeBitmap();
        pendingBitmapDeferred.resolve(lateCopy);
        await expect(midCopyPromise).rejects.toMatchObject({ name: 'AbortError' });
        expect(lateCopy.close as ReturnType<typeof vi.fn>).toHaveBeenCalledOnce();
        expect(admission.snapshot().activeByCategory.ocr).toBe(0);
        expect(sourceTile.close as ReturnType<typeof vi.fn>).not.toHaveBeenCalled();
    });

    it('reuses a 1-lane canonical raster across passes, releases/takes cleanly, and reports lost raster after WASM heap recycle', async () => {
        vi.stubGlobal('navigator', { hardwareConcurrency: 4, deviceMemory: 4, userAgent: 'Chrome' });
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const {
            BrowserOcrCanonicalRasterLostError,
            getBrowserOcrRecognizeLaneCount,
            releaseBrowserOcrCanonicalRaster,
            runBrowserOcrEngine,
            takeBrowserOcrCanonicalRaster,
        } = await import('@app/platform/browser-api/browserOcrEngineClient');

        expect(getBrowserOcrRecognizeLaneCount()).toBe(1);
        const signal = new AbortController().signal;
        const raster = encodePnm(10, 10, 3, new Uint8Array(10 * 10 * 3).fill(200));

        // Pass 1 transfers the backing once with retainRasterId.
        const pass1 = runBrowserOcrEngine({ ...recognitionPayload(raster), retainRasterId: 'page-1-r1' }, signal, { copyImage: false });
        const worker = RecordingWorker.instances[0]!;
        expect(worker.posts[0]?.transfer).toEqual([raster.buffer]);
        worker.reply(recognitionReply(worker, 120));
        await expect(pass1).resolves.toEqual(result);

        // Pass 2 reuses cachedRasterId with zero transfer bytes on the same worker!
        const pass2 = runBrowserOcrEngine({ cachedRasterId: 'page-1-r1', passes: recognitionPayload().passes }, signal);
        expect(worker.posts[1]?.transfer).toEqual([]);
        expect(worker.posts[1]?.request.payload).toMatchObject({ cachedRasterId: 'page-1-r1' });
        worker.reply({
            ...recognitionReply(worker, 180),
            retainedRasterBytes: 90 * MIB,
        });
        await expect(pass2).resolves.toEqual(result);
        expect(admission.snapshot().parkedResidentBytes).toBe(270 * MIB);

        // Releasing the canonical raster sends a release-raster control message to the warm worker
        // and immediately drops the parked resident charge back to the engine's 180 MiB peak.
        releaseBrowserOcrCanonicalRaster('page-1-r1');
        expect(admission.snapshot().parkedResidentBytes).toBe(180 * MIB);
        expect(worker.posts.at(-1)?.request).toEqual({
            type: 'release-raster',
            payload: { rasterId: 'page-1-r1' },
        });
        expect(worker.terminate).not.toHaveBeenCalled();

        // Asking for a released canonical raster throws BrowserOcrCanonicalRasterLostError.
        await expect(
            runBrowserOcrEngine({ cachedRasterId: 'page-1-r1', passes: recognitionPayload().passes }, signal),
        ).rejects.toBeInstanceOf(BrowserOcrCanonicalRasterLostError);

        // When WASM heap exceeds the recycle cap, the worker recycles immediately and cachedRasterId reports lost cleanly.
        const bigRaster = encodePnm(10, 10, 3, new Uint8Array(10 * 10 * 3).fill(190));
        const bigPass = runBrowserOcrEngine({ ...recognitionPayload(bigRaster), retainRasterId: 'page-big-r1' }, signal, {
            copyImage: false,
        });
        worker.reply({
            id: worker.posts.at(-1)!.request.id,
            ok: true,
            type: 'recognize',
            data: result,
            residentBytes: 420 * MIB,
            wasmMemoryBytes: 420 * MIB,
        });
        await expect(bigPass).resolves.toEqual(result);
        expect(worker.terminate).toHaveBeenCalledOnce();
        await expect(
            runBrowserOcrEngine({ cachedRasterId: 'page-big-r1', passes: recognitionPayload().passes }, signal),
        ).rejects.toBeInstanceOf(BrowserOcrCanonicalRasterLostError);

        // Take transfers canonical PPM back and clears the slot on the replacement worker.
        const raster2 = encodePnm(8, 8, 3, new Uint8Array(8 * 8 * 3).fill(180));
        const pass3 = runBrowserOcrEngine({ ...recognitionPayload(raster2), retainRasterId: 'page-2-r2' }, signal, { copyImage: false });
        const worker2 = RecordingWorker.instances[1]!;
        worker2.reply(recognitionReply(worker2, 120));
        await expect(pass3).resolves.toEqual(result);

        const takePromise = takeBrowserOcrCanonicalRaster('page-2-r2', signal);
        const takePost = worker2.posts.at(-1)!;
        expect(takePost.request.type).toBe('take-raster');
        worker2.reply({
            id: takePost.request.id,
            ok: true,
            type: 'take-raster',
            data: { image: raster2 },
            residentBytes: 120 * MIB,
            wasmMemoryBytes: 64 * MIB,
        });
        await expect(takePromise).resolves.toBe(raster2);
        expect(admission.snapshot().activeByCategory.ocr).toBe(0);
    });

    it('scales OCR heap recycle cap and prep concurrency by reported device memory on phones and desktops', async () => {
        const {
            BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_DEFAULT,
            BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY,
            BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_MOBILE,
            resolveBrowserOcrWasmHeapRecycleBytes,
        } = await import('@app/platform/browser-api/browserOcrEngineClient');
        const { resolveBrowserOcrPrepConcurrency } = await import('@app/platform/browser-api/browserOcrJob');

        // High-RAM phone (deviceMemory: 8) uses the default 512 MiB cap and scales prep concurrency.
        expect(resolveBrowserOcrWasmHeapRecycleBytes({ mobile: true, lowMemory: false, deviceMemory: 8 })).toBe(
            BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_DEFAULT,
        );
        expect(resolveBrowserOcrPrepConcurrency({ mobile: true, lowMemory: false, deviceMemory: 8, hardwareConcurrency: 8 })).toBe(4);
        // Unknown-RAM or <=4 GB phones stay on the mobile cap and minimum prep concurrency.
        expect(resolveBrowserOcrWasmHeapRecycleBytes({ mobile: true, lowMemory: false, deviceMemory: undefined })).toBe(
            BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_MOBILE,
        );
        expect(resolveBrowserOcrWasmHeapRecycleBytes({ mobile: true, lowMemory: true, deviceMemory: 4 })).toBe(
            BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_MOBILE,
        );
        expect(resolveBrowserOcrPrepConcurrency({ mobile: true, lowMemory: true, deviceMemory: 4, hardwareConcurrency: 8 })).toBe(2);
        // Low-RAM desktop uses the low-memory cap and minimum prep concurrency.
        expect(resolveBrowserOcrWasmHeapRecycleBytes({ mobile: false, lowMemory: true, deviceMemory: 4 })).toBe(
            BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY,
        );
        expect(resolveBrowserOcrPrepConcurrency({ mobile: false, lowMemory: true, deviceMemory: 4, hardwareConcurrency: 8 })).toBe(2);
    });
});
