// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, shallowReactive } from 'vue';
import { requirePageIndex } from '@contracts/pageNumbers';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IScrollToPageOptions } from '@app/modules/pdf-viewer/engine/pdf-outline-navigation/scrollToPageOptions';
import PdfThumbnails from '@app/modules/pdf-viewer/components/PdfThumbnails.vue';
import {
    createDocumentThumbnailSourceHarness,
    installDocumentThumbnailListEnvironment,
    restoreDocumentThumbnailListEnvironment,
    settleDocumentThumbnailList,
    triggerDocumentThumbnailResize,
} from '@tests/helpers/document-viewer/documentThumbnailListHarness';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, parameters?: Record<string, string | number>) =>
            parameters ? `${key}:${String(Object.values(parameters)[0])}` : key,
    }),
}));

// The reorder/file-drop composable reaches for the app's toast store,
// which no unit environment provides; the rail's keyboard contract does not
// depend on it.
vi.mock('@app/modules/pdf-viewer/runtime/composables/pdf/usePageDragDrop', async () => {
    const vue = await import('vue');
    return {
        usePageDragDrop: () => ({
            isDragging: vue.ref(false),
            isExternalDragOver: vue.ref(false),
            draggedPages: vue.ref([] as number[]),
            dropInsertIndex: vue.ref(null),
            handleMouseDown: () => undefined,
            handlePointerCancel: () => undefined,
            consumeClickSkip: () => false,
            handleDragEnter: () => undefined,
            handleDragOver: () => undefined,
            handleDragLeave: () => undefined,
            handleExternalDrop: () => undefined,
        }),
    };
});

const PassThroughStub = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('span', slots.default?.()),
});

interface IThumbnailHarnessState {
    bookmarkItems?: readonly IPdfBookmarkEntry[];
    pageLabels?: string[];
    currentPage: number;
    isResizing: boolean;
    selectedPages: number[];
    totalPages: number;
}

const activeUnmounts = new Set<() => void>();

beforeEach(installDocumentThumbnailListEnvironment);
afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    restoreDocumentThumbnailListEnvironment();
});

async function mountThumbnails(
    overrides: Partial<IThumbnailHarnessState> = {},
    setupHarness?: (harness: ReturnType<typeof createDocumentThumbnailSourceHarness>) => void,
) {
    const state = shallowReactive<IThumbnailHarnessState>({
        currentPage: 3,
        isResizing: false,
        selectedPages: [2],
        totalPages: 12,
        ...overrides,
    });
    const harness = createDocumentThumbnailSourceHarness(state.totalPages);
    setupHarness?.(harness);
    const { source } = harness;
    const goToPage: Array<{
        page: number;
        options?: IScrollToPageOptions | undefined;
    }> = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfThumbnails, {
                    source,
                    currentPage: state.currentPage,
                    totalPages: state.totalPages,
                    selectedPages: state.selectedPages,
                    isResizing: state.isResizing,
                    bookmarkItems: state.bookmarkItems,
                    pageLabels: state.pageLabels,
                    'onGo-to-page': (page: number, options?: IScrollToPageOptions) =>
                        goToPage.push({
                            page,
                            options,
                        }),
                    'onUpdate:selected-pages': (pages: number[]) => {
                        state.selectedPages = pages;
                    },
                }),
        }),
    );
    app.component('AppIcon', PassThroughStub);
    app.component('AppTooltip', PassThroughStub);
    app.mount(host);
    await settleDocumentThumbnailList();
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return {
        goToPage,
        harness,
        host,
        state,
    };
}

function rows(host: HTMLElement) {
    return [...host.querySelectorAll<HTMLElement>('[data-thumbnail-page]')];
}

function row(host: HTMLElement, page: number) {
    const found = host.querySelector<HTMLElement>(`[data-thumbnail-page="${page}"]`);
    expect(found).not.toBeNull();
    return found!;
}

