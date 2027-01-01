import { describe, expect, it, vi } from 'vitest';
import {
    getViewportVisibility,
    getViewportVisibilityFromDom,
} from '@app/modules/pdf-viewer/engine/pdf-scroll-visibility/getViewportVisibilityFromDom';
import { buildPageLayoutMetrics, type IPdfPageLayoutMetrics } from '@app/modules/document-viewer/public';

function createPageElement(options: { height: number; left: number; page: number; top: number; width: number }) {
    // This helper supplies only the layout fields read by the pure visibility
    // calculator. It is intentionally a structural HTMLElement shim.
    return Object.assign(Object.create(null), {
        classList: { contains: vi.fn(() => false) },
        dataset: { page: String(options.page) },
        offsetHeight: options.height,
        offsetLeft: options.left,
        offsetTop: options.top,
        offsetWidth: options.width,
    });
}

describe('getViewportVisibilityFromDom', () => {
    it('distinguishes a mounted segment end from the logical document end', () => {
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 10 }, () => ({ width: 200, height: 100 })),
            totalPages: 10,
            viewMode: 'single',
            scale: 1,
            gap: 0,
            paddingTop: 0,
            paddingBottom: 0,
        });
        const container = createElementShim({
            clientHeight: 200,
            clientWidth: 200,
            scrollHeight: 400,
            scrollTop: 200,
            scrollLeft: 0,
            querySelectorAll: () => [createPageElement({ height: 100, width: 200, top: 200, left: 0, page: 5 })],
        });
        expect(getViewportVisibility(container, 10, layout, 200).mostVisiblePage).toBe(5);
        const empty = createElementShim({ ...container, querySelectorAll: () => [] });
        expect(getViewportVisibility(empty, 10, layout, 600)).toEqual({
            range: { start: 9, end: 10 },
            mostVisiblePage: 10,
        });
    });

    it('uses horizontal overlap when choosing the most visible page', () => {
        const pages = [
            createPageElement({
                height: 100,
                left: 0,
                page: 1,
                top: 0,
                width: 200,
            }),
            createPageElement({
                height: 100,
                left: 200,
                page: 2,
                top: 0,
                width: 200,
            }),
        ];
        const container = Object.assign(Object.create(null), {
            clientHeight: 100,
            clientWidth: 100,
            querySelectorAll: vi.fn(() => pages),
            scrollLeft: 160,
            scrollTop: 0,
        });

        expect(getViewportVisibilityFromDom(container, 2)).toEqual({
            range: {
                start: 1,
                end: 2,
            },
            mostVisiblePage: 2,
        });
    });

    it('excludes a preceding page fully occluded behind scrollPaddingBlockStart', () => {
        const topInset = 90;
        const pages = [
            createPageElement({
                height: 600,
                left: 0,
                page: 1,
                top: topInset + 20,
                width: 380,
            }),
            createPageElement({
                height: 600,
                left: 0,
                page: 2,
                top: topInset + 640,
                width: 380,
            }),
        ];
        // Positioned on page 2 with topbar clearance: page 1 bottom (710) == scrollTop (620) + topInset (90).
        const container = Object.assign(Object.create(null), {
            clientHeight: 800,
            clientWidth: 400,
            ownerDocument: {
                defaultView: {
                    getComputedStyle: () => ({ scrollPaddingBlockStart: `${topInset}px` }),
                },
            },
            querySelectorAll: vi.fn(() => pages),
            scrollLeft: 0,
            scrollTop: 620,
        });

        expect(getViewportVisibilityFromDom(container, 2)).toEqual({
            range: {
                start: 2,
                end: 2,
            },
            mostVisiblePage: 2,
        });
    });
});

/** The visibility a viewport reports against the layout it was given last. */
function createVisibilityProbe() {
    let layout: IPdfPageLayoutMetrics | null = null;
    return {
        setPageLayoutMetrics(next: IPdfPageLayoutMetrics | null) {
            layout = next;
        },
        getViewportVisibility: (container: HTMLElement | null, totalPages: number) => getViewportVisibility(container, totalPages, layout),
    };
}

function createElementShim(shape: Record<string, unknown>): HTMLElement {
    // These geometry tests model only the layout and query methods they read.
    return Object.assign(Object.create(null), shape);
}

function createContainerStub(options?: { clientWidth?: number; scrollLeft?: number }) {
    let scrollTop = 0;
    let scrollLeft = options?.scrollLeft ?? 0;

    const container = createElementShim({
        clientWidth: options?.clientWidth ?? 200,
        clientHeight: 200,
        scrollHeight: 2000,
        scrollTop: 0,
        scrollLeft,
        querySelector: () => null,
        querySelectorAll: () => [],
    });

    Object.defineProperty(container, 'scrollTop', {
        get: () => scrollTop,
        set: (value: number) => {
            scrollTop = value;
        },
    });
    Object.defineProperty(container, 'scrollLeft', {
        get: () => scrollLeft,
        set: (value: number) => {
            scrollLeft = value;
        },
    });

    return {
        container,
        getScrollLeft: () => scrollLeft,
        getScrollTop: () => scrollTop,
    };
}

