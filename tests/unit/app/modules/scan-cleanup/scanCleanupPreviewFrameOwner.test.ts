// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, shallowRef } from 'vue';
import type { IScanCleanupPreviewResult, TScanCleanupOutputHalf } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { useScanCleanupPreviewFrameOwner } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewFrameOwner';

let nextUrl = 0;
const liveUrls = new Set<string>();

function splitResult(pageNumber: number): IScanCleanupPreviewResult {
    return {
        pageNumber,
        totalPages: 10,
        outputs: (['left', 'right'] as const).map((half) => ({
            imageData: new Uint8Array([pageNumber]),
            metadata: { half, canvasPolicy: 'matched' },
        })),
    } as unknown as IScanCleanupPreviewResult;
}

function mountOwner() {
    const result = shallowRef<IScanCleanupPreviewResult | null>(null);
    const held = shallowRef(false);
    let owner!: ReturnType<typeof useScanCleanupPreviewFrameOwner>;
    const app = createApp(
        defineComponent({
            setup() {
                owner = useScanCleanupPreviewFrameOwner({
                    result,
                    rawResult: () => null,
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
    return { app, held, loadIncoming, owner, presentedPage, result };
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
});
