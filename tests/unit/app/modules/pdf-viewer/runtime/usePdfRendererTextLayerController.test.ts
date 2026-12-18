import type { IPdfDocumentPageLease, IPdfPage } from '@app/types/pdfDocument';
// @vitest-environment happy-dom
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { MaybeRefOrGetter } from 'vue';

import { requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import type { TPdfViewerData } from '@contracts/pdfViewerData';
import { UnsupportedPdfPageTextError } from '@pdf-core/pdfPageText';
import type { IPdfPageMatches, IPdfSearchMatch } from '@app/types/pdfUi';
import { describe, expect, it, vi } from 'vitest';
import { cast } from '@tests/helpers/cast';
import { usePdfRendererTextLayerController } from '@app/modules/pdf-viewer/runtime/rendering/usePdfRendererTextLayerController';
import { usePdfTextLayerRenderer } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer';
import * as pdfMetricsFontModule from '@app/modules/pdf-viewer/runtime/rendering/pdfMetricsFont';
import { createPdfEngineDocument } from '@app/modules/pdf-viewer/engine/pdf-document-source/createPdfEngineDocument';
import {
    createPdfViewportScrollActivityTracker,
    type IPdfViewportScrollActivity,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfViewportScrollActivity';

const pdfjsStructure = vi.hoisted(() => ({
    holds: [] as Array<{
        resolve: () => void;
        promise: Promise<void>;
    }>,
    renderStructElement: false,
}));

// Hold structure tree delivery until released while rendering the actual text layer.
vi.mock('@app/modules/pdf-viewer/runtime/rendering/createPdfStructTreeLayer', () => ({
    createPdfStructTreeLayer: (options: { page: { pageNumber: number } }) => {
        let resolve!: () => void;
        const promise = new Promise<void>((done) => {
            resolve = done;
        });
        pdfjsStructure.holds.push({
            resolve,
            promise,
        });
        return {
            render: () =>
                promise.then(() => {
                    if (!pdfjsStructure.renderStructElement) {
                        return null;
                    }
                    const tree = document.createElement('span');
                    tree.className = 'structTree';
                    tree.dataset.structPage = String(options.page.pageNumber);
                    return tree;
                }),
            updateTextLayer() {},
        };
    },
}));

const STAGE_FAILURE_RECEIPT = cast<IFailureReceipt>({ errorId: 'text-layer-receipt' });

vi.mock('@app/modules/pdf-viewer/runtime/composables/pdf/useOcrTextContent', () => ({
    useOcrTextContent: () => ({
        peekPageOcrData: () => true,
        getOcrTextContent: () => createPage('OCR fallback').getTextContent(),
    }),
}));

function createPage(text: string, withStructure = false, pageNumber = 1) {
    const getTextContent = vi.fn(async () => ({
        items: [{ str: text, dir: 'ltr', transform: [12, 0, 0, 12, 0, 20], width: text.length * 6, height: 12, hasEOL: false }],
        styles: {},
    }));
    return cast<IPdfPage>({
        pageNumber,
        getTextContent,
        ...(withStructure ? { getStructTree: vi.fn(async () => null) } : {}),
    });
}

function createHarness(
    options: {
        scrollActivity?: IPdfViewportScrollActivity;
        withOcr?: boolean;
        currentSearchMatch?: MaybeRefOrGetter<IPdfSearchMatch | null>;
        viewportContainer?: MaybeRefOrGetter<HTMLElement | null>;
        leasePage?: (pageNumber: number) => Promise<IPdfDocumentPageLease>;
    } = {},
) {
    const viewport = document.createElement('div');
    viewport.className = 'pdfViewer';
    const container = document.createElement('div');
    container.className = 'page_container';
    container.dataset.page = '1';
    const renderLayer = document.createElement('div');
    renderLayer.className = 'page_canvas__render-layer';
    const textLayerDiv = document.createElement('div');
    textLayerDiv.className = 'text-layer';
    container.append(renderLayer, textLayerDiv);
    viewport.append(container);
    document.body.append(viewport);
    const textLayerRenderer = usePdfTextLayerRenderer({
        searchPageMatches: new Map(),
        currentSearchMatch: options.currentSearchMatch ?? null,
        workingCopyPath: options.withOcr ? requireDocumentRef('/scan.pdf') : null,
        documentRevisionToken: options.withOcr ? requireDocumentRevisionToken('scan-revision') : null,
        ...(options.viewportContainer !== undefined ? { viewportContainer: options.viewportContainer } : {}),
        ...(options.leasePage ? { leasePage: options.leasePage } : {}),
        ...(options.scrollActivity ? { scrollActivity: options.scrollActivity } : {}),
    });
    const renderTextLayer = vi.spyOn(textLayerRenderer, 'renderTextLayer');
    const renderTextLayerForPage = usePdfRendererTextLayerController({
        textLayerRenderer,
        logNonCriticalStageError: vi.fn(() => STAGE_FAILURE_RECEIPT),
    });
    // The page's layer owner: a newer render replaces and aborts the older one.
    let owner: AbortController | null = null;
    const render = (
        pdfPage: IPdfPage,
        scale: number,
        publish: () => boolean = vi.fn(() => true),
        targetDiv: HTMLDivElement = textLayerDiv,
    ) => {
        const controller = new AbortController();
        const previous = owner;
        owner = controller;
        previous?.abort();
        return renderTextLayerForPage(
            requirePageNumber(pdfPage.pageNumber),
            {
                pdfPage,
                renderResult: cast<Parameters<typeof renderTextLayerForPage>[1]['renderResult']>({
                    viewport: {
                        width: 100 * scale,
                        height: 100 * scale,
                        rawDims: {},
                    },
                }),
                textLayerDiv: targetDiv,
            },
            controller.signal,
            () => owner === controller,
            publish,
        );
    };
    const abortCurrent = () => {
        owner?.abort();
        owner = null;
    };
    const selectText = () => {
        const range = document.createRange();
        range.selectNodeContents(textLayerDiv.querySelector('span')!);
        window.getSelection()?.removeAllRanges();
        window.getSelection()?.addRange(range);
    };
    return {
        viewport,
        container,
        renderLayer,
        textLayerDiv,
        textLayerRenderer,
        render,
        abortCurrent,
        renderTextLayer,
        selectText,
        dispose: () => {
            window.getSelection()?.removeAllRanges();
            textLayerRenderer.cleanupTextLayerDom(textLayerDiv);
            viewport.remove();
        },
    };
}

describe('usePdfRendererTextLayerController', () => {
    it.each([false, true])('keeps a readable page interactive when the reader declines text (OCR %s)', async (withOcr) => {
        const harness = createHarness({ withOcr });
        const page = createPage('Native text');
        try {
            expect(await harness.render(page, 1)).toBe(true);
            expect(harness.textLayerDiv.textContent).toBe('Native text');
            const unmeasured = createPage('Unmeasured');
            vi.mocked(unmeasured.getTextContent).mockRejectedValue(new UnsupportedPdfPageTextError(1));
            expect(await harness.render(unmeasured, 1)).toBe(true);
            expect(harness.textLayerDiv.textContent).toBe(withOcr ? 'OCR fallback' : '');
        } finally {
            harness.dispose();
        }
    });

    it('keeps a drag on unchanged lines after saving but replaces changed lines', async () => {
        const harness = createHarness();
        const staged = document.createElement('div');
        const { textLayerRenderer, textLayerDiv } = harness;
        try {
            const saved = createPage('Unchanged line');
            await harness.render(createPage('Unchanged line'), 1);
            harness.selectText();
            const selected = document.getSelection()?.anchorNode;
            await harness.render(saved, 1, undefined, staged);
            expect(textLayerRenderer.retainSelectedTextLayer(textLayerDiv, staged)).toBe(true);
            expect(document.getSelection()?.anchorNode).toBe(selected);
            expect(document.getSelection()?.toString()).toBe('Unchanged line');
            expect(textLayerRenderer.canReuseTextLayer(saved, textLayerDiv)).toBe(true);
            await harness.render(createPage('Different line'), 1, undefined, staged);
            expect(textLayerRenderer.retainSelectedTextLayer(textLayerDiv, staged)).toBe(false);
        } finally {
            textLayerRenderer.cleanupTextLayerDom(staged);
            harness.dispose();
        }
    });

    it('publishes the canvas and reports a text failure, then renders the layer when asked again', async () => {
        const harness = createHarness();
        const page = createPage('Readable after Retry');
        try {
            harness.renderTextLayer.mockRejectedValueOnce(new Error('text extraction failed'));
            const publish = vi.fn(() => true);

            expect(await harness.render(page, 1, publish)).toMatchObject({
                failure: STAGE_FAILURE_RECEIPT,
                error: expect.objectContaining({ message: 'text extraction failed' }),
            });
            expect(publish).toHaveBeenCalledOnce();

            expect(await harness.render(page, 1)).toBe(true);
            expect(harness.textLayerDiv.textContent).toBe('Readable after Retry');
        } finally {
            harness.dispose();
        }
    });

    it('defers text-layer and getStructTree hydration during active scroll and hydrates cleanly once settled', async () => {
        vi.useFakeTimers();
        pdfjsStructure.holds.length = 0;
        pdfjsStructure.renderStructElement = true;
        const scrollActivity = createPdfViewportScrollActivityTracker({ settleDelayMs: 120 });
        const harness = createHarness({ scrollActivity });
        const page = createPage('Settled scroll line', true);
        try {
            scrollActivity.markMotion(harness.viewport);
            const pending = harness.render(page, 1);

            await Promise.resolve();
            expect(page.getTextContent).not.toHaveBeenCalled();
            expect(pdfjsStructure.holds).toHaveLength(0);

            // Another scroll tick extends the active window before settling.
            await vi.advanceTimersByTimeAsync(80);
            scrollActivity.markMotion(harness.viewport);
            await vi.advanceTimersByTimeAsync(80);
            expect(page.getTextContent).not.toHaveBeenCalled();
            expect(pdfjsStructure.holds).toHaveLength(0);

            // Once scroll settles, text extraction and structTree hydration run.
            await vi.advanceTimersByTimeAsync(40);
            expect(page.getTextContent).toHaveBeenCalledOnce();
            await vi.waitFor(() => expect(pdfjsStructure.holds).toHaveLength(1));
            pdfjsStructure.holds[0]!.resolve();

            await expect(pending).resolves.toBe(true);
            expect(harness.textLayerDiv.textContent).toBe('Settled scroll line');
            expect(harness.renderLayer.querySelector('.structTree')?.getAttribute('data-struct-page')).toBe('1');
        } finally {
            pdfjsStructure.renderStructElement = false;
            pdfjsStructure.holds.forEach((hold) => hold.resolve());
            scrollActivity.reset();
            vi.useRealTimers();
            harness.dispose();
        }
    });

    it('keeps search target text eager while deferring getStructTree until settled', async () => {
        vi.useFakeTimers();
        pdfjsStructure.holds.length = 0;
        pdfjsStructure.renderStructElement = true;
        const scrollActivity = createPdfViewportScrollActivityTracker({ settleDelayMs: 120 });
        const harness = createHarness({
            scrollActivity,
            currentSearchMatch: {
                pageIndex: requirePageIndex(0),
                matchIndex: 0,
                startOffset: 0,
                endOffset: 5,
            },
        });
        const page = createPage('Search target line', true);
        try {
            scrollActivity.markMotion(harness.viewport);
            const result = await harness.render(page, 1);

            expect(result).toBe(true);
            expect(harness.textLayerDiv.textContent).toBe('Search target line');
            // StructTree stays deferred while scrolling.
            expect(pdfjsStructure.holds).toHaveLength(0);

            // Once settled, deferred structTree attaches cleanly.
            await vi.advanceTimersByTimeAsync(120);
            await vi.waitFor(() => expect(pdfjsStructure.holds).toHaveLength(1));
            pdfjsStructure.holds[0]!.resolve();
            await vi.waitFor(() => expect(harness.renderLayer.querySelector('.structTree')?.getAttribute('data-struct-page')).toBe('1'));
        } finally {
            pdfjsStructure.renderStructElement = false;
            pdfjsStructure.holds.forEach((hold) => hold.resolve());
            scrollActivity.reset();
            vi.useRealTimers();
            harness.dispose();
        }
    });

    it('never mutates an evicted, reused, or rebuilt page container from stale deferred structTree hydration', async () => {
        vi.useFakeTimers();
        pdfjsStructure.holds.length = 0;
        pdfjsStructure.renderStructElement = true;
        const scrollActivity = createPdfViewportScrollActivityTracker({ settleDelayMs: 120 });
        const harness = createHarness({ scrollActivity });
        try {
            // Case 1: Detached commit (canvas mount) defers structTree, then container is reused for page 2.
            const stagedHost = document.createElement('div');
            stagedHost.className = 'page_container';
            stagedHost.dataset.page = '1';
            const incomingText = document.createElement('div');
            incomingText.className = 'text-layer';
            stagedHost.append(incomingText);

            scrollActivity.markMotion(harness.viewport);
            const page1 = createPage('Page 1 text', true, 1);
            await expect(
                harness.render(
                    page1,
                    1,
                    () => {
                        harness.textLayerDiv.replaceWith(incomingText);
                        return true;
                    },
                    incomingText,
                ),
            ).resolves.toBe(true);
            expect(incomingText.isConnected).toBe(true);
            expect(pdfjsStructure.holds).toHaveLength(0);

            // Scroll settles -> deferred structTree starts in flight.
            await vi.advanceTimersByTimeAsync(120);
            await vi.waitFor(() => expect(pdfjsStructure.holds).toHaveLength(1));

            // Before structTree resolves, container is reused for page 2.
            harness.container.dataset.page = '2';
            pdfjsStructure.holds[0]!.resolve();
            await Promise.resolve();
            await Promise.resolve();
            expect(harness.renderLayer.querySelector('.structTree')).toBeNull();

            // Case 2: Rebuilt/cleaned up container before settle aborts deferred structTree cleanly.
            harness.container.dataset.page = '1';
            scrollActivity.markMotion(harness.viewport);
            await expect(harness.render(page1, 1, () => true, incomingText)).resolves.toBe(true);
            harness.textLayerRenderer.cleanupTextLayerDom(incomingText);
            await vi.advanceTimersByTimeAsync(120);
            expect(pdfjsStructure.holds).toHaveLength(1);
            expect(harness.renderLayer.querySelector('.structTree')).toBeNull();
        } finally {
            pdfjsStructure.renderStructElement = false;
            pdfjsStructure.holds.forEach((hold) => hold.resolve());
            scrollActivity.reset();
            vi.useRealTimers();
            harness.dispose();
        }
    });

    it('defers detached staged text layers during active scroll when viewportContainer is provided', async () => {
        vi.useFakeTimers();
        const scrollActivity = createPdfViewportScrollActivityTracker({ settleDelayMs: 120 });
        const explicitViewport = document.createElement('div');
        explicitViewport.className = 'pdfViewer';
        document.body.append(explicitViewport);
        const harness = createHarness({
            scrollActivity,
            viewportContainer: () => explicitViewport,
        });
        const detachedText = document.createElement('div');
        detachedText.className = 'text-layer';
        const page = createPage('Deferred detached text');
        try {
            scrollActivity.markMotion(explicitViewport);
            const pending = harness.render(page, 1, () => true, detachedText);

            await Promise.resolve();
            expect(page.getTextContent).not.toHaveBeenCalled();

            await vi.advanceTimersByTimeAsync(120);
            await expect(pending).resolves.toBe(true);
            expect(page.getTextContent).toHaveBeenCalledOnce();
            expect(detachedText.textContent).toBe('Deferred detached text');
        } finally {
            harness.textLayerRenderer.cleanupTextLayerDom(detachedText);
            scrollActivity.reset();
            vi.useRealTimers();
            explicitViewport.remove();
            harness.dispose();
        }
    });

    it('coalesces direct mirrored RTL OCR glyphs into unified positive-scale dir=rtl spans', async () => {
        const harness = createHarness();
        try {
            const items = [
                { str: 'ܕ', dir: 'rtl', transform: [-16, 0, 0, 12, 300, 600], width: 8, height: 12, fontName: 'f1', hasEOL: false },
                { str: '̈ܣ', dir: 'rtl', transform: [-16, 0, 0, 12, 292, 600], width: 8, height: 12, fontName: 'f1', hasEOL: false },
                { str: ' ', dir: 'ltr', transform: [-16, 0, 0, 12, 284, 600], width: 8, height: 0, fontName: 'f1', hasEOL: false },
                { str: 'ܐ', dir: 'rtl', transform: [-16, 0, 0, 12, 276, 600], width: 8, height: 12, fontName: 'f1', hasEOL: false },
            ];
            const getTextContent = vi.fn(async () => ({ items, styles: { f1: { fontFamily: 'sans-serif' } }, lang: null }));
            const page = cast<IPdfPage>({
                pageNumber: 1,
                getTextContent,
            });

            const result = await harness.render(page, 1);
            expect(result).toBe(true);
            expect(getTextContent).toHaveBeenCalledTimes(1);
            const spans = Array.from(harness.textLayerDiv.querySelectorAll('span'));
            expect(spans).toHaveLength(1);
            expect(spans[0]!.textContent).toBe('ܕܣ̈ܐ');
            expect(spans[0]!.dir).toBe('rtl');
            // The viewer stylesheet defaults --scale-x to 1 when no stretch is required.
            expect(spans[0]!.style.getPropertyValue('--scale-x') || '1').toBe('1');
        } finally {
            harness.dispose();
        }
    });

    it('releases waiter, slot, and fonts on abort during held extraction, font, structure, and publication without aborting a sibling pane', async () => {
        // Shared engine document across Pane A and Pane B.
        type TEngineTextContent = Extract<TPdfViewerData, { kind: 'text' }>['content'];
        const page1TextHold = Promise.withResolvers<TEngineTextContent>();
        const docController = new AbortController();
        const sharedDoc = createPdfEngineDocument({
            info: { kind: 'document', pageCount: 2, hasLabels: false, hasDestinations: false },
            controller: docController,
            read: async (query): Promise<TPdfViewerData> => {
                if (query.kind === 'page') {
                    return {
                        kind: 'page',
                        pageNumber: query.pageNumber,
                        view: [0, 0, 612, 792],
                        rotation: 0,
                        userUnit: 1,
                        ref: { num: query.pageNumber, gen: 0 },
                        hasAnnotations: false,
                        hasStructure: false,
                    };
                }
                if (query.kind === 'text' && query.pageNumber === 1) {
                    const content = await page1TextHold.promise;
                    return { kind: 'text', content };
                }
                if (query.kind === 'text' && query.pageNumber === 2) {
                    return {
                        kind: 'text',
                        content: {
                            lang: 'en',
                            styles: { f1: { fontFamily: 'sans-serif' } },
                            items: [
                                {
                                    str: 'Pane B live text',
                                    dir: 'ltr',
                                    transform: [12, 0, 0, 12, 20, 700],
                                    width: 80,
                                    height: 12,
                                    fontName: 'f1',
                                    hasEOL: false,
                                },
                            ],
                        },
                    };
                }
                throw new Error(`Unexpected query ${query.kind}`);
            },
            readTile: async () => ({ pixels: new Uint8Array(0) }),
        });

        const paneA = createHarness();
        const paneB = createHarness();
        const prevRenderStruct = pdfjsStructure.renderStructElement;
        const prevAutomation = Reflect.get(window, '__allowRendererFileOpenForAutomation');
        try {
            const page1 = await sharedDoc.getPage(1);
            const page2 = await sharedDoc.getPage(2);

            // Stage 1: Held extraction promise on Pane A -> abort Pane A; verify waiter releases, slot frees, shared doc stays alive, Pane B succeeds.
            const abortA = new AbortController();
            const pendingA = paneA.textLayerRenderer.renderTextLayer(
                page1,
                paneA.textLayerDiv,
                page1.getViewport({ scale: 1 }),
                abortA.signal,
            );
            await Promise.resolve();
            abortA.abort(new DOMException('Pane A navigated away', 'AbortError'));
            await expect(pendingA).rejects.toMatchObject({ name: 'AbortError' });
            expect(sharedDoc.destroyed).toBe(false);
            expect(paneA.textLayerDiv.childNodes).toHaveLength(0);

            const renderPage2WithResolvedStruct = async (harness: ReturnType<typeof createHarness>) => {
                const holdsBefore = pdfjsStructure.holds.length;
                const renderPromise = harness.textLayerRenderer.renderTextLayer(
                    page2,
                    harness.textLayerDiv,
                    page2.getViewport({ scale: 1 }),
                );
                await vi.waitFor(() => {
                    expect(pdfjsStructure.holds.length).toBeGreaterThan(holdsBefore);
                });
                pdfjsStructure.holds[pdfjsStructure.holds.length - 1]!.resolve();
                await renderPromise;
            };

            // Pane B reads from the exact same shared document independently while Pane A's old extraction is still unresolved.
            paneB.container.dataset.page = '2';
            await renderPage2WithResolvedStruct(paneB);
            expect(paneB.textLayerDiv.textContent).toBe('Pane B live text');

            // Background slot on Pane A must not be leaked: a subsequent background render completes immediately.
            paneA.container.dataset.page = '2';
            await renderPage2WithResolvedStruct(paneA);
            expect(paneA.textLayerDiv.textContent).toBe('Pane B live text');

            // Resolving Pane A's old extraction late must not overwrite Pane A.
            page1TextHold.resolve({
                lang: 'en',
                styles: { f1: { fontFamily: 'sans-serif' } },
                items: [
                    {
                        str: 'Stale Pane A',
                        dir: 'ltr',
                        transform: [12, 0, 0, 12, 20, 700],
                        width: 60,
                        height: 12,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                ],
            });
            await Promise.resolve();
            await Promise.resolve();
            expect(paneA.textLayerDiv.textContent).toBe('Pane B live text');
            paneA.container.dataset.page = '1';

            // Stage 2: Held font promise -> abort releases waiter, frees slot, and releases late font.
            const fontHold = Promise.withResolvers<pdfMetricsFontModule.ILoadedPdfMetricsFont | null>();
            const fontEntered = Promise.withResolvers<void>();
            const fontRelease = vi.fn();
            const fontSpy = vi.spyOn(pdfMetricsFontModule, 'ensurePdfMetricsFont').mockImplementation(() => {
                fontEntered.resolve();
                return fontHold.promise;
            });
            try {
                const fontPage = cast<IPdfPage>({
                    pageNumber: 1,
                    getTextContent: vi.fn(async () => ({
                        lang: 'en',
                        styles: { f1: { fontFamily: 'sans-serif', charWidths: { F: 600 } } },
                        items: [
                            {
                                str: 'F',
                                dir: 'ltr',
                                transform: [12, 0, 0, 12, 10, 20],
                                width: 8,
                                height: 12,
                                fontName: 'f1',
                                hasEOL: false,
                            },
                        ],
                    })),
                });
                const abortFont = new AbortController();
                const pendingFont = paneA.textLayerRenderer.renderTextLayer(
                    fontPage,
                    paneA.textLayerDiv,
                    page1.getViewport({ scale: 1 }),
                    abortFont.signal,
                );
                await fontEntered.promise;
                abortFont.abort(new DOMException('aborted on font', 'AbortError'));
                await expect(pendingFont).rejects.toMatchObject({ name: 'AbortError' });
                expect(paneA.textLayerDiv.childNodes).toHaveLength(0);

                fontHold.resolve({
                    familyName: 'evb-metrics-abort',
                    ascender: 800,
                    descender: -200,
                    spaceAdvance: 250,
                    charWidths: new Map([[70, 600]]),
                    release: fontRelease,
                });
                await Promise.resolve();
                await Promise.resolve();
                expect(fontRelease).toHaveBeenCalledTimes(1);
            } finally {
                fontSpy.mockRestore();
            }

            // Stage 3: Held structure promise -> abort releases waiter, cleans DOM, releases acquired font, prevents late structTree attach.
            pdfjsStructure.renderStructElement = true;
            const structFontRelease = vi.fn();
            const structFontSpy = vi.spyOn(pdfMetricsFontModule, 'ensurePdfMetricsFont').mockResolvedValue({
                familyName: 'evb-metrics-struct',
                ascender: 800,
                descender: -200,
                spaceAdvance: 250,
                charWidths: new Map([[83, 600]]),
                release: structFontRelease,
            });
            try {
                const holdsBefore = pdfjsStructure.holds.length;
                const structPage = cast<IPdfPage>({
                    pageNumber: 1,
                    getTextContent: vi.fn(async () => ({
                        lang: 'en',
                        styles: { f1: { fontFamily: 'sans-serif', charWidths: { S: 600 } } },
                        items: [
                            {
                                str: 'S',
                                dir: 'ltr',
                                transform: [12, 0, 0, 12, 10, 20],
                                width: 8,
                                height: 12,
                                fontName: 'f1',
                                hasEOL: false,
                            },
                        ],
                    })),
                    getStructTree: vi.fn(async () => ({ role: 'Root', children: [] })),
                });
                const abortStruct = new AbortController();
                const pendingStruct = paneA.textLayerRenderer.renderTextLayer(
                    structPage,
                    paneA.textLayerDiv,
                    page1.getViewport({ scale: 1 }),
                    abortStruct.signal,
                );
                await vi.waitFor(() => {
                    expect(pdfjsStructure.holds.length).toBeGreaterThan(holdsBefore);
                });
                const heldStruct = pdfjsStructure.holds[pdfjsStructure.holds.length - 1]!;
                abortStruct.abort(new DOMException('aborted on structure', 'AbortError'));
                await expect(pendingStruct).rejects.toMatchObject({ name: 'AbortError' });
                expect(paneA.textLayerDiv.childNodes).toHaveLength(0);
                expect(structFontRelease).toHaveBeenCalledTimes(1);

                // Resolve structure late: must not attach stale .structTree DOM.
                heldStruct.resolve();
                await Promise.resolve();
                await Promise.resolve();
                expect(paneA.container.querySelector('.structTree')).toBeNull();
            } finally {
                structFontSpy.mockRestore();
            }

            // Stage 4: Held publication promise -> abort releases waiter, cleans DOM & font, prevents publication.
            const pubHold = Promise.withResolvers<void>();
            const pubFontRelease = vi.fn();
            const pubFontSpy = vi.spyOn(pdfMetricsFontModule, 'ensurePdfMetricsFont').mockResolvedValue({
                familyName: 'evb-metrics-pub',
                ascender: 800,
                descender: -200,
                spaceAdvance: 250,
                charWidths: new Map([[80, 600]]),
                release: pubFontRelease,
            });
            try {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => {});
                Reflect.set(window, '__heldTextLayerPublication', pubHold.promise);
                const pubPage = cast<IPdfPage>({
                    pageNumber: 1,
                    getTextContent: vi.fn(async () => ({
                        lang: 'en',
                        styles: { f1: { fontFamily: 'sans-serif', charWidths: { P: 600 } } },
                        items: [
                            {
                                str: 'P',
                                dir: 'ltr',
                                transform: [12, 0, 0, 12, 10, 20],
                                width: 8,
                                height: 12,
                                fontName: 'f1',
                                hasEOL: false,
                            },
                        ],
                    })),
                });
                const abortPub = new AbortController();
                const pendingPub = paneA.textLayerRenderer.renderTextLayer(
                    pubPage,
                    paneA.textLayerDiv,
                    page1.getViewport({ scale: 1 }),
                    abortPub.signal,
                );
                await vi.waitFor(() => {
                    expect(document.body.dataset.textLayerPublication).toBe('held');
                });
                abortPub.abort(new DOMException('aborted on publication', 'AbortError'));
                await expect(pendingPub).rejects.toMatchObject({ name: 'AbortError' });
                expect(paneA.textLayerDiv.childNodes).toHaveLength(0);
                expect(pubFontRelease).toHaveBeenCalledTimes(1);
                expect(paneA.textLayerRenderer.canReuseTextLayer(pubPage, paneA.textLayerDiv)).toBe(false);

                pubHold.resolve();
                await Promise.resolve();
                await Promise.resolve();
                expect(document.body.dataset.textLayerPublication).toBe('held');
                expect(paneA.textLayerDiv.childNodes).toHaveLength(0);

                // Final check: background slot is still free after all 4 aborts.
                Reflect.deleteProperty(window, '__heldTextLayerPublication');
                paneA.container.dataset.page = '2';
                await renderPage2WithResolvedStruct(paneA);
                expect(paneA.textLayerDiv.textContent).toBe('Pane B live text');
            } finally {
                Reflect.deleteProperty(window, '__heldTextLayerPublication');
                delete document.body.dataset.textLayerPublication;
                pubFontSpy.mockRestore();
            }
        } finally {
            pdfjsStructure.renderStructElement = prevRenderStruct;
            if (prevAutomation === undefined) {
                Reflect.deleteProperty(window, '__allowRendererFileOpenForAutomation');
            } else {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', prevAutomation);
            }
            await sharedDoc.loadingTask.destroy();
            paneA.dispose();
            paneB.dispose();
        }
    });

    it('clears the outgoing page current search mark synchronously when the target page paints its replacement', () => {
        const previousHighlightMode = window.localStorage.getItem('pdfHighlightMode');
        window.localStorage.setItem('pdfHighlightMode', 'dom');
        const viewport = document.createElement('div');
        viewport.className = 'pdfViewer';
        const makePage = (pageNumber: number, ready: boolean) => {
            const pageContainer = document.createElement('div');
            pageContainer.className = 'page_container';
            pageContainer.dataset.page = String(pageNumber);
            const textLayer = document.createElement('div');
            textLayer.className = 'text-layer';
            if (ready) {
                textLayer.dataset.pdfTextLayerReady = 'true';
            }
            const span = document.createElement('span');
            span.textContent = 'office';
            textLayer.append(span);
            pageContainer.append(textLayer);
            viewport.append(pageContainer);
            return {
                pageContainer,
                textLayer,
            };
        };
        const page1 = makePage(1, true);
        const page2 = makePage(2, false);
        document.body.append(viewport);

        const matches = (index: number): IPdfPageMatches => ({
            pageIndex: requirePageIndex(index),
            pageText: 'office',
            searchQuery: 'office',
            signatureToken: `office:${index}`,
            matches: [{ start: 0, end: 6, matchIndex: index, pageMatchIndex: 0 }],
        });
        const searchPageMatches = new Map([
            [0, matches(0)],
            [1, matches(1)],
        ]);
        const match = (index: number): IPdfSearchMatch => ({
            pageIndex: requirePageIndex(index),
            matchIndex: index,
            pageMatchIndex: 0,
            startOffset: 0,
            endOffset: 6,
        });
        let currentSearchMatch = match(0);
        const textLayerRenderer = usePdfTextLayerRenderer({
            searchPageMatches: () => searchPageMatches,
            currentSearchMatch: () => currentSearchMatch,
            workingCopyPath: null,
            documentRevisionToken: null,
            viewportContainer: () => viewport,
        });

        const queuedRafs: FrameRequestCallback[] = [];
        const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {
            queuedRafs.push(callback);
            return queuedRafs.length;
        });
        const cancelRafSpy = vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});

        const currentPages = () => [
            ...new Set(
                Array.from(viewport.querySelectorAll('.pdf-search-highlight--current')).map((element) =>
                    Number(element.closest<HTMLElement>('.page_container')?.dataset.page),
                ),
            ),
        ];

        try {
            textLayerRenderer.applyPageSearchHighlights(page1.pageContainer, page1.textLayer, 1);
            expect(currentPages()).toEqual([1]);

            currentSearchMatch = match(1);
            textLayerRenderer.applyAllSearchHighlights(viewport);
            while (queuedRafs.length > 0) {
                queuedRafs.shift()?.(16);
            }
            // Page 2 is not ready yet, so page 1 keeps its outgoing current mark during handoff.
            expect(currentPages()).toEqual([1]);

            // Once page 2 commits its text layer and paints its mark, page 1's outgoing mark
            // must clear in the same turn, before any follow-up animation frame runs.
            page2.textLayer.dataset.pdfTextLayerReady = 'true';
            textLayerRenderer.applyPageSearchHighlights(page2.pageContainer, page2.textLayer, 2);
            expect(currentPages()).toEqual([2]);
        } finally {
            rafSpy.mockRestore();
            cancelRafSpy.mockRestore();
            textLayerRenderer.cleanupTextLayerDom(page1.textLayer);
            textLayerRenderer.cleanupTextLayerDom(page2.textLayer);
            viewport.remove();
            if (previousHighlightMode === null) {
                window.localStorage.removeItem('pdfHighlightMode');
            } else {
                window.localStorage.setItem('pdfHighlightMode', previousHighlightMode);
            }
        }
    });
});
