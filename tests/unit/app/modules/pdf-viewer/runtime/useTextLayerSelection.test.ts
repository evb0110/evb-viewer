// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    setupTextLayer,
    syncTextLayerSelectionHost,
    teardownTextLayer,
} from '@app/modules/pdf-viewer/runtime/composables/useTextLayerSelection';

interface ITextLayerHarness {
    cleanup: () => void;
    layer: HTMLElement;
    sentinel: HTMLElement;
    text: Text;
}

interface IPageSelectionSpanSpec {
    text: string;
    rect: {
        left: number;
        top: number;
        width: number;
        height: number;
    };
    rotate?: string;
}

interface IPageSelectionHarness {
    cleanup: () => void;
    pageContainer: HTMLElement;
    selectionLayer: HTMLElement;
    textLayer: HTMLElement;
    sentinel: HTMLElement;
    spans: HTMLSpanElement[];
    texts: Text[];
    setOverlayRect: (rect: { left: number; top: number; width: number; height: number }) => void;
}

interface IMockResizeObserverInstance {
    callback: ResizeObserverCallback;
    observed: Set<Element>;
    disconnect: ReturnType<typeof vi.fn>;
    observe: ReturnType<typeof vi.fn>;
    unobserve: ReturnType<typeof vi.fn>;
}

const cleanups: Array<() => void> = [];
let queuedFrames: Array<{ id: number; cb: FrameRequestCallback }> = [];
let nextFrameId = 1;
const mockResizeObservers: IMockResizeObserverInstance[] = [];
const textNodeRects = new WeakMap<Text, { left: number; top: number; width: number; height: number }>();

function createDomRect(left: number, top: number, width: number, height: number): DOMRect {
    return {
        x: left,
        y: top,
        left,
        top,
        width,
        height,
        right: left + width,
        bottom: top + height,
        toJSON: () => ({}),
    } as DOMRect;
}

function flushAnimationFrames() {
    const batch = queuedFrames;
    queuedFrames = [];
    for (const frame of batch) {
        frame.cb(16);
    }
}

function createTextLayer(content: string): ITextLayerHarness {
    const layer = document.createElement('div');
    layer.className = 'text-layer';
    const span = document.createElement('span');
    const text = document.createTextNode(content);
    span.append(text);
    layer.append(span);
    document.body.append(layer);

    setupTextLayer(layer);
    const cleanup = () => teardownTextLayer(layer);
    cleanups.push(cleanup);

    const sentinel = layer.querySelector<HTMLElement>('.end-of-content');
    if (!sentinel) {
        throw new Error('Expected selection sentinel');
    }

    return {
        cleanup,
        layer,
        sentinel,
        text,
    };
}

function createPageSelectionHarness(
    spanSpecs: readonly IPageSelectionSpanSpec[],
    options: {
        overlayRect?: { left: number; top: number; width: number; height: number };
        mainRotation?: number;
    } = {},
): IPageSelectionHarness {
    let overlayRect = options.overlayRect ?? {
        left: 0,
        top: 0,
        width: 1000,
        height: 1000,
    };

    const pageContainer = document.createElement('div');
    pageContainer.className = 'page_container page_container--rendered';

    const pageCanvas = document.createElement('div');
    pageCanvas.className = 'page_canvas';

    const selectionLayer = document.createElement('div');
    selectionLayer.className = 'page_selection_layer';
    vi.spyOn(selectionLayer, 'getBoundingClientRect').mockImplementation(() =>
        createDomRect(overlayRect.left, overlayRect.top, overlayRect.width, overlayRect.height),
    );
    pageCanvas.append(selectionLayer);

    const textLayer = document.createElement('div');
    textLayer.className = 'text-layer textLayer';
    if (options.mainRotation !== undefined) {
        textLayer.setAttribute('data-main-rotation', String(options.mainRotation));
    }

    const spans: HTMLSpanElement[] = [];
    const texts: Text[] = [];
    for (const spec of spanSpecs) {
        const span = document.createElement('span');
        if (spec.rotate) {
            span.style.setProperty('--rotate', spec.rotate);
        }
        const text = document.createTextNode(spec.text);
        textNodeRects.set(text, spec.rect);
        span.append(text);
        textLayer.append(span);
        spans.push(span);
        texts.push(text);
    }

    pageContainer.append(pageCanvas, textLayer);
    document.body.append(pageContainer);

    setupTextLayer(textLayer);
    const cleanup = () => teardownTextLayer(textLayer);
    cleanups.push(cleanup);

    const sentinel = textLayer.querySelector<HTMLElement>('.end-of-content');
    if (!sentinel) {
        throw new Error('Expected selection sentinel');
    }

    return {
        cleanup,
        pageContainer,
        selectionLayer,
        textLayer,
        sentinel,
        spans,
        texts,
        setOverlayRect(nextRect) {
            overlayRect = nextRect;
        },
    };
}

