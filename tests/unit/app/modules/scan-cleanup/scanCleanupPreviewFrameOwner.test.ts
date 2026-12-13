// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, shallowRef } from 'vue';
import type { IScanCleanupPreviewResult, TScanCleanupOutputHalf } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { useScanCleanupPreviewFrameOwner } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewFrameOwner';
import {
    createScanCleanupPreviewCache,
    SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR,
} from '@app/modules/scan-cleanup/runtime/createScanCleanupPreviewCache';

let nextUrl = 0;
const liveUrls = new Set<string>();

const TRANSITION_ZERO = 'page-2:threshold-0';
const TRANSITION_PLUS_TWO = 'page-2:threshold-2';

function cacheKey(transition: string, validity = 'settled') {
    return `${transition}${SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR}${validity}`;
}

function splitResult(pageNumber: number, pixelByte = pageNumber): IScanCleanupPreviewResult {
    return {
        pageNumber,
        totalPages: 10,
        rawImageData: new Uint8Array([pixelByte]),
        outputs: (['left', 'right'] as const).map((half) => ({
            imageData: new Uint8Array([pixelByte]),
            metadata: { half, canvasPolicy: 'matched' },
        })),
    } as unknown as IScanCleanupPreviewResult;
}

function mountOwner() {
    const result = shallowRef<IScanCleanupPreviewResult | null>(null);
    const held = shallowRef(false);
    const transitionKey = shallowRef<string | undefined>(undefined);
    const resultCurrent = shallowRef(true);
    const settled = shallowRef(true);
    let owner!: ReturnType<typeof useScanCleanupPreviewFrameOwner<{ resultCurrent: boolean; settled: boolean }>>;
    const app = createApp(
        defineComponent({
            setup() {
                owner = useScanCleanupPreviewFrameOwner({
                    result,
                    rawResult: () => null,
                    captureFramePresentation: () => ({
                        resultCurrent: resultCurrent.value,
                        settled: settled.value,
                    }),
                    presentationTransitionKey: transitionKey,
                    frameIsSettled: (presentation) => presentation.resultCurrent && presentation.settled,
                    holdPresented: held,
                });
                return () => h('div');
            },
        }),
    );
    app.mount(document.createElement('div'));
    const loadIncoming = () => {
        for (const { half, url } of owner.incomingPixels.value) {
            owner.loadIncomingPixel(half, url);
        }
    };
    const presentedPage = () => owner.presentedFrame.value?.result.pageNumber ?? null;
    const isEditableCurrent = () =>
        resultCurrent.value &&
        owner.presentedFrameCurrent.value &&
        (transitionKey.value === undefined || owner.presentedFrame.value?.transitionKey === transitionKey.value);
    return { app, held, isEditableCurrent, loadIncoming, owner, presentedPage, result, resultCurrent, settled, transitionKey };
}

function expectDisplayedFrame(
    owner: ReturnType<typeof mountOwner>['owner'],
    expectedResult: IScanCleanupPreviewResult,
    expectedTransitionKey: string,
) {
    expect(owner.presentedFrame.value?.result).toBe(expectedResult);
    expect(owner.presentedFrame.value?.transitionKey).toBe(expectedTransitionKey);
    expect(Object.keys(owner.presentedFrame.value?.urls ?? {})).toEqual(['left', 'right']);
    expect([...liveUrls]).toEqual(Object.values(owner.presentedFrame.value!.urls));
}

