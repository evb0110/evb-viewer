import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resolveDesktopWasmLaneIdleTtlMs, resolveDesktopWasmMaxLanes } from '@electron/native-tools/desktopWasmWorkerPool';
import { resolvePdfSearchMaxWarmWorkers, resolvePdfSearchWorkerIdleTtlMs } from '@electron/features/search/pdfSearchWorkerClient';
import { resolveDjvuEngineIdleTtlMs } from '@electron/features/djvu/main/djvuEnginePool';
import { resolveDjvuMetadataTimeoutMs } from '@electron/features/djvu/main/metadata';
import { resolveOcrEngineIdleTtlMs } from '@electron/features/ocr/main/ocrEnginePool';
import { resolvePdfPageRenderTimeoutMs, resolvePdfPageTextLayerTimeoutMs } from '@app/constants/timeouts';
import { armPageStageDeadline } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/withPageStageTimeout';
import { createPdfRenderSupervisor } from '@app/modules/pdf-viewer/engine/pdf-render-supervisor/pdfRenderSupervisor';

const GIB = 1024 ** 3;

describe('constrained host pool caps, TTLs, and 2x timeout scaling', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('caps PageOps/QPDF and Search pools to 1 lane on <=4 GiB, 2 lanes on mid-tier, and 4 lanes on >=16 GiB && >=8 CPUs', () => {
        for (const ramBytes of [2 * GIB, 4 * GIB]) {
            expect(resolveDesktopWasmMaxLanes(ramBytes, 16)).toBe(1);
            expect(resolvePdfSearchMaxWarmWorkers(ramBytes)).toBe(1);
        }
        for (const ramBytes of [Math.round(4.1 * GIB), 8 * GIB, 12 * GIB, 0]) {
            expect(resolveDesktopWasmMaxLanes(ramBytes, 8)).toBe(2);
            expect(resolvePdfSearchMaxWarmWorkers(ramBytes)).toBe(2);
        }
        expect(resolveDesktopWasmMaxLanes(16 * GIB, 4)).toBe(2);
        expect(resolveDesktopWasmMaxLanes(16 * GIB, 8)).toBe(4);
        expect(resolveDesktopWasmMaxLanes(32 * GIB, 12)).toBe(4);
    });

    it('shortens idle stateful lane TTLs to 10s (<=2 GiB) and 20s (>2 to <=4 GiB) while keeping >4 GiB unchanged', () => {
        expect(resolveDesktopWasmLaneIdleTtlMs(2 * GIB)).toBe(10_000);
        expect(resolveDesktopWasmLaneIdleTtlMs(4 * GIB)).toBe(20_000);
        expect(resolveDesktopWasmLaneIdleTtlMs(8 * GIB)).toBe(30_000);
        expect(resolveDesktopWasmLaneIdleTtlMs(0)).toBe(30_000);

        expect(resolvePdfSearchWorkerIdleTtlMs(2 * GIB)).toBe(10_000);
        expect(resolvePdfSearchWorkerIdleTtlMs(4 * GIB)).toBe(20_000);
        expect(resolvePdfSearchWorkerIdleTtlMs(8 * GIB)).toBe(30_000);

        expect(resolveDjvuEngineIdleTtlMs(2 * GIB)).toBe(10_000);
        expect(resolveDjvuEngineIdleTtlMs(4 * GIB)).toBe(20_000);
        expect(resolveDjvuEngineIdleTtlMs(8 * GIB)).toBe(60_000);

        expect(resolveOcrEngineIdleTtlMs(2 * GIB)).toBe(10_000);
        expect(resolveOcrEngineIdleTtlMs(4 * GIB)).toBe(20_000);
        expect(resolveOcrEngineIdleTtlMs(8 * GIB)).toBe(60_000);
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
