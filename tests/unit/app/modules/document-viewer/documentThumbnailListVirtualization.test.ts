// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { nextTick } from 'vue';
import {
    createDocumentThumbnailSourceHarness,
    documentThumbnailRow,
    installDocumentThumbnailListEnvironment,
    mountDocumentThumbnailList,
    restoreDocumentThumbnailListEnvironment,
    settleDocumentThumbnailList,
    triggerDocumentThumbnailResize,
} from '@tests/helpers/document-viewer/documentThumbnailListHarness';
import { DOCUMENT_THUMBNAIL_AUTO_FOLLOW_COOLDOWN_MS } from '@app/modules/document-viewer/thumbnails/documentThumbnailViewport';

import * as performanceProfileModule from '@app/utils/performanceProfile';
import { documentViewportScrollActivity } from '@app/modules/document-viewer/public';
import {
    THUMBNAIL_RENDER_OVERSCAN_PX_DEFAULT,
    THUMBNAIL_RENDER_OVERSCAN_PX_LOW_TIER,
    THUMBNAIL_VIRTUAL_OVERSCAN_PX_DEFAULT,
    THUMBNAIL_VIRTUAL_OVERSCAN_PX_LOW_TIER,
    resolveThumbnailOverscanMetrics,
} from '@app/modules/document-viewer/thumbnails/documentThumbnailRenderMetrics';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

beforeEach(installDocumentThumbnailListEnvironment);
afterEach(restoreDocumentThumbnailListEnvironment);

