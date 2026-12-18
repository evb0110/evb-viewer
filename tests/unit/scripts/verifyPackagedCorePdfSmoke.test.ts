import { describe, expect, it, vi } from 'vitest';
import type { Page } from 'puppeteer-core';
import { requireDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import { PACKAGED_STARTUP_READY_MARKER } from '@contracts/packagedStartupReadyMarker';
import type { IOcrCompleteResult } from '@contracts/electronApiOcr';
import type { TPdfViewerData, TPdfViewerQuery } from '@contracts/pdfViewerData';
import { requireRequestId } from '@contracts/shared';
import { PDF_SELECTABLE_TEXT_OPTIONS } from '@pdf-core/pdfPageText';
import { assertNoPackagedRendererFailures, assertNoRetiredNativeToolRequests } from '@scripts/release/assertNoPackagedRendererFailures';
import {
    assertPackagedStartupReadyMarker,
    assertNoPackagedTextProbeFailures,
    PackagedSmokePhaseTracker,
    quitAppGracefully,
} from '@scripts/release/verifyPackagedCorePdfSmoke';
import {
    assertOcrPdfSemanticOutput,
    extractPdfDocumentTextInApp,
    runOcrSearchablePdf,
} from '@tests/e2e/electron/helpers/electronApiHelpers';
import { readHybridScannedFolioWordCounts } from '@tests/helpers/ocrOutputFixtures';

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

function createViewerTextPage(pageNumber: number, lines: readonly string[]) {
    return {
        page: {
            kind: 'page',
            pageNumber,
            ref: { num: pageNumber, gen: 0 },
            view: [0, 0, 612, 792],
            rotation: 0,
            userUnit: 1,
            hasAnnotations: false,
            hasStructure: false,
        } satisfies Extract<TPdfViewerData, { kind: 'page' }>,
        text: {
            kind: 'text',
            content: {
                items: lines.map((str, index) => ({
                    str,
                    dir: 'ltr' as const,
                    transform: [12, 0, 0, 12, 72, 740 - index * 40] as [number, number, number, number, number, number],
                    width: str.length * 6,
                    height: 12,
                    fontName: 'F1',
                    hasEOL: true,
                })),
                styles: {
                    F1: { fontFamily: 'sans-serif' },
                },
                lang: null,
            },
        } satisfies Extract<TPdfViewerData, { kind: 'text' }>,
    };
}

function createFakePackagedPage(electronAPI: Record<string, unknown>): Page {
    const fakeWindow = {
        electronAPI,
        setTimeout,
        clearTimeout,
    };
    return {
        evaluate: vi.fn(async (expression: string) => {
            const runner = new Function('window', `return (${expression});`) as (win: typeof fakeWindow) => unknown;
            return await runner(fakeWindow);
        }),
    } as unknown as Page;
}

describe('packaged smoke OCR verification via packaged app IPC', () => {
    it('extracts multi-page text and hybrid word counts via getPdfViewerData without host evb-engine and cleans up temp working copy', async () => {
        const pdfBytes = new Uint8Array([37, 80, 68, 70, 45, 49, 46, 55]);
        const tempWorkingCopy = '/tmp/evb-packaged/working-copy-verify.pdf';
        const stagedOcrPath = '/tmp/evb-packaged/ocr-hybrid-result.pdf';
        const revisionToken = `docrev:1:${'a'.repeat(64)}`;
        const pages = [
            createViewerTextPage(1, ['Copper weather beacon']),
            createViewerTextPage(2, ['8', 'Quiet meadow anchor']),
            createViewerTextPage(3, ['22', 'Harbor lantern signal', 'Original footnote preserved']),
        ];

        const readFile = vi.fn(async (ref: string) => {
            expect(ref).toBe(stagedOcrPath);
            return pdfBytes;
        });
        const createWorkingCopyFromData = vi.fn(async (fileName: string, data: Uint8Array) => {
            expect(fileName).toBe('ocr-verify.pdf');
            expect(data).toBe(pdfBytes);
            return tempWorkingCopy;
        });
        const cleanupFile = vi.fn(async () => undefined);
        const getDocumentRevision = vi.fn(async (ref: string) => {
            expect(ref).toBe(tempWorkingCopy);
            return { token: revisionToken };
        });
        const observedQueries: TPdfViewerQuery[] = [];
        const getPdfViewerData = vi.fn(
            async (ref: string, options: { expectedDocumentRevisionToken: string; query: TPdfViewerQuery }): Promise<TPdfViewerData> => {
                expect(ref).toBe(tempWorkingCopy);
                expect(options.expectedDocumentRevisionToken).toBe(revisionToken);
                observedQueries.push(options.query);
                if (options.query.kind === 'document') {
                    return { kind: 'document', pageCount: pages.length, hasLabels: false, hasDestinations: false };
                }
                if (options.query.kind === 'page') {
                    return pages[options.query.pageNumber - 1]!.page;
                }
                if (options.query.kind === 'text') {
                    expect(options.query.options).toEqual(PDF_SELECTABLE_TEXT_OPTIONS);
                    return pages[options.query.pageNumber - 1]!.text;
                }
                return { kind: 'unsupported' };
            },
        );

        let completeListener: ((result: IOcrCompleteResult) => void) | undefined;
        let progressListener: ((progress: { requestId: string }) => void) | undefined;
        const page = createFakePackagedPage({
            documentFiles: {
                readFile,
                getDocumentRevision,
                getPdfViewerData,
            },
            documentWorkingCopy: {
                createWorkingCopyFromData,
                cleanupFile,
            },
            ocr: {
                onProgress: (cb: (progress: { requestId: string }) => void) => {
                    progressListener = cb;
                    return () => {
                        progressListener = undefined;
                    };
                },
                onComplete: (cb: (result: IOcrCompleteResult) => void) => {
                    completeListener = cb;
                    return () => {
                        completeListener = undefined;
                    };
                },
                createSearchablePdf: async (_source: string, _pages: unknown, requestId: string) => {
                    queueMicrotask(() => {
                        progressListener?.({ requestId });
                        const parsedToken = parseDocumentRevisionToken(revisionToken);
                        if (!parsedToken) {
                            throw new Error('Invalid test revision token');
                        }
                        completeListener?.({
                            requestId: requireRequestId(requestId),
                            success: true,
                            pdfPath: requireDocumentRef(stagedOcrPath),
                            sourceDocumentRevisionToken: parsedToken,
                            resultSha256: 'b'.repeat(64),
                            requiresCleanupAck: true,
                            errors: [],
                        });
                    });
                    return { started: true };
                },
            },
        });

        const ocr = await runOcrSearchablePdf(page, '/tmp/evb-packaged/source.pdf', 'req-hybrid-1', 'Harbor lantern signal', ['eng'], {
            pageNumbers: [1, 2, 3],
            options: { renderDpi: 200, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
        });
        expect(ocr.success).toBe(true);
        expect(ocr.progressEventCount).toBe(1);
        expect(ocr.recognizedText).toContain('Harbor lantern signal');

        const verified = await assertOcrPdfSemanticOutput(stagedOcrPath, 'lantern', page);
        expect(verified).toContain('lantern');

        const hybrid = await readHybridScannedFolioWordCounts(stagedOcrPath, (pdfPath) => extractPdfDocumentTextInApp(page, pdfPath));
        expect(hybrid.counts).toEqual({
            nativePageKeptOnce: 1,
            folioScanBodyRecognized: 1,
            folioNumberNotDuplicated: 1,
            footnoteScanBodyRecognized: 1,
            footnoteNumberNotDuplicated: 1,
            footnoteTextNotDuplicated: 1,
        });

        expect(cleanupFile).toHaveBeenCalledTimes(3);
        expect(cleanupFile).toHaveBeenCalledWith(tempWorkingCopy);
        expect(observedQueries.filter((query) => query.kind === 'text')).toHaveLength(9);
    });

    it('preserves semantic assertion errors, unsupported text handling, and cleanup without masking the primary failure', async () => {
        const tempWorkingCopy = '/tmp/evb-packaged/working-copy-fail.pdf';
        const stagedOcrPath = '/tmp/evb-packaged/ocr-fail-result.pdf';
        const revisionToken = `docrev:1:${'c'.repeat(64)}`;
        const cleanupFile = vi.fn(async () => {
            throw new Error('cleanup failure should not mask primary error');
        });

        const failingPage = createFakePackagedPage({
            documentFiles: {
                readFile: vi.fn(async () => new Uint8Array([37, 80, 68, 70])),
                getDocumentRevision: vi.fn(async () => ({ token: revisionToken })),
                getPdfViewerData: vi.fn(async () => ({ kind: 'unsupported' }) satisfies TPdfViewerData),
            },
            documentWorkingCopy: {
                createWorkingCopyFromData: vi.fn(async () => tempWorkingCopy),
                cleanupFile,
            },
        });

        await expect(extractPdfDocumentTextInApp(failingPage, stagedOcrPath)).rejects.toThrow(
            `Expected PDF document viewer data for ${stagedOcrPath}, got unsupported`,
        );
        expect(cleanupFile).toHaveBeenCalledTimes(1);

        const cleanupOk = vi.fn(async () => undefined);
        const unsupportedTextPage = createFakePackagedPage({
            documentFiles: {
                readFile: vi.fn(async () => new Uint8Array([37, 80, 68, 70])),
                getDocumentRevision: vi.fn(async () => ({ token: revisionToken })),
                getPdfViewerData: vi.fn(async (_ref: string, options: { query: TPdfViewerQuery }): Promise<TPdfViewerData> => {
                    if (options.query.kind === 'document') {
                        return { kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false };
                    }
                    if (options.query.kind === 'page') {
                        return createViewerTextPage(1, []).page;
                    }
                    return { kind: 'unsupported' };
                }),
            },
            documentWorkingCopy: {
                createWorkingCopyFromData: vi.fn(async () => tempWorkingCopy),
                cleanupFile: cleanupOk,
            },
        });

        expect(await extractPdfDocumentTextInApp(unsupportedTextPage, stagedOcrPath)).toEqual([
            { pageNumber: 1, text: '', textUnavailable: true },
        ]);
        await expect(assertOcrPdfSemanticOutput(stagedOcrPath, 'lantern', unsupportedTextPage)).rejects.toThrow(
            /OCR output did not contain expected semantic text/u,
        );
        expect(cleanupOk).toHaveBeenCalledTimes(2);
    });

    it('detects duplicated painted folios in hybrid OCR results', async () => {
        const tempWorkingCopy = '/tmp/evb-packaged/working-copy-dup.pdf';
        const stagedOcrPath = '/tmp/evb-packaged/ocr-dup-result.pdf';
        const revisionToken = `docrev:1:${'d'.repeat(64)}`;
        const pages = [
            createViewerTextPage(1, ['Copper weather beacon']),
            createViewerTextPage(2, ['8', '8', 'Quiet meadow anchor']),
            createViewerTextPage(3, ['22', 'Harbor lantern signal', 'Original footnote preserved']),
        ];
        const page = createFakePackagedPage({
            documentFiles: {
                readFile: vi.fn(async () => new Uint8Array([37, 80, 68, 70])),
                getDocumentRevision: vi.fn(async () => ({ token: revisionToken })),
                getPdfViewerData: vi.fn(async (_ref: string, options: { query: TPdfViewerQuery }): Promise<TPdfViewerData> => {
                    if (options.query.kind === 'document') {
                        return { kind: 'document', pageCount: 3, hasLabels: false, hasDestinations: false };
                    }
                    if (options.query.kind === 'page') {
                        return pages[options.query.pageNumber - 1]!.page;
                    }
                    if (options.query.kind === 'text') {
                        return pages[options.query.pageNumber - 1]!.text;
                    }
                    return { kind: 'unsupported' };
                }),
            },
            documentWorkingCopy: {
                createWorkingCopyFromData: vi.fn(async () => tempWorkingCopy),
                cleanupFile: vi.fn(async () => undefined),
            },
        });

        const hybrid = await readHybridScannedFolioWordCounts(stagedOcrPath, (pdfPath) => extractPdfDocumentTextInApp(page, pdfPath));
        expect(hybrid.counts.folioNumberNotDuplicated).toBe(2);
    });
});