function mockSelection(startNode: Node, startOffset: number, endNode: Node, endOffset: number, options: { backwards?: boolean } = {}) {
    const range = document.createRange();
    range.setStart(startNode, startOffset);
    range.setEnd(endNode, endOffset);
    const selection: Partial<Selection> = {
        anchorNode: options.backwards ? endNode : startNode,
        anchorOffset: options.backwards ? endOffset : startOffset,
        focusNode: options.backwards ? startNode : endNode,
        focusOffset: options.backwards ? startOffset : endOffset,
        isCollapsed: range.collapsed,
        getRangeAt: () => range,
        rangeCount: 1,
        removeAllRanges: vi.fn(),
    };
    vi.spyOn(document, 'getSelection').mockReturnValue(selection as Selection);
    document.dispatchEvent(new Event('selectionchange'));
    return range;
}

function dispatchSelection(anchor: Text, focus: Text) {
    mockSelection(anchor, 0, focus, focus.length);
}

function dispatchEmptySelection() {
    const selection: Partial<Selection> = {
        anchorNode: null,
        focusNode: null,
        isCollapsed: true,
        getRangeAt: () => {
            throw new Error('No range');
        },
        rangeCount: 0,
        removeAllRanges: vi.fn(),
    };
    vi.spyOn(document, 'getSelection').mockReturnValue(selection as Selection);
    document.dispatchEvent(new Event('selectionchange'));
}

function installSubRangeRectMock() {
    vi.spyOn(Range.prototype, 'getClientRects').mockImplementation(function (this: Range) {
        if (this.startContainer === this.endContainer && this.startContainer.nodeType === Node.TEXT_NODE) {
            const textNode = this.startContainer as Text;
            const fullRect = textNodeRects.get(textNode);
            if (!fullRect || textNode.length === 0 || this.endOffset <= this.startOffset) {
                return [] as unknown as DOMRectList;
            }
            const startRatio = this.startOffset / textNode.length;
            const endRatio = this.endOffset / textNode.length;
            const partialLeft = fullRect.left + fullRect.width * startRatio;
            const partialWidth = fullRect.width * (endRatio - startRatio);
            return [createDomRect(partialLeft, fullRect.top, partialWidth, fullRect.height)] as unknown as DOMRectList;
        }
        return [] as unknown as DOMRectList;
    });
}

function installMockResizeObserver() {
    mockResizeObservers.length = 0;
    class MockResizeObserver {
        callback: ResizeObserverCallback;
        observed = new Set<Element>();
        observe = vi.fn((target: Element) => {
            this.observed.add(target);
        });
        unobserve = vi.fn((target: Element) => {
            this.observed.delete(target);
        });
        disconnect = vi.fn(() => {
            this.observed.clear();
        });

        constructor(callback: ResizeObserverCallback) {
            this.callback = callback;
            mockResizeObservers.push(this);
        }
    }
    vi.stubGlobal('ResizeObserver', MockResizeObserver);
}