function tabStopPages(host: HTMLElement) {
    return rows(host)
        .filter((element) => element.getAttribute('tabindex') === '0')
        .map((element) => Number(element.dataset.thumbnailPage));
}

function pressKey(target: HTMLElement, key: string, init: KeyboardEventInit = {}) {
    const event = new KeyboardEvent('keydown', {
        key,
        bubbles: true,
        cancelable: true,
        ...init,
    });
    target.dispatchEvent(event);
    return event;
}

function bookmark(title: string, page: number | null, items: readonly IPdfBookmarkEntry[] = []): IPdfBookmarkEntry {
    return {
        title,
        pageIndex: page === null ? null : requirePageIndex(page - 1),
        items,
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
    };
}

describe('PdfThumbnails page labels and selection', () => {
    it('shows only distinct labels and settled section titles without replacing the page number or changing row geometry', async () => {
        const { host, state, harness } = await mountThumbnails({ totalPages: 5 });
        const lines = (page: number) =>
            [...row(host, page).querySelectorAll('[data-document-thumbnail-label] > span')].map((line) => line.textContent);
        expect(lines(1)).toEqual(['annotations.page 1']);
        const canvas = row(host, 2).querySelector('canvas');
        const initialHeight = row(host, 2).style.height;
        const initialCalls = harness.renderCalls.length;
        state.pageLabels = ['i', 'ii', '', '4', '1'];
        state.bookmarkItems = [
            bookmark('Unresolved', null),
            bookmark('Part one', 2, [bookmark('Introduction', 2), bookmark('   ', 3)]),
            bookmark('النص', 5),
        ];
        await settleDocumentThumbnailList();
        expect(lines(1)).toEqual(['annotations.page 1', 'sidebar.pageLabel:i']);
        expect(lines(2)).toEqual(['annotations.page 2', 'sidebar.pageLabel:ii', 'Introduction']);
        expect(lines(3)).toEqual(['annotations.page 3', 'Introduction']);
        expect(lines(4)).toEqual(['annotations.page 4', 'Introduction']);
        expect(lines(5)).toEqual(['annotations.page 5', 'sidebar.pageLabel:1', 'النص']);
        expect(row(host, 2).getAttribute('aria-description')).toBe('sidebar.pageLabel:ii, Introduction');
        expect(row(host, 2).style.height).toBe(initialHeight);
        expect(canvas).not.toBeNull();
        expect(row(host, 2).querySelector('canvas')).toBe(canvas);
        expect(harness.renderCalls).toHaveLength(initialCalls);
    });

    it('checks a page without navigating and navigates from the label without changing the selection', async () => {
        const { host, goToPage, state } = await mountThumbnails({ selectedPages: [] });
        const checkbox = row(host, 1).querySelector('button')!;
        checkbox.click();
        await settleDocumentThumbnailList();
        expect(checkbox.getAttribute('aria-pressed')).toBe('true');
        expect(row(host, 1).getAttribute('aria-selected')).toBe('true');
        expect(row(host, 1).hasAttribute('aria-current')).toBe(false);
        expect(row(host, 3).getAttribute('aria-current')).toBe('page');
        expect(row(host, 3).getAttribute('aria-selected')).toBe('false');
        expect(goToPage).toEqual([]);

        row(host, 2).querySelector<HTMLElement>('[data-document-thumbnail-label]')!.click();
        expect(goToPage).toEqual([{ page: 2, options: { navigationSource: 'thumbnail' } }]);
        expect(state.selectedPages).toEqual([1]);
    });

    it('resizes the preview next to the labels and retains its canvas during drag', async () => {
        const { host, harness, state } = await mountThumbnails({ currentPage: 1, totalPages: 500 });
        const preview = row(host, 1);
        const narrowHeight = Number.parseFloat(preview.style.height);
        const firstWidth = harness.renderRequests[0]!.widthPx;
        expect(firstWidth).toBeLessThan(220);
        expect(rows(host).length).toBeLessThan(30);
        const painted = preview.querySelector('canvas');
        expect(painted).not.toBeNull();
        const calls = harness.renderCalls.length;
        state.isResizing = true;
        await nextTick();
        triggerDocumentThumbnailResize(host, 420);
        await nextTick();
        expect(preview.querySelector('canvas')).toBe(painted);
        expect(harness.renderCalls).toHaveLength(calls);
        expect(Number.parseFloat(preview.style.height)).toBeGreaterThan(narrowHeight);
        state.isResizing = false;
        await settleDocumentThumbnailList();
        expect(harness.renderRequests.at(-1)!.widthPx).toBeGreaterThan(firstWidth);
        expect(harness.renderRequests.at(-1)!.widthPx).toBeLessThan(420);
    });
});

