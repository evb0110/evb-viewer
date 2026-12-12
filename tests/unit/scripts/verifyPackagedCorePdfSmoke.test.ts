import { describe, expect, it, vi } from 'vitest';
import { PACKAGED_STARTUP_READY_MARKER } from '@contracts/packagedStartupReadyMarker';
import { assertNoPackagedRendererFailures, assertNoRetiredNativeToolRequests } from '@scripts/release/assertNoPackagedRendererFailures';
import {
    assertPackagedStartupReadyMarker,
    assertNoPackagedTextProbeFailures,
    PackagedSmokePhaseTracker,
    quitAppGracefully,
} from '@scripts/release/verifyPackagedCorePdfSmoke';

describe('packaged core PDF smoke renderer failure policy', () => {
    it('fails the packaged smoke for console and page errors', () => {
        expect(() =>
            assertNoPackagedRendererFailures([
                '[packaged-renderer:error] failed to load workspace',
                '[packaged-renderer:pageerror] Error: render crashed',
            ]),
        ).toThrow(/reported 2 error\(s\).*failed to load workspace.*render crashed/su);
    });

    it('rejects product logs referencing retired native tools while allowing shipped WASM modules', () => {
        expect(() =>
            assertNoRetiredNativeToolRequests([
                'loaded evb-scan-cleanup.wasm and evb-scan-cleanup-threads.wasm',
                'loaded evb-pdf-image-combine-host.wasm',
            ]),
        ).not.toThrow();
        expect(() => assertNoRetiredNativeToolRequests(['spawn pdftoppm ENOENT'])).toThrow(/retired native tool/u);
        expect(() => assertNoRetiredNativeToolRequests(['exec evb-scan-cleanup --manifest foo.json'])).toThrow(/retired native tool/u);
        expect(() => assertNoRetiredNativeToolRequests(['spawn pdftotext.exe failed'])).toThrow(/retired native tool/u);
    });

    it('reports active phase and elapsed seconds on timeout failures and termination signals', () => {
        let clock = 10_000;
        const logs: string[] = [];
        const tracker = new PackagedSmokePhaseTracker({
            now: () => clock,
            log: (line) => logs.push(line),
        });

        tracker.setPhase('open core PDF and wait for interactive viewer');
        clock += 14_250;

        const timeoutError = new Error('Timed out waiting for PDF viewer interactive state');
        const annotated = tracker.annotateError(timeoutError);
        expect(annotated.message).toBe(
            'Timed out waiting for PDF viewer interactive state [phase: open core PDF and wait for interactive viewer, elapsed: 14.3s]',
        );
        expect(annotated.cause).toBe(timeoutError);
        expect(tracker.annotateError(annotated)).toBe(annotated);

        expect(tracker.formatSignalMessage('SIGTERM')).toBe(
            '[packaged-smoke] [signal SIGTERM] active phase: open core PDF and wait for interactive viewer (14.3s)',
        );
        expect(logs).toEqual(['[packaged-smoke] [phase] open core PDF and wait for interactive viewer']);
    });

    it('rejects text-probe, WASM integrity, missing page-ops module, and legacy PDF.js log failures', () => {
        expect(() =>
            assertNoPackagedTextProbeFailures([
                'loaded evb-pdf-page-ops.wasm for search and OCR probing',
                'Packaged core-PDF smoke passed',
            ]),
        ).not.toThrow();

        const failureLines = [
            'Existing-text probe failed for page 2: timeout',
            'Painted-text box probe failed for hybrid pages: broken stream',
            'WASM integrity check failed for page-ops: SHA-256 mismatch',
            'evb-pdf-page-ops.wasm was not found',
            'Rust viewer text query returned unsupported for page 2',
            'PDF.js snapshot manifest is unreadable',
            'PDF text worker payload has no pdfjsAssetRoot',
        ];
        for (const line of failureLines) {
            expect(() => assertNoPackagedTextProbeFailures([line]), line).toThrow(/text-probe or WASM failures/u);
        }
    });

    it('requires PACKAGED_STARTUP_READY_MARKER in the packaged main app log', () => {
        expect(() =>
            assertPackagedStartupReadyMarker(
                `{"msg":"[startup] ${PACKAGED_STARTUP_READY_MARKER} Main renderer signaled ready (windowId=1)"}\n`,
                '/tmp/app.ndjson',
            ),
        ).not.toThrow();
        expect(() => assertPackagedStartupReadyMarker('{"msg":"other"}\n', '/tmp/app.ndjson')).toThrow(
            `Packaged smoke did not record ${PACKAGED_STARTUP_READY_MARKER} in /tmp/app.ndjson`,
        );
    });

    it('aborts the shutdown timeout immediately when quit finishes or the packaged process exits', async () => {
        vi.useFakeTimers();
        try {
            const quickPage = {
                evaluate: vi.fn(async () => undefined),
            };
            await quitAppGracefully(quickPage);
            expect(quickPage.evaluate).toHaveBeenCalledTimes(1);
            // No dangling 8s timer left pending after graceful quit completes.
            expect(vi.getTimerCount()).toBe(0);

            // If page.evaluate never resolves because the process already exited,
            // racing owned.exited still returns immediately and cancels the timer.
            const hungPage = {
                evaluate: vi.fn(() => new Promise<void>(() => {})),
            };
            await quitAppGracefully(hungPage, Promise.resolve(0));
            expect(vi.getTimerCount()).toBe(0);
        } finally {
            vi.useRealTimers();
        }
    });
});