describe('scan cleanup preview frame owner', () => {
    beforeEach(() => {
        nextUrl = 0;
        liveUrls.clear();
        vi.spyOn(URL, 'createObjectURL').mockImplementation(() => {
            const url = `blob:frame-${String((nextUrl += 1))}`;
            liveUrls.add(url);
            return url;
        });
        vi.spyOn(URL, 'revokeObjectURL').mockImplementation((url) => {
            liveUrls.delete(url);
        });
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('decodes at most one incoming split frame beside the presented one', async () => {
        const { app, loadIncoming, owner, presentedPage, result } = mountOwner();
        result.value = splitResult(1);
        await nextTick();
        expect(presentedPage()).toBe(1);
        for (const pageNumber of [2, 3, 4]) {
            result.value = splitResult(pageNumber);
            await nextTick();
            expect(liveUrls.size).toBe(4);
        }
        expect(presentedPage()).toBe(1);
        expect(owner.incomingPixels.value.map(({ half }) => half)).toEqual(['left', 'right']);

        loadIncoming();
        expect(presentedPage()).toBe(4);
        expect(owner.incomingPixels.value).toEqual([]);
        expect([...liveUrls]).toEqual(Object.values(owner.presentedFrame.value!.urls));

        app.unmount();
        expect(liveUrls.size).toBe(0);
    });

    it('keeps the presented frame through a drag and presents the latest loaded one after it', async () => {
        const { held, loadIncoming, owner, presentedPage, result } = mountOwner();
        result.value = splitResult(1);
        await nextTick();
        const dragged = owner.presentedFrame.value!.urls;
        held.value = true;
        await nextTick();

        result.value = splitResult(2);
        await nextTick();
        loadIncoming();
        result.value = splitResult(3);
        await nextTick();
        loadIncoming();
        expect(presentedPage()).toBe(1);
        expect(owner.presentedFrame.value!.urls).toBe(dragged);
        expect(liveUrls.size).toBe(4);

        held.value = false;
        await nextTick();
        expect(presentedPage()).toBe(3);
        expect(liveUrls.size).toBe(2);
    });

    it('drops an incoming frame that fails to decode and keeps the presented one', async () => {
        const { owner, presentedPage, result } = mountOwner();
        result.value = splitResult(1);
        await nextTick();
        result.value = splitResult(2);
        await nextTick();
        const [failed] = owner.incomingPixels.value as Array<{ half: TScanCleanupOutputHalf; url: string }>;
        owner.failIncomingPixel(failed!.half, failed!.url);

        expect(presentedPage()).toBe(1);
        expect(owner.cleanedFrameError.value).not.toBe('');
        expect(liveUrls.size).toBe(2);
    });

    it('stays editable when restoring cached threshold 0 -> +2 -> 0 before +2 replies while rejecting same-key stale replans', async () => {
        const cache = createScanCleanupPreviewCache();
        const keyZero = cacheKey(TRANSITION_ZERO);
        const resultZero = splitResult(2, 10);
        cache.set(keyZero, resultZero);

        const { app, isEditableCurrent, loadIncoming, owner, result, resultCurrent, transitionKey } = mountOwner();
        try {
            result.value = resultZero;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();
            expect(isEditableCurrent()).toBe(true);
            expectDisplayedFrame(owner, resultZero, TRANSITION_ZERO);

            // Threshold moves 0 -> +2 while +2 has not replied, then restores +2 -> 0 from cache.
            resultCurrent.value = false;
            await nextTick();
            expect(isEditableCurrent()).toBe(false);

            resultCurrent.value = true;
            result.value = cache.get(keyZero)!;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();
            loadIncoming();

            expect(isEditableCurrent()).toBe(true);
            expect(owner.incomingPixels.value).toEqual([]);
            expectDisplayedFrame(owner, resultZero, TRANSITION_ZERO);

            // A different result on the same pinned transition key is still rejected.
            result.value = splitResult(2, 99);
            await nextTick();
            loadIncoming();
            expect(isEditableCurrent()).toBe(false);
            expect(owner.incomingPixels.value).toEqual([]);
            expectDisplayedFrame(owner, resultZero, TRANSITION_ZERO);
        } finally {
            app.unmount();
        }
    });

    it('restores cached threshold 0 while +2 is awaiting decode and still rejects same-key stale replans', async () => {
        const cache = createScanCleanupPreviewCache();
        const keyZero = cacheKey(TRANSITION_ZERO);
        const resultZero = splitResult(2, 10);
        const resultPlusTwo = splitResult(2, 20);
        cache.set(keyZero, resultZero);

        const { app, isEditableCurrent, loadIncoming, owner, result, transitionKey } = mountOwner();
        try {
            result.value = resultZero;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();

            // +2 arrives and starts decoding off-screen while 0 remains displayed.
            result.value = resultPlusTwo;
            transitionKey.value = TRANSITION_PLUS_TWO;
            await nextTick();
            expect(isEditableCurrent()).toBe(false);
            expect(owner.presentedFrame.value?.result).toBe(resultZero);
            expect(owner.incomingPixels.value.map(({ half }) => half)).toEqual(['left', 'right']);

            // User restores 0 from cache before +2 finishes decoding.
            result.value = cache.get(keyZero)!;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();
            loadIncoming();

            expect(isEditableCurrent()).toBe(true);
            expect(owner.incomingPixels.value).toEqual([]);
            expectDisplayedFrame(owner, resultZero, TRANSITION_ZERO);

            // Pin protection remains committed after the restored frame settles.
            result.value = splitResult(2, 99);
            await nextTick();
            loadIncoming();
            expect(isEditableCurrent()).toBe(false);
            expect(owner.incomingPixels.value).toEqual([]);
            expectDisplayedFrame(owner, resultZero, TRANSITION_ZERO);
        } finally {
            app.unmount();
        }
    });

    it('keeps a restored provisional frame pin open so the first settled frame still commits', async () => {
        const cache = createScanCleanupPreviewCache();
        const keyZeroProv = cacheKey(TRANSITION_ZERO, 'provisional');
        const resultZeroProv = splitResult(2, 11);
        const resultPlusTwoProv = splitResult(2, 21);
        cache.set(keyZeroProv, resultZeroProv);

        const { app, isEditableCurrent, loadIncoming, owner, result, settled, transitionKey } = mountOwner();
        try {
            settled.value = false;
            result.value = resultZeroProv;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();

            // Provisional +2 enters incoming decode, then user restores provisional 0 from cache.
            result.value = resultPlusTwoProv;
            transitionKey.value = TRANSITION_PLUS_TWO;
            await nextTick();
            expect(owner.incomingPixels.value).toHaveLength(2);

            result.value = cache.get(keyZeroProv)!;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();
            loadIncoming();
            expect(isEditableCurrent()).toBe(true);
            expectDisplayedFrame(owner, resultZeroProv, TRANSITION_ZERO);

            // Detection settles: the first settled frame for threshold 0 must still commit.
            settled.value = true;
            const resultZeroSettled = splitResult(2, 12);
            result.value = resultZeroSettled;
            await nextTick();
            expect(isEditableCurrent()).toBe(false);
            expect(owner.incomingPixels.value).toHaveLength(2);

            loadIncoming();
            expect(isEditableCurrent()).toBe(true);
            expect(owner.incomingPixels.value).toEqual([]);
            expectDisplayedFrame(owner, resultZeroSettled, TRANSITION_ZERO);
        } finally {
            app.unmount();
        }
    });

    it('decodes restored cached threshold 0 before marking it current after +2 has committed', async () => {
        const cache = createScanCleanupPreviewCache();
        const keyZero = cacheKey(TRANSITION_ZERO);
        const resultZero = splitResult(2, 10);
        const resultPlusTwo = splitResult(2, 20);
        cache.set(keyZero, resultZero);

        const { app, isEditableCurrent, loadIncoming, owner, result, transitionKey } = mountOwner();
        try {
            result.value = resultZero;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();

            // +2 renders and commits as the displayed frame.
            result.value = resultPlusTwo;
            transitionKey.value = TRANSITION_PLUS_TWO;
            await nextTick();
            loadIncoming();
            expect(isEditableCurrent()).toBe(true);
            expectDisplayedFrame(owner, resultPlusTwo, TRANSITION_PLUS_TWO);

            // Restoring 0 must decode off-screen before becoming current.
            result.value = cache.get(keyZero)!;
            transitionKey.value = TRANSITION_ZERO;
            await nextTick();
            expect(isEditableCurrent()).toBe(false);
            expect(owner.presentedFrame.value?.result).toBe(resultPlusTwo);
            expect(owner.incomingPixels.value).toHaveLength(2);

            loadIncoming();
            expect(isEditableCurrent()).toBe(true);
            expect(owner.incomingPixels.value).toEqual([]);
            expectDisplayedFrame(owner, resultZero, TRANSITION_ZERO);
        } finally {
            app.unmount();
        }
    });
});