beforeEach(() => {
    document.body.replaceChildren();
    queuedFrames = [];
    nextFrameId = 1;
    vi.stubGlobal(
        'requestAnimationFrame',
        vi.fn((cb: FrameRequestCallback) => {
            const id = nextFrameId++;
            queuedFrames.push({
                id,
                cb,
            });
            return id;
        }),
    );
    vi.stubGlobal(
        'cancelAnimationFrame',
        vi.fn((id: number) => {
            queuedFrames = queuedFrames.filter((entry) => entry.id !== id);
        }),
    );
    installMockResizeObserver();
    installSubRangeRectMock();
});

afterEach(() => {
    while (cleanups.length > 0) {
        cleanups.pop()?.();
    }
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    document.body.replaceChildren();
});

describe('useTextLayerSelection', () => {
    it('keeps the PDF selection sentinel out of unrelated selectable UI', () => {
        const pdf = createTextLayer('PDF text');
        const assistant = document.createElement('aside');
        const heading = document.createTextNode('Ask about the current document');
        assistant.append(heading);
        document.body.append(assistant);

        dispatchSelection(pdf.text, heading);

        expect(pdf.layer.contains(pdf.sentinel)).toBe(true);
        expect(assistant.contains(pdf.sentinel)).toBe(false);
    });

    it('does not activate the mouse drag sentinel during touch text selection', () => {
        const pdf = createTextLayer('Touch selectable text');

        pdf.layer.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                pointerType: 'touch',
            }),
        );
        dispatchSelection(pdf.text, pdf.text);

        expect(pdf.layer.classList.contains('selecting')).toBe(false);
        expect(pdf.layer.lastElementChild).toBe(pdf.sentinel);

        pdf.layer.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                pointerType: 'mouse',
            }),
        );
        dispatchSelection(pdf.text, pdf.text);

        expect(pdf.layer.classList.contains('selecting')).toBe(true);
    });

    it('toggles selection-rendering only when a page_selection_layer host exists and cleans it on teardown', () => {
        const standalone = createTextLayer('Standalone');
        expect(standalone.layer.classList.contains('selection-rendering')).toBe(false);

        const page = createPageSelectionHarness([
            {
                text: 'Hello',
                rect: {
                    left: 100,
                    top: 100,
                    width: 60,
                    height: 16,
                },
            },
        ]);
        expect(page.textLayer.classList.contains('selection-rendering')).toBe(true);

        page.cleanup();
        expect(page.textLayer.classList.contains('selection-rendering')).toBe(false);
    });

    it('renders one merged nonzero SVG path unifying overlapping spans, notches, and bold height steps', () => {
        const page = createPageSelectionHarness([
            {
                text: 'Hello',
                rect: {
                    left: 100,
                    top: 100,
                    width: 50,
                    height: 16,
                },
            },
            {
                text: ' ',
                rect: {
                    left: 148,
                    top: 100,
                    width: 8,
                    height: 16,
                },
            },
            {
                text: 'bold',
                rect: {
                    left: 158,
                    top: 99,
                    width: 42,
                    height: 18,
                },
            },
        ]);

        mockSelection(page.texts[0]!, 0, page.texts[2]!, page.texts[2]!.length);
        flushAnimationFrames();

        const svg = page.selectionLayer.querySelector('svg.page_selection_layer__svg');
        const path = page.selectionLayer.querySelector('path.page_selection_layer__path');
        expect(svg).not.toBeNull();
        expect(svg?.getAttribute('viewBox')).toBe('0 0 1 1');
        expect(svg?.getAttribute('preserveAspectRatio')).toBe('none');
        expect(path?.getAttribute('fill-rule')).toBe('nonzero');
        expect(path?.getAttribute('d')).toBe('M0.1 0.099 h0.1 v0.018 h-0.1 Z');
    });

    it('leaves an unselected character between disjoint ranges in the same word', () => {
        const page = createPageSelectionHarness([{ text: 'ABCDE', rect: { left: 100, top: 100, width: 40, height: 20 } }]);
        const node = page.texts[0]!;
        const ranges = [0, 3].map((start) => {
            const range = document.createRange();
            range.setStart(node, start);
            range.setEnd(node, start + 2);
            return range;
        });
        vi.spyOn(document, 'getSelection').mockReturnValue({
            rangeCount: ranges.length,
            isCollapsed: false,
            getRangeAt: (index: number) => ranges[index]!,
            removeAllRanges: vi.fn(),
        } as unknown as Selection);
        document.dispatchEvent(new Event('selectionchange'));
        flushAnimationFrames();
        expect(page.selectionLayer.querySelector('path')?.getAttribute('d')).toBe(
            'M0.1 0.1 h0.016 v0.02 h-0.016 Z M0.124 0.1 h0.016 v0.02 h-0.016 Z',
        );
    });

    it('preserves partial-character endpoints and backwards drag selection', () => {
        const page = createPageSelectionHarness([
            {
                text: 'Hello',
                rect: {
                    left: 100,
                    top: 200,
                    width: 50,
                    height: 16,
                },
            },
            {
                text: 'World',
                rect: {
                    left: 154,
                    top: 200,
                    width: 50,
                    height: 16,
                },
            },
        ]);

        // Select "llo" (offset 2..5 => x 120..150) + "Wo" (offset 0..2 => x 154..174) backwards
        mockSelection(page.texts[0]!, 2, page.texts[1]!, 2, { backwards: true });
        flushAnimationFrames();

        const path = page.selectionLayer.querySelector('path.page_selection_layer__path');
        expect(path?.getAttribute('d')).toBe('M0.12 0.2 h0.054 v0.016 h-0.054 Z');
    });

    it('renders vertical and rotated page text selections along the rotated inline axis', () => {
        const page = createPageSelectionHarness(
            [
                // Page rotated 90deg + span --rotate: 0deg => visually vertical along Y
                {
                    text: 'Top',
                    rect: {
                        left: 300,
                        top: 100,
                        width: 16,
                        height: 60,
                    },
                },
                {
                    text: 'Bottom',
                    rect: {
                        left: 300,
                        top: 164,
                        width: 16,
                        height: 80,
                    },
                },
            ],
            { mainRotation: 90 },
        );

        mockSelection(page.texts[0]!, 0, page.texts[1]!, page.texts[1]!.length);
        flushAnimationFrames();

        const path = page.selectionLayer.querySelector('path.page_selection_layer__path');
        expect(path?.getAttribute('d')).toBe('M0.3 0.1 h0.016 v0.144 h-0.016 Z');
    });

    it('paints cross-page selections across every intersected page and clears unselected pages', () => {
        const page1 = createPageSelectionHarness([
            {
                text: 'Page one',
                rect: {
                    left: 100,
                    top: 100,
                    width: 100,
                    height: 16,
                },
            },
        ]);
        const page2 = createPageSelectionHarness([
            {
                text: 'Page two',
                rect: {
                    left: 100,
                    top: 200,
                    width: 120,
                    height: 16,
                },
            },
        ]);

        mockSelection(page1.texts[0]!, 0, page2.texts[0]!, page2.texts[0]!.length);
        flushAnimationFrames();

        expect(page1.selectionLayer.querySelector('path')?.getAttribute('d')).toBe('M0.1 0.1 h0.1 v0.016 h-0.1 Z');
        expect(page2.selectionLayer.querySelector('path')?.getAttribute('d')).toBe('M0.1 0.2 h0.12 v0.016 h-0.12 Z');

        // Narrow selection to page 2 only; page 1 overlay must clear.
        mockSelection(page2.texts[0]!, 0, page2.texts[0]!, 4);
        flushAnimationFrames();

        expect(page1.selectionLayer.querySelector('svg')).toBeNull();
        expect(page2.selectionLayer.querySelector('path')?.getAttribute('d')).toBe('M0.1 0.2 h0.06 v0.016 h-0.06 Z');
    });

    it('coalesces bursts of selectionchange events to one animation frame and clears immediately on collapse or outside move', () => {
        const page = createPageSelectionHarness([
            {
                text: 'Coalesced selection',
                rect: {
                    left: 100,
                    top: 100,
                    width: 190,
                    height: 16,
                },
            },
        ]);
        const sidebar = document.createElement('aside');
        const sidebarText = document.createTextNode('Outside viewer');
        sidebar.append(sidebarText);
        document.body.append(sidebar);

        const rafSpy = vi.mocked(globalThis.requestAnimationFrame);
        mockSelection(page.texts[0]!, 0, page.texts[0]!, 5);
        mockSelection(page.texts[0]!, 0, page.texts[0]!, 9);
        mockSelection(page.texts[0]!, 0, page.texts[0]!, 19);

        expect(rafSpy).toHaveBeenCalledTimes(1);
        flushAnimationFrames();
        expect(page.selectionLayer.querySelector('path')?.getAttribute('d')).toBe('M0.1 0.1 h0.19 v0.016 h-0.19 Z');

        // Moving selection outside PDF clears synchronously without waiting for rAF.
        mockSelection(sidebarText, 0, sidebarText, sidebarText.length);
        expect(page.selectionLayer.querySelector('svg')).toBeNull();

        // Re-select then collapse synchronously.
        mockSelection(page.texts[0]!, 0, page.texts[0]!, 9);
        flushAnimationFrames();
        expect(page.selectionLayer.querySelector('svg')).not.toBeNull();

        mockSelection(page.texts[0]!, 4, page.texts[0]!, 4);
        expect(page.selectionLayer.querySelector('svg')).toBeNull();

        // Empty selection cancels queued rAF and clears synchronously.
        mockSelection(page.texts[0]!, 0, page.texts[0]!, 9);
        expect(queuedFrames).toHaveLength(1);
        dispatchEmptySelection();
        expect(queuedFrames).toHaveLength(0);
        expect(page.selectionLayer.querySelector('svg')).toBeNull();
    });

    it('refreshes active overlay on layout resize and disconnects observation on clear and teardown', () => {
        const page = createPageSelectionHarness([
            {
                text: 'Zoomable',
                rect: {
                    left: 100,
                    top: 100,
                    width: 100,
                    height: 16,
                },
            },
        ]);

        mockSelection(page.texts[0]!, 0, page.texts[0]!, page.texts[0]!.length);
        flushAnimationFrames();

        expect(page.selectionLayer.querySelector('path')?.getAttribute('d')).toBe('M0.1 0.1 h0.1 v0.016 h-0.1 Z');
        const observer = mockResizeObservers[0]!;
        expect(observer.observed.has(page.selectionLayer)).toBe(true);

        // Simulate zoom doubling the page overlay box while text spans also re-measure.
        page.setOverlayRect({
            left: 0,
            top: 0,
            width: 2000,
            height: 2000,
        });
        textNodeRects.set(page.texts[0]!, {
            left: 200,
            top: 200,
            width: 300,
            height: 32,
        });

        observer.callback([{ target: page.selectionLayer } as unknown as ResizeObserverEntry], observer as unknown as ResizeObserver);
        flushAnimationFrames();

        expect(page.selectionLayer.querySelector('path')?.getAttribute('d')).toBe('M0.1 0.1 h0.15 v0.016 h-0.15 Z');

        // Teardown removes overlay and disconnects observer when last layer leaves.
        page.cleanup();
        expect(page.selectionLayer.querySelector('svg')).toBeNull();
        expect(observer.disconnect).toHaveBeenCalledTimes(1);
    });

    it('preserves multi-column gaps and ignores end-of-content sentinel during active mouse drag', () => {
        const page = createPageSelectionHarness([
            {
                text: 'Left column',
                rect: {
                    left: 50,
                    top: 100,
                    width: 200,
                    height: 16,
                },
            },
            {
                text: 'Right column',
                rect: {
                    left: 320,
                    top: 100,
                    width: 200,
                    height: 16,
                },
            },
        ]);

        page.textLayer.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                pointerType: 'mouse',
            }),
        );
        mockSelection(page.texts[0]!, 0, page.texts[1]!, page.texts[1]!.length);
        flushAnimationFrames();

        expect(page.textLayer.classList.contains('selecting')).toBe(true);
        const path = page.selectionLayer.querySelector('path.page_selection_layer__path');
        expect(path?.getAttribute('d')).toBe('M0.05 0.1 h0.2 v0.016 h-0.2 Z M0.32 0.1 h0.2 v0.016 h-0.2 Z');
    });

    it('binds staged text layers once swapped into a mounted page container via syncTextLayerSelectionHost', () => {
        const page = createPageSelectionHarness([{ text: 'Initial', rect: { left: 50, top: 100, width: 100, height: 16 } }]);
        const stagedContainer = page.pageContainer.cloneNode(false) as HTMLDivElement;
        const incomingTextLayer = document.createElement('div');
        incomingTextLayer.className = 'text-layer textLayer';
        const span = document.createElement('span');
        const textNode = document.createTextNode('Staged word');
        span.appendChild(textNode);
        incomingTextLayer.appendChild(span);
        stagedContainer.appendChild(incomingTextLayer);
        textNodeRects.set(textNode, { left: 60, top: 120, width: 140, height: 16 });

        // Initial setup occurs while staged inside a shallow clone without .page_selection_layer.
        setupTextLayer(incomingTextLayer);
        expect(incomingTextLayer.classList.contains('selection-rendering')).toBe(false);

        // Swapping into the mounted page container and syncing binds the host immediately.
        page.textLayer.replaceWith(incomingTextLayer);
        teardownTextLayer(page.textLayer);
        syncTextLayerSelectionHost(incomingTextLayer);

        expect(incomingTextLayer.classList.contains('selection-rendering')).toBe(true);
        mockSelection(textNode, 0, textNode, textNode.length);
        flushAnimationFrames();

        const path = page.selectionLayer.querySelector('path.page_selection_layer__path');
        expect(path?.getAttribute('d')).toBe('M0.06 0.12 h0.14 v0.016 h-0.14 Z');
        teardownTextLayer(incomingTextLayer);
    });

    it('falls back to native selection paint for diagonal oblique runs and restores overlay mode afterward', () => {
        const page = createPageSelectionHarness([
            { text: 'Horizontal', rect: { left: 50, top: 100, width: 100, height: 16 } },
            { text: 'CONFIDENTIAL', rect: { left: 100, top: 200, width: 400, height: 400 }, rotate: '-45deg' },
        ]);
        expect(page.textLayer.classList.contains('selection-rendering')).toBe(true);

        // Selecting the diagonal watermark removes .selection-rendering and leaves the overlay empty.
        mockSelection(page.texts[1]!, 0, page.texts[1]!, page.texts[1]!.length);
        flushAnimationFrames();
        expect(page.textLayer.classList.contains('selection-rendering')).toBe(false);
        expect(page.selectionLayer.querySelector('svg')).toBeNull();

        // Moving selection back to horizontal text restores overlay mode and paints the SVG band.
        mockSelection(page.texts[0]!, 0, page.texts[0]!, page.texts[0]!.length);
        flushAnimationFrames();
        expect(page.textLayer.classList.contains('selection-rendering')).toBe(true);
        expect(page.selectionLayer.querySelector('path.page_selection_layer__path')?.getAttribute('d')).toBe(
            'M0.05 0.1 h0.1 v0.016 h-0.1 Z',
        );
    });
});
