import { requirePageNumber } from '@contracts/pageNumbers';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPdfRenderSupervisor } from '@app/modules/pdf-viewer/engine/pdf-render-supervisor/pdfRenderSupervisor';
import { armPageStageDeadline } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/withPageStageTimeout';

interface ITestPdfRenderTraceWindow {
    __pdfRenderTrace: boolean;
    __getPdfRenderTrace?:
        | (() => Array<{
              event: string;
              payload: Record<string, unknown>;
          }>)
        | undefined;
}

describe('pdf render supervisor', () => {
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('runs timeout work before notification and diagnoses callback failures', async () => {
        vi.useFakeTimers();
        const order: string[] = [];
        const traceWindow: ITestPdfRenderTraceWindow = { __pdfRenderTrace: true };
        vi.stubGlobal('window', traceWindow);
        const deadline = armPageStageDeadline({
            key: 'shared-canvas-deadline',
            onRenderStall: () => {
                order.push('notify');
                throw new Error('notify failed');
            },
            onTimeout: () => {
                order.push('timeout');
                throw new Error('timeout failed');
            },
            payload: {
                pageNumber: requirePageNumber(9),
                stage: 'canvas-render',
                timeoutMs: 25,
            },
            renderSupervisor: createPdfRenderSupervisor(),
            shouldNotify: () => true,
        });
        const rejection = expect(deadline.promise).rejects.toMatchObject({
            name: 'PdfPageRenderTimeoutError',
            pageNumber: 9,
            stage: 'canvas-render',
        });

        await vi.advanceTimersByTimeAsync(25);
        await rejection;

        expect(order).toEqual(['timeout', 'notify']);
        expect(traceWindow.__getPdfRenderTrace?.()).toEqual(
            expect.arrayContaining([
                expect.objectContaining({ event: 'pdf-render-supervisor-watchdog' }),
                expect.objectContaining({
                    event: 'pdf-page-stage-deadline-callback-failed',
                    payload: expect.objectContaining({ callback: 'on-timeout' }),
                }),
                expect.objectContaining({
                    event: 'pdf-page-stage-deadline-callback-failed',
                    payload: expect.objectContaining({ callback: 'render-stall-recovery' }),
                }),
            ]),
        );
    });
});
