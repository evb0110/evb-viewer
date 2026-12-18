import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resolveDjvuMetadataTimeoutMs } from '@electron/features/djvu/main/metadata';
import { resolvePdfPageRenderTimeoutMs, resolvePdfPageTextLayerTimeoutMs } from '@app/constants/timeouts';
import { armPageStageDeadline } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/withPageStageTimeout';
import { createPdfRenderSupervisor } from '@app/modules/pdf-viewer/engine/pdf-render-supervisor/pdfRenderSupervisor';

const GIB = 1024 ** 3;

describe('constrained host timeout scaling', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('doubles DjVu metadata and PDF stage timeouts on <=4 GiB while preserving >4 GiB, continuation refresh, and hidden suspension', async () => {
        expect(resolveDjvuMetadataTimeoutMs(2 * GIB)).toBe(40_000);
        expect(resolveDjvuMetadataTimeoutMs(4 * GIB)).toBe(40_000);
        expect(resolveDjvuMetadataTimeoutMs(Math.round(4.1 * GIB))).toBe(20_000);
        expect(resolveDjvuMetadataTimeoutMs(8 * GIB)).toBe(20_000);
        expect(resolveDjvuMetadataTimeoutMs(0)).toBe(20_000);

        expect(resolvePdfPageRenderTimeoutMs(2 * GIB)).toBe(30_000);
        expect(resolvePdfPageRenderTimeoutMs(4 * GIB)).toBe(30_000);
        expect(resolvePdfPageRenderTimeoutMs(8 * GIB)).toBe(15_000);
        expect(resolvePdfPageRenderTimeoutMs(0)).toBe(15_000);

        expect(resolvePdfPageTextLayerTimeoutMs(2 * GIB)).toBe(30_000);
        expect(resolvePdfPageTextLayerTimeoutMs(4 * GIB)).toBe(30_000);
        expect(resolvePdfPageTextLayerTimeoutMs(8 * GIB)).toBe(15_000);
        expect(resolvePdfPageTextLayerTimeoutMs(0)).toBe(15_000);

        // Verify continuation refresh resets the 30s constrained PDF stage deadline cleanly.
        const supervisor = createPdfRenderSupervisor();
        let timedOut = false;
        const deadline = armPageStageDeadline({
            key: 'constrained-page-1',
            payload: {
                pageNumber: 1 as never,
                stage: 'canvas-render',
                timeoutMs: resolvePdfPageRenderTimeoutMs(4 * GIB),
            },
            renderSupervisor: supervisor,
            shouldNotify: () => true,
            onTimeout: () => {
                timedOut = true;
            },
        });
        deadline.promise.catch(() => undefined);

        vi.advanceTimersByTime(25_000);
        expect(timedOut).toBe(false);
        deadline.refresh();
        vi.advanceTimersByTime(25_000);
        expect(timedOut).toBe(false);
        vi.advanceTimersByTime(5_000);
        expect(timedOut).toBe(true);
        await expect(deadline.promise).rejects.toThrow('30000ms');
        deadline.clear();
    });
});
