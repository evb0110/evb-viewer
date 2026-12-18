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

    it('rejects product logs referencing retired native tools or obsolete C/WASM engines while allowing current desktop artifacts', () => {
        expect(() =>
            assertNoRetiredNativeToolRequests([
                'spawned evb-engine serve',
                'loaded evb-pdf-reader.wasm, evb-pdf-tile.wasm, evb-pdf-search.wasm, and evb-djvu.wasm',
                'created /tmp/.evb-scan-cleanup-sidecars/journal.json',
                'recorded /tmp/.evb-scan-cleanup-completed-outputs.json',
            ]),
        ).not.toThrow();
        const retiredLines = [
            'spawn pdftoppm ENOENT',
            'exec evb-scan-cleanup --manifest foo.json',
            'spawn pdftotext.exe failed',
            'loaded evb-scan-cleanup.wasm',
            'loaded evb-scan-cleanup-threads.wasm',
            'loaded evb-pdf-image-combine-host.wasm',
            'loaded evb-qpdf.wasm',
            'loaded evb-qpdf.mjs',
            'loaded evb-tesseract.wasm',
            'loaded evb-tesseract-threads.mjs',
            'loaded evb-tesseract-5.5.3-r5.wasm',
            'loaded evb-djvulibre.wasm',
            'loaded evb-pdf-page-ops.wasm',
            'loaded evb-raster-io.wasm',
        ];
        for (const line of retiredLines) {
            expect(() => assertNoRetiredNativeToolRequests([line]), line).toThrow(/retired native tool/u);
        }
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

    it('rejects text-probe, missing engine, WASM integrity, missing viewer WASM, and legacy PDF.js log failures', () => {
        expect(() =>
            assertNoPackagedTextProbeFailures([
                'started evb-engine for search and OCR probing',
                'loaded evb-pdf-reader.wasm and evb-pdf-tile.wasm',
                'Packaged core-PDF smoke passed',
            ]),
        ).not.toThrow();

        const failureLines = [
            'Existing-text probe failed for page 2: timeout',
            'Painted-text box probe failed for hybrid pages: broken stream',
            'WASM integrity check failed for pdf-reader: SHA-256 mismatch',
            'The document engine is missing. Rebuild native tools.',
            'evb-pdf-reader.wasm was not found',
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