function createPageElementStub(
    pageNumber: number,
    top: number,
    height: number,
    buffered = false,
    options?: {
        left?: number;
        width?: number;
    },
) {
    const width = options?.width ?? 200;
    return createElementShim({
        dataset: { page: String(pageNumber) },
        offsetLeft: options?.left ?? 0,
        offsetTop: top,
        offsetWidth: width,
        offsetHeight: height,
        clientWidth: width,
        clientHeight: height,
        classList: { contains: (className: string) => buffered && className === 'page_container--buffered' },
    });
}

describe('viewport visibility page layout fallback', () => {
    it.each([
        { name: 'landscape scans at the top', heights: [80, 83, 84], width: 180, top: 0, expected: 1 },
        { name: 'half-gone first scan', heights: [80, 83, 84], width: 180, top: 40, expected: 2 },
        { name: 'mixed sizes', heights: [40, 400, 50], width: 180, top: 0, expected: 1 },
        { name: 'zoomed page covering the viewport', heights: [50, 500, 80], width: 400, top: 100, expected: 2 },
        { name: 'whole spread', heights: [80, 83, 84], width: 90, top: 0, expected: 1 },
    ])('uses reading order and coverage for $name in DOM and layout', ({ heights, width, top, expected }) => {
        const facing = width === 90;
        const layout = buildPageLayoutMetrics({
            pageMetrics: heights.map((height) => ({ height, width })),
            totalPages: heights.length,
            viewMode: facing ? 'facing' : 'single',
            scale: 1,
            gap: 0,
            paddingTop: 0,
            paddingBottom: 0,
        });
        const pages = heights.map((height, index) =>
            createPageElementStub(
                index + 1,
                facing ? (index === 2 ? 83 : 0) : heights.slice(0, index).reduce((sum, value) => sum + value, 0),
                height,
                false,
                { left: facing && index === 1 ? width : 0, width },
            ),
        );
        const container = createElementShim({
            clientWidth: 180,
            clientHeight: 200,
            scrollWidth: Math.max(width, 180),
            scrollTop: top,
            scrollLeft: 0,
            querySelectorAll: () => pages,
        });
        expect(getViewportVisibilityFromDom(container, heights.length).mostVisiblePage).toBe(expected);
        expect(getViewportVisibility(container, heights.length, layout, 0, { preferLayout: true }).mostVisiblePage).toBe(expected);
    });

    it('reports unmeasured visibility when neither DOM nor layout describes a page', () => {
        const { container } = createContainerStub();
        const scroll = createVisibilityProbe();

        expect(scroll.getViewportVisibility(container, 10).range).toBeNull();
        expect(scroll.getViewportVisibility(null, 10).range).toBeNull();
        expect(scroll.getViewportVisibility(container, 0).range).toBeNull();

        scroll.setPageLayoutMetrics(
            buildPageLayoutMetrics({
                pageMetrics: Array.from({ length: 10 }, () => ({
                    width: 200,
                    height: 100,
                })),
                totalPages: 10,
                viewMode: 'single',
                scale: 1,
                gap: 0,
                paddingTop: 0,
                paddingBottom: 0,
            }),
        );
        container.scrollTop = 400;
        expect(scroll.getViewportVisibility(container, 10).range).toEqual({
            start: 5,
            end: 6,
        });

        scroll.setPageLayoutMetrics(null);
        expect(scroll.getViewportVisibility(container, 10).range).toBeNull();
    });

    it('prefers mounted DOM visibility when layout metrics disagree during virtualization', () => {
        const mountedPage = createPageElementStub(5, 500, 200);
        const container = createElementShim({
            clientHeight: 100,
            clientWidth: 200,
            scrollHeight: 2000,
            scrollWidth: 200,
            scrollLeft: 0,
            scrollTop: 550,
            querySelector: () => null,
            querySelectorAll: () => [mountedPage],
        });
        const scroll = createVisibilityProbe();
        scroll.setPageLayoutMetrics(
            buildPageLayoutMetrics({
                pageMetrics: Array.from({ length: 10 }, () => ({
                    width: 200,
                    height: 100,
                })),
                totalPages: 10,
                viewMode: 'single',
                scale: 1,
                gap: 0,
                paddingTop: 0,
                paddingBottom: 0,
            }),
        );

        expect(scroll.getViewportVisibility(container, 10).range).toEqual({
            start: 5,
            end: 5,
        });
        expect(scroll.getViewportVisibility(container, 10).mostVisiblePage).toBe(5);
    });

    it('keeps visible tall spread siblings in the layout fallback range', () => {
        const { container, getScrollTop } = createContainerStub({ clientWidth: 600 });
        const scroll = createVisibilityProbe();
        scroll.setPageLayoutMetrics(
            buildPageLayoutMetrics({
                pageMetrics: [
                    {
                        width: 200,
                        height: 500,
                    },
                    {
                        width: 200,
                        height: 100,
                    },
                    {
                        width: 200,
                        height: 100,
                    },
                ],
                totalPages: 3,
                viewMode: 'facing',
                scale: 1,
                gap: 20,
                paddingTop: 0,
                paddingBottom: 0,
            }),
        );

        container.scrollTop = 250;

        expect(getScrollTop()).toBe(250);
        expect(scroll.getViewportVisibility(container, 3).range).toEqual({
            start: 1,
            end: 1,
        });
        expect(scroll.getViewportVisibility(container, 3).mostVisiblePage).toBe(1);
    });

    it('uses layout math without DOM queries when preferLayout is requested', () => {
        const querySelectorAll = vi.fn(() => [createPageElementStub(1, 0, 100)]);
        const container = createElementShim({
            clientHeight: 200,
            clientWidth: 200,
            scrollHeight: 2000,
            scrollWidth: 200,
            scrollLeft: 0,
            scrollTop: 400,
            querySelector: () => null,
            querySelectorAll,
        });
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 10 }, () => ({
                width: 200,
                height: 100,
            })),
            totalPages: 10,
            viewMode: 'single',
            scale: 1,
            gap: 0,
            paddingTop: 0,
            paddingBottom: 0,
        });

        expect(getViewportVisibility(container, 10, layout, 0, { preferLayout: true })).toEqual({
            range: {
                start: 5,
                end: 6,
            },
            mostVisiblePage: 5,
        });
        expect(querySelectorAll).not.toHaveBeenCalled();

        // Falls back to DOM measurement when layout metrics are unavailable.
        container.scrollTop = 0;
        expect(getViewportVisibility(container, 10, null, 0, { preferLayout: true })).toEqual({
            range: {
                start: 1,
                end: 1,
            },
            mostVisiblePage: 1,
        });
        expect(querySelectorAll).toHaveBeenCalledOnce();
    });

    it('tracks centered narrow pages inside a wider scroll track and preserves vertical visibility when panned horizontally into margins', () => {
        // Simulates a mixed-width document (e.g. one 5000px foldout page) where
        // normal 603px pages are centered inside scrollWidth=5407 with scrollLeft=1998.5.
        const container = createElementShim({
            clientHeight: 776,
            clientWidth: 1410,
            scrollHeight: 20_000,
            scrollWidth: 5407,
            scrollLeft: 1998.5,
            scrollTop: 8510,
            querySelector: () => null,
            querySelectorAll: () => [],
        });
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 20 }, (_, index) => ({
                width: index === 0 ? 5000 : 603,
                height: 851,
            })),
            totalPages: 20,
            viewMode: 'single',
            scale: 1,
            gap: 0,
            paddingTop: 0,
            paddingBottom: 0,
        });

        expect(getViewportVisibility(container, 20, layout, 0, { preferLayout: true })).toEqual({
            range: {
                start: 11,
                end: 11,
            },
            mostVisiblePage: 11,
        });

        // Panning horizontally past the narrow centered page into blank margin still resolves vertical pages.
        container.scrollLeft = 0;
        expect(getViewportVisibility(container, 20, layout, 0, { preferLayout: true })).toEqual({
            range: {
                start: 11,
                end: 11,
            },
            mostVisiblePage: 11,
        });
    });

    it('accounts for facing column gap and navigation top inset in layout visibility fallback', () => {
        const layout = buildPageLayoutMetrics({
            pageMetrics: [
                { width: 200, height: 300 },
                { width: 200, height: 300 },
                { width: 200, height: 300 },
                { width: 200, height: 300 },
            ],
            totalPages: 4,
            viewMode: 'facing',
            scale: 1,
            gap: 80,
            paddingTop: 0,
            paddingBottom: 0,
        });

        // Two 200px pages with an 80px gap occupy [0..200] and [280..480].
        // A viewport spanning [210..410] sees only page 2 (because of the 80px gap).
        const spreadContainer = createElementShim({
            clientHeight: 300,
            clientWidth: 200,
            scrollHeight: 680,
            scrollWidth: 480,
            scrollLeft: 210,
            scrollTop: 0,
            querySelector: () => null,
            querySelectorAll: () => [],
        });
        expect(getViewportVisibility(spreadContainer, 4, layout, 0, { preferLayout: true })).toEqual({
            range: {
                start: 2,
                end: 2,
            },
            mostVisiblePage: 2,
        });

        // With a 100px navigation top inset and scrollTop=200, the first row [0..300]
        // sits completely behind the top inset (viewportTop=300), leaving only row 2 (pages 3-4).
        const insetContainer = createElementShim({
            clientHeight: 300,
            clientWidth: 500,
            scrollHeight: 680,
            scrollWidth: 500,
            scrollLeft: 0,
            scrollTop: 200,
            ownerDocument: {
                defaultView: {
                    getComputedStyle: () => ({ scrollPaddingBlockStart: '100px' }),
                },
            } as unknown as Document,
            querySelector: () => null,
            querySelectorAll: () => [],
        });
        expect(getViewportVisibility(insetContainer, 4, layout, 0, { preferLayout: true })).toEqual({
            range: {
                start: 3,
                end: 4,
            },
            mostVisiblePage: 3,
        });
    });
});
