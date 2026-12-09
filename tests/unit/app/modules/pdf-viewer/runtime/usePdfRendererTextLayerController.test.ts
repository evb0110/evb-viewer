import type {IPdfDocumentPageLease, IPdfPage} from '@app/types/pdfDocument';
// @vitest-environment happy-dom
import type {FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import type {MaybeRefOrGetter} from 'vue';

import {requirePageIndex, requirePageNumber} from '@contracts/pageNumbers';
import type {IPdfSearchMatch} from '@app/types/pdfUi';
import {describe, expect, it, vi} from 'vitest';
import {cast} from '@tests/helpers/cast';
import {usePdfRendererTextLayerController} from '@app/modules/pdf-viewer/runtime/rendering/usePdfRendererTextLayerController';
import {usePdfTextLayerRenderer} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer';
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

// PDF.js layers need a real worker and font metrics; these stand-ins mount
// each text item as a span and hold the optional structure tree until the
// test releases it.
vi.mock('@app/services/pdfjs/pdfViewerFacade', () => ({
    createPdfjsTextLayer: (options: {
        textContentSource: {items: Array<{str: string; dir?: string; transform?: readonly number[]}>} | ReadableStream;
        container: HTMLElement;
    }) => {
        const textDivs: HTMLElement[] = [];
        const textContentItemsStr: string[] = [];
        return {
            textDivs,
            textContentItemsStr,
            async render() {
                const appendItems = (items: Array<{str: string; dir?: string; transform?: readonly number[]}>) => {
                    for (const item of items) {
                        textContentItemsStr.push(item.str);
                        const span = document.createElement('span');
                        span.textContent = item.str;
                        if (item.dir) {
                            span.dir = item.dir;
                        }
                        if (item.transform) {
                            const [a = 1, b = 0, c = 0, d = 1] = item.transform;
                            span.style.setProperty('--scale-x', a * d - b * c < 0 ? '-1' : '1');
                        }
                        textDivs.push(span);
                        options.container.append(span);
                    }
                };
                if (options.textContentSource instanceof ReadableStream) {
                    const reader = options.textContentSource.getReader();
                    for (;;) {
                        const {value, done} = await reader.read();
                        if (done) {
                            break;
                        }
                        appendItems(value.items);
                    }
                } else {
                    appendItems(options.textContentSource.items);
                }
            },
            update() {},
            cancel() {},
        };
    },
    createPdfjsStructTreeLayer: async (options: {page: {pageNumber: number}}) => {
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

const STAGE_FAILURE_RECEIPT = cast<FailureReceipt>({errorId: 'text-layer-receipt'});

function createPage(text: string, withStructure = false, pageNumber = 1) {
    const getTextContent = vi.fn(async () => ({
        items: [{str: text}],
        styles: {},
    }));
    return cast<IPdfPage>({
        pageNumber,
        getTextContent,
        ...(withStructure ? {getStructTree: vi.fn(async () => null)} : {}),
    });
}

function createHarness(
    options: {
        scrollActivity?: IPdfViewportScrollActivity;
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
        workingCopyPath: null,
        documentRevisionToken: null,
        ...(options.viewportContainer !== undefined ? {viewportContainer: options.viewportContainer} : {}),
        ...(options.leasePage ? {leasePage: options.leasePage} : {}),
        ...(options.scrollActivity ? {scrollActivity: options.scrollActivity} : {}),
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
    it('publishes the canvas and reports a text failure, then renders the layer when asked again', async () => {
        const harness = createHarness();
        const page = createPage('Readable after Retry');
        try {
            harness.renderTextLayer.mockRejectedValueOnce(new Error('text extraction failed'));
            const publish = vi.fn(() => true);

            expect(await harness.render(page, 1, publish)).toMatchObject({
                failure: STAGE_FAILURE_RECEIPT,
                error: expect.objectContaining({message: 'text extraction failed'}),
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
        const scrollActivity = createPdfViewportScrollActivityTracker({settleDelayMs: 120});
        const harness = createHarness({scrollActivity});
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
        const scrollActivity = createPdfViewportScrollActivityTracker({settleDelayMs: 120});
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
        const scrollActivity = createPdfViewportScrollActivityTracker({settleDelayMs: 120});
        const harness = createHarness({scrollActivity});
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

    it('coalesces streamed mirrored RTL OCR glyphs into unified positive-scale dir=rtl spans', async () => {
        const harness = createHarness();
        try {
            const items = [
                {str: 'ܕ', dir: 'rtl', transform: [-16, 0, 0, 12, 300, 600], width: 8, height: 12, fontName: 'f1', hasEOL: false},
                {str: '̈ܣ', dir: 'rtl', transform: [-16, 0, 0, 12, 292, 600], width: 8, height: 12, fontName: 'f1', hasEOL: false},
                {str: ' ', dir: 'ltr', transform: [-16, 0, 0, 12, 284, 600], width: 8, height: 0, fontName: 'f1', hasEOL: false},
                {str: 'ܐ', dir: 'rtl', transform: [-16, 0, 0, 12, 276, 600], width: 8, height: 12, fontName: 'f1', hasEOL: false},
            ];
            const page = cast<IPdfPage>({
                pageNumber: 1,
                streamTextContent: vi.fn(
                    () =>
                        new ReadableStream({
                            start(controller) {
                                controller.enqueue({items: items.slice(0, 2), styles: {f1: {fontFamily: 'sans-serif'}}, lang: null});
                                controller.enqueue({items: items.slice(2), styles: {f1: {fontFamily: 'sans-serif'}}, lang: null});
                                controller.close();
                            },
                        }),
                ),
            });

            const result = await harness.render(page, 1);
            expect(result).toBe(true);
            const spans = Array.from(harness.textLayerDiv.querySelectorAll('span'));
            expect(spans).toHaveLength(1);
            expect(spans[0]!.textContent).toBe('ܕܣ̈ܐ');
            expect(spans[0]!.dir).toBe('rtl');
            expect(spans[0]!.style.getPropertyValue('--scale-x')).toBe('1');
        } finally {
            harness.dispose();
        }
    });
});
