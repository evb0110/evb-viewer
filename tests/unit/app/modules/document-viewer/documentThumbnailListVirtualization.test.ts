// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    createDocumentThumbnailSourceHarness,
    installDocumentThumbnailListEnvironment,
    mountDocumentThumbnailList,
    restoreDocumentThumbnailListEnvironment,
    settleDocumentThumbnailList,
} from '@tests/helpers/document-viewer/documentThumbnailListHarness';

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

    it('defers thumbnail rasterization while main viewport scroll motion is active', async () => {
        const viewport = document.createElement('div');
        document.body.append(viewport);
        documentViewportScrollActivity.reset();
        documentViewportScrollActivity.markMotion(viewport);
        const harness = createDocumentThumbnailSourceHarness(200, '/scroll-defer.pdf');
        const mounted = mountDocumentThumbnailList(harness.source);
        try {
            await vi.advanceTimersByTimeAsync(50);
            expect(harness.renderCalls).toEqual([]);

            documentViewportScrollActivity.flushSettled(viewport);
            await settleDocumentThumbnailList();
            expect(harness.renderCalls.length).toBeGreaterThan(0);
        } finally {
            documentViewportScrollActivity.reset();
            mounted.unmount();
            viewport.remove();
        }
    });
});