describe('DocumentThumbnailList virtualization', () => {
    it('keeps a 500-page source to a bounded mounted row count', async () => {
        const harness = createDocumentThumbnailSourceHarness(500, '/large.pdf');
        const { host } = mountDocumentThumbnailList(harness.source);
        await settleDocumentThumbnailList();

        const rows = host.querySelectorAll('[data-document-thumbnail-item]');
        expect(rows.length).toBeGreaterThan(0);
        expect(rows.length).toBeLessThan(30);
        expect(host.querySelectorAll('[data-thumbnail-page]').length).toBe(rows.length);

        // Every raster came from the thumbnail provider. A rail that fell back
        // to full-page renders would rasterize at viewer resolution, which is
        // the cost this bounded row count exists to avoid.
        expect(harness.renderCalls.length).toBeGreaterThan(0);
        expect(harness.pageRenderCalls).toEqual([]);
    });

    it('trims raster overscan and defers distant slot-shape sampling on low-tier hosts while leaving high-tier untouched', async () => {
        expect(resolveThumbnailOverscanMetrics(false)).toEqual({
            virtualOverscanPx: THUMBNAIL_VIRTUAL_OVERSCAN_PX_DEFAULT,
            renderOverscanPx: THUMBNAIL_RENDER_OVERSCAN_PX_DEFAULT,
        });
        expect(resolveThumbnailOverscanMetrics(true)).toEqual({
            virtualOverscanPx: THUMBNAIL_VIRTUAL_OVERSCAN_PX_LOW_TIER,
            renderOverscanPx: THUMBNAIL_RENDER_OVERSCAN_PX_LOW_TIER,
        });

        const highProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'high',
            hardwareConcurrency: 12,
            totalMemoryBytes: 32 * 1024 ** 3,
        });
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });

        const highSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(highProfile);
        const highHarness = createDocumentThumbnailSourceHarness(500, '/high.pdf');
        const highMounted = mountDocumentThumbnailList(highHarness.source, true, undefined, undefined, true);
        await settleDocumentThumbnailList();
        const highRenderCount = highHarness.renderCalls.length;
        // High tier keeps immediate slot-shape sampling even while documentOpening is true.
        expect(highHarness.metricsCalls).toContain(250);
        expect(highHarness.metricsCalls).toContain(500);
        highMounted.unmount();
        highSpy.mockRestore();

        const lowSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        const lowHarness = createDocumentThumbnailSourceHarness(500, '/low.pdf');
        const lowMounted = mountDocumentThumbnailList(lowHarness.source, true, undefined, undefined, true);
        await settleDocumentThumbnailList();

        // Low tier defers distant first/middle/last slot-shape sampling until opening page paint settles.
        expect(lowHarness.metricsCalls).toEqual([]);
        // Low tier trims thumbnail raster overscan compared to high tier while keeping visible thumbnails full-width.
        expect(lowHarness.renderCalls.length).toBeGreaterThan(0);
        expect(lowHarness.renderCalls.length).toBeLessThan(highRenderCount);
        expect(lowHarness.renderRequests[0]?.widthPx).toBe(highHarness.renderRequests[0]?.widthPx);

        // Once opening page paint settles, distant slot-shape sampling runs.
        lowMounted.setDeferSlotShapeSampling(false);
        await settleDocumentThumbnailList();
        expect(lowHarness.metricsCalls).toContain(1);
        expect(lowHarness.metricsCalls).toContain(250);
        expect(lowHarness.metricsCalls).toContain(500);
        lowMounted.unmount();
        lowSpy.mockRestore();
    });

    it('gates slot-shape sampling on rail activation when mounted hidden on another sidebar tab', async () => {
        const harness = createDocumentThumbnailSourceHarness(500, '/hidden-rail.pdf');
        const mounted = mountDocumentThumbnailList(harness.source, false);
        await settleDocumentThumbnailList();

        expect(harness.metricsCalls).toEqual([]);
        expect(harness.renderCalls).toEqual([]);

        mounted.setActive(true);
        await settleDocumentThumbnailList();
        expect(harness.metricsCalls).toContain(1);
        expect(harness.metricsCalls).toContain(250);
        expect(harness.metricsCalls).toContain(500);
        mounted.unmount();
    });

    it('defers thumbnail rasterization while main viewport scroll motion is active while still following currentPage live', async () => {
        const viewport = document.createElement('div');
        document.body.append(viewport);
        documentViewportScrollActivity.reset();
        const harness = createDocumentThumbnailSourceHarness(200, '/scroll-defer.pdf');
        const mounted = mountDocumentThumbnailList(harness.source);
        try {
            await settleDocumentThumbnailList();
            const initialCalls = harness.renderCalls.length;

            documentViewportScrollActivity.markMotion(viewport);
            mounted.setCurrentPage(40);
            await vi.advanceTimersByTimeAsync(50);

            // Follow updates scroll position immediately so previews stay synchronized with main scroll,
            // while rasterization stays paused until main scroll settles.
            const rail = mounted.host.querySelector<HTMLElement>('[data-document-thumbnail-rail]')!;
            expect(rail.scrollTop).toBeGreaterThan(0);
            expect(harness.renderCalls.length).toBe(initialCalls);

            documentViewportScrollActivity.flushSettled(viewport);
            await settleDocumentThumbnailList();
            expect(harness.renderCalls.length).toBeGreaterThan(initialCalls);
        } finally {
            documentViewportScrollActivity.reset();
            mounted.unmount();
            viewport.remove();
        }
    });

    it('updates row geometry live during resize drag without re-rendering or flashing placeholders, then reconciles once on release', async () => {
        const harness = createDocumentThumbnailSourceHarness(20, '/resize-live.pdf');
        const mounted = mountDocumentThumbnailList(harness.source);
        await settleDocumentThumbnailList();
        const initialCalls = harness.renderCalls.length;
        const row1Before = documentThumbnailRow(mounted.host, 1)!;
        const heightBefore = Number.parseFloat(row1Before.style.height);
        const canvasBefore = row1Before.querySelector('canvas');
        expect(canvasBefore).not.toBeNull();

        mounted.setResizing(true);
        await nextTick();
        const styleSpy = vi.spyOn(window, 'getComputedStyle');
        triggerDocumentThumbnailResize(mounted.host, 420);
        await vi.advanceTimersByTimeAsync(20);

        const row1Wide = documentThumbnailRow(mounted.host, 1)!;
        const heightWide = Number.parseFloat(row1Wide.style.height);
        expect(heightWide).toBeGreaterThan(heightBefore);
        // Existing canvas stays visible while widened during drag (zero placeholder flash).
        expect(row1Wide.querySelector('canvas')).toBe(canvasBefore);
        expect(row1Wide.querySelector('.document-thumbnail-list__placeholder')).toBeNull();
        // Rasterization stays paused during drag, and cached insets avoid per-frame getComputedStyle.
        expect(harness.renderCalls.length).toBe(initialCalls);
        expect(styleSpy).not.toHaveBeenCalled();

        // Narrowing immediately shrinks row height/stride so no stale vertical gap remains.
        triggerDocumentThumbnailResize(mounted.host, 160);
        await vi.advanceTimersByTimeAsync(20);
        const heightNarrow = Number.parseFloat(documentThumbnailRow(mounted.host, 1)!.style.height);
        expect(heightNarrow).toBeLessThan(heightBefore);
        expect(harness.renderCalls.length).toBe(initialCalls);

        // Releasing after widening reconciles once at the final wider width.
        triggerDocumentThumbnailResize(mounted.host, 420);
        await vi.advanceTimersByTimeAsync(20);
        mounted.setResizing(false);
        await settleDocumentThumbnailList();
        expect(harness.renderCalls.length).toBeGreaterThan(initialCalls);
        expect(harness.renderRequests.at(-1)?.widthPx).toBeGreaterThan(220);

        styleSpy.mockRestore();
        mounted.unmount();
    });

    it('ignores synthetic clamp scroll events for cooldown and catches up after a real manual cooldown expires', async () => {
        const harness = createDocumentThumbnailSourceHarness(120, '/follow-sync.pdf');
        const mounted = mountDocumentThumbnailList(harness.source);
        await settleDocumentThumbnailList();
        const rail = mounted.host.querySelector<HTMLElement>('[data-document-thumbnail-rail]')!;

        // A bare scroll event (such as browser scrollTop clamping) does not suppress follow.
        rail.scrollTop = 50;
        rail.dispatchEvent(new Event('scroll'));
        mounted.setCurrentPage(30);
        await settleDocumentThumbnailList();
        const page30ScrollTop = rail.scrollTop;
        expect(page30ScrollTop).toBeGreaterThan(500);

        // A genuine pointerdown starts the manual cooldown, suppressing immediate follow,
        // then catches up automatically when the cooldown expires if currentPage moved.
        rail.dispatchEvent(new Event('pointerdown', { bubbles: true }));
        mounted.setCurrentPage(60);
        await vi.advanceTimersByTimeAsync(100);
        expect(rail.scrollTop).toBe(page30ScrollTop);

        await vi.advanceTimersByTimeAsync(DOCUMENT_THUMBNAIL_AUTO_FOLLOW_COOLDOWN_MS);
        await settleDocumentThumbnailList();
        expect(rail.scrollTop).toBeGreaterThan(page30ScrollTop + 500);

        mounted.unmount();
    });
});