describe('PdfThumbnails keyboard navigation', () => {
    it('moves the tab stop and DOM focus with arrow keys without changing selection', async () => {
        const { goToPage, host, state } = await mountThumbnails();
        const currentRow = row(host, 3);
        currentRow.focus();

        const event = pressKey(currentRow, 'ArrowDown');
        await settleDocumentThumbnailList();
        expect(document.activeElement).toBe(row(host, 4));

        expect(event.defaultPrevented).toBe(true);
        expect(tabStopPages(host)).toEqual([4]);
        expect(state.selectedPages).toEqual([2]);
        expect(goToPage).toEqual([]);
    });

    it('activates the focused row with Enter and Space', async () => {
        const { goToPage, host } = await mountThumbnails();
        const currentRow = row(host, 3);
        currentRow.focus();
        pressKey(currentRow, 'ArrowDown');
        await settleDocumentThumbnailList();
        expect(document.activeElement).toBe(row(host, 4));

        pressKey(row(host, 4), 'Enter');
        pressKey(row(host, 4), ' ');

        expect(goToPage).toEqual([
            {
                page: 4,
                options: { navigationSource: 'thumbnail' },
            },
            {
                page: 4,
                options: { navigationSource: 'thumbnail' },
            },
        ]);
    });

    it('extends the selection with Shift+Arrow and carries the roving focus along', async () => {
        const { host, state } = await mountThumbnails({ selectedPages: [] });
        const currentRow = row(host, 3);
        currentRow.focus();

        pressKey(currentRow, 'ArrowDown', { shiftKey: true });
        await settleDocumentThumbnailList();
        expect(document.activeElement).toBe(row(host, 4));

        expect(state.selectedPages).toEqual([3, 4]);
        expect(tabStopPages(host)).toEqual([4]);
    });

    it('reveals a row outside the mounted window before moving focus to it', async () => {
        const { host } = await mountThumbnails({
            currentPage: 3,
            selectedPages: [],
            totalPages: 300,
        });
        expect(rows(host).map((element) => Number(element.dataset.thumbnailPage))).not.toContain(300);

        row(host, 3).focus();
        pressKey(row(host, 3), 'End');
        await settleDocumentThumbnailList();

        expect(tabStopPages(host)).toEqual([300]);
        expect(document.activeElement).toBe(row(host, 300));
    });

    it('retries a failed thumbnail when activated with Enter or Space', async () => {
        const { goToPage, harness, host } = await mountThumbnails({}, (created) => {
            created.behaviors.set(4, 'fail');
        });
        expect(row(host, 4).hasAttribute('data-thumbnail-render-error')).toBe(true);
        const attemptsBefore = harness.renderCalls.filter((page) => page === 4).length;

        harness.behaviors.set(4, 'succeed');
        row(host, 3).focus();
        pressKey(row(host, 3), 'ArrowDown');
        await settleDocumentThumbnailList();
        pressKey(row(host, 4), 'Enter');
        await settleDocumentThumbnailList();

        expect(goToPage).toEqual([{ page: 4, options: { navigationSource: 'thumbnail' } }]);
        expect(harness.renderCalls.filter((page) => page === 4).length).toBeGreaterThan(attemptsBefore);
        expect(row(host, 4).hasAttribute('data-thumbnail-render-error')).toBe(false);
    });
});
