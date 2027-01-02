// @vitest-environment happy-dom

import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { computed, createApp, defineComponent, h, shallowRef, nextTick, ref } from 'vue';
import type { TPageSelection } from '@contracts/pageNumbers';
import { usePdfThumbnailSelection } from '@app/modules/pdf-viewer/thumbnails/usePdfThumbnailSelection';

import PdfPageContextMenu from '@app/modules/pdf-viewer/components/PdfPageContextMenu.vue';
import PdfSidebarPageNumbering from '@app/modules/pdf-viewer/components/PdfSidebarPageNumbering.vue';
import {
    createEmptyPageSelection,
    createExplicitPageSelection,
    createRangePageSelection,
    invertPageSelection,
    pageSelectionCount,
    remapPageSelectionThroughIdentityDelta,
} from '@pdf-core/pdfPageSelection';

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: { range?: string; total?: number }) => `${key}${params ? JSON.stringify(params) : ''}`,
    }),
}));
vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({ presentNoticeToast: vi.fn() }),
}));

async function mountNumberingPanel(options: { isDjvuMode?: boolean; openingPage?: number | null; totalPages?: number } = {}) {
    const totalPages = options.totalPages ?? 20;
    const selected = shallowRef<TPageSelection>(createEmptyPageSelection(totalPages));
    const openingUpdates: Array<number | null> = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({
        setup: () => () =>
            h('div', [
                h(PdfSidebarPageNumbering, {
                    totalPages,
                    selectedPageSelection: selected.value,
                    isDjvuMode: options.isDjvuMode ?? false,
                    openingPage: options.openingPage ?? null,
                    'onUpdate:selectedPageSelection': (selection: TPageSelection) => {
                        selected.value = selection;
                    },
                    'onUpdate:openingPage': (page: number | null) => {
                        openingUpdates.push(page);
                    },
                }),
                h('output', { class: 'selection-count' }, String(pageSelectionCount(selected.value))),
            ]),
    });
    app.component(
        'AppCollapsible',
        defineComponent({
            props: { open: { type: Boolean, default: false } },
            emits: ['update:open'],
            setup:
                (props, { slots }) =>
                () =>
                    h('div', [slots.default?.({ open: props.open }), slots.content?.()]),
        }),
    );
    app.component('AppIcon', { render: () => h('span') });
    for (const name of ['AppFormField', 'AppRadioGroup', 'AppSelect']) {
        app.component(
            name,
            defineComponent({
                setup:
                    (_props, { slots }) =>
                    () =>
                        h('div', slots.default?.()),
            }),
        );
    }
    app.component(
        'AppInputNumber',
        defineComponent({
            inheritAttrs: false,
            props: {
                disabled: { type: Boolean, default: false },
                modelValue: { type: Number, default: 1 },
            },
            setup:
                (props, { attrs }) =>
                () =>
                    h('input', {
                        ...attrs,
                        type: 'number',
                        disabled: props.disabled,
                        value: props.modelValue,
                    }),
        }),
    );
    app.component(
        'AppButton',
        defineComponent({
            inheritAttrs: false,
            props: { disabled: { type: Boolean, default: false } },
            setup:
                (props, { attrs, slots }) =>
                () =>
                    h('button', { ...attrs, disabled: props.disabled }, slots.default?.()),
        }),
    );
    app.component(
        'AppInput',
        defineComponent({
            props: { modelValue: { type: String, default: '' } },
            emits: ['update:modelValue'],
            setup:
                (props, { attrs, emit }) =>
                () =>
                    h('input', {
                        ...attrs,
                        value: props.modelValue,
                        onInput: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).value),
                    }),
        }),
    );
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        host.remove();
    });
    await nextTick();
    const input = host.querySelector<HTMLInputElement>('#page-label-range-input')!;
    async function type(text: string) {
        input.value = text;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        await nextTick();
    }
    return { host, input, openingUpdates, selected, type };
}

describe('page numbering selection input', () => {
    it('selects each valid draft and retains the last accepted selection during invalid input', async () => {
        const { host, input, type } = await mountNumberingPanel();
        await type('2');
        expect(input.value).toBe('2');
        expect(host.querySelector('output')?.textContent).toBe('1');
        expect(host.querySelector('#page-label-target-summary')?.textContent).toContain('2');
        await type('2-');
        expect(input.value).toBe('2-');
        expect(host.querySelector('output')?.textContent).toBe('1');
        expect(host.querySelector('#page-label-target-summary')?.textContent).toBe('pageNumbering.rangeError');
        await type('2-4');
        expect(input.value).toBe('2-4');
        expect(host.querySelector('output')?.textContent).toBe('3');
        expect(host.querySelector('#page-label-target-summary')?.textContent).toContain('2-4');
    });

    it('keeps Opening Page and Reset visible and disabled when unset or on DjVu', async () => {
        const pdfPanel = await mountNumberingPanel({ openingPage: null });
        const pdfReset = pdfPanel.host.querySelector<HTMLButtonElement>('[data-testid="opening-page-reset-button"]');
        const pdfOpeningInput = pdfPanel.host.querySelector<HTMLInputElement>('#pdf-opening-page-input');
        expect(pdfReset).not.toBeNull();
        expect(pdfReset?.disabled).toBe(true);
        expect(pdfOpeningInput?.disabled).toBe(false);
        pdfReset?.click();
        expect(pdfPanel.openingUpdates).toEqual([]);

        const djvuPanel = await mountNumberingPanel({ isDjvuMode: true, openingPage: 3 });
        const disclosure = djvuPanel.host.querySelector<HTMLButtonElement>('.pdf-sidebar-pages-disclosure');
        const djvuReset = djvuPanel.host.querySelector<HTMLButtonElement>('[data-testid="opening-page-reset-button"]');
        const djvuOpeningInput = djvuPanel.host.querySelector<HTMLInputElement>('#pdf-opening-page-input');
        expect(disclosure?.disabled).toBe(true);
        expect(djvuOpeningInput).not.toBeNull();
        expect(djvuOpeningInput?.disabled).toBe(true);
        expect(djvuReset).not.toBeNull();
        expect(djvuReset?.disabled).toBe(true);
    });

    it('keeps Set opening page visible and disabled in the page context menu on DjVu', async () => {
        const setOpening = vi.fn();
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(() =>
            h(PdfPageContextMenu, {
                menu: {
                    visible: true,
                    x: 10,
                    y: 20,
                    clickedPage: 2,
                    pages: [2],
                },
                style: {},
                isOperationInProgress: false,
                isDjvuMode: true,
                openingPage: null,
                'onSet-opening-page': setOpening,
            }),
        );
        app.component('AppIcon', { render: () => h('span') });
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });
        await nextTick();

        const setButton = Array.from(host.querySelectorAll<HTMLButtonElement>('button')).find((button) =>
            button.textContent?.includes('pageOps.setOpeningPage'),
        );
        expect(setButton).not.toBeUndefined();
        expect(setButton?.disabled).toBe(true);
        setButton?.click();
        expect(setOpening).not.toHaveBeenCalled();
    });
});

function createSelectionHarness(
    options: {
        currentPage?: number;
        keyboardMove?: 'move' | 'reorder';
        scrollPageIntoKeyboardView?: (page: number) => void | Promise<void>;
        selectedPages?: number[];
        totalPages?: number;
        pageSelection?: TPageSelection | null;
    } = {},
) {
    const totalPages = ref(options.totalPages ?? 5);
    const currentPage = ref(options.currentPage ?? 2);
    const selectedPages = ref(options.selectedPages ?? [2, 4]);
    const selectedPageSelection = ref<TPageSelection | null>(options.pageSelection ?? null);
    const onSelectedPagesChange = vi.fn((pages: number[]) => {
        selectedPages.value = pages;
    });
    const onSelectionRefused = vi.fn();
    const onPageSelectionChange = vi.fn((selection: TPageSelection) => {
        selectedPageSelection.value = selection;
    });
    const onMove = vi.fn();
    const onReorder = vi.fn();
    const focusPageElement = vi.fn();
    const onGoToPage = vi.fn();
    const onContextMenu = vi.fn();
    const scrollPageIntoKeyboardView = vi.fn(options.scrollPageIntoKeyboardView);
    const selection = usePdfThumbnailSelection({
        consumeClickSkip: () => false,
        currentPage: computed(() => currentPage.value),
        focusPageElement,
        isDragging: ref(false),
        isExternalDragOver: ref(false),
        markUserInteraction: vi.fn(),
        onContextMenu,
        onGoToPage,
        ...(options.keyboardMove === 'move' ? { onMove } : {}),
        ...(options.keyboardMove === 'reorder' ? { onReorder } : {}),
        onSelectionRefused,
        onSelectedPagesChange,
        ...(options.pageSelection === undefined
            ? {}
            : {
                  onPageSelectionChange,
                  selectedPageSelection: computed(() => selectedPageSelection.value),
              }),
        scrollPageIntoKeyboardView,
        selectedPages: computed(() => selectedPages.value),
        totalPages: computed(() => totalPages.value),
    });
    return {
        currentPage,
        focusPageElement,
        onGoToPage,
        onContextMenu,
        onPageSelectionChange,
        onMove,
        onReorder,
        onSelectionRefused,
        onSelectedPagesChange,
        scrollPageIntoKeyboardView,
        selection,
        selectedPages,
        selectedPageSelection,
        totalPages,
    };
}

function keyEvent(key: string, init: KeyboardEventInit = {}) {
    return new KeyboardEvent('keydown', {
        key,
        cancelable: true,
        ...init,
    });
}

describe('usePdfThumbnailSelection', () => {
    it('keeps a compact multi-page selection for a context action', () => {
        const pageSelection = {
            kind: 'range',
            pageCount: 1_000_000,
            startPage: 2,
            endPage: 100_002,
        } satisfies TPageSelection;
        const { onContextMenu, selection } = createSelectionHarness({
            pageSelection,
            totalPages: 1_000_000,
        });

        selection.handleThumbnailContextMenu(new MouseEvent('contextmenu'), 50_000);

        expect(onContextMenu).toHaveBeenCalledWith(
            expect.objectContaining({
                clickedPage: 50_000,
                selection: pageSelection,
            }),
        );
    });
    it('moves the focused selected pages with Alt+ArrowDown in the page model', () => {
        const { onMove, selection } = createSelectionHarness({
            currentPage: 2,
            keyboardMove: 'move',
            pageSelection: {
                kind: 'explicit',
                pageCount: 5,
                pages: [2, 4],
            },
        });

        const event = keyEvent('ArrowDown', { altKey: true });
        selection.handleContainerKeyDown(event);

        expect(event.defaultPrevented).toBe(true);
        expect(onMove).toHaveBeenCalledWith({
            pageCount: 5,
            ranges: [
                {
                    startPage: 2,
                    endPage: 2,
                },
                {
                    startPage: 4,
                    endPage: 4,
                },
            ],
            insertAt: 5,
        });
    });

    it('builds the legacy reorder permutation for Alt+ArrowUp', () => {
        const { onReorder, selection } = createSelectionHarness({
            currentPage: 2,
            keyboardMove: 'reorder',
            selectedPages: [2, 3],
        });

        const event = keyEvent('ArrowUp', { altKey: true });
        selection.handleContainerKeyDown(event);

        expect(event.defaultPrevented).toBe(true);
        expect(onReorder).toHaveBeenCalledWith([2, 3, 1, 4, 5]);
    });

    it('starts Shift+Arrow and Shift+Click from the current remapped endpoints instead of a stale pre-remap anchor', async () => {
        const { selection, selectedPages, selectedPageSelection, totalPages } = createSelectionHarness({
            totalPages: 6,
            currentPage: 1,
            selectedPages: [],
            pageSelection: createEmptyPageSelection(6),
        });

        selection.toggleSinglePageSelection(4);
        await nextTick();
        expect(selectedPages.value).toEqual([4]);

        // Sibling pane deletes page 1: external remap replaces selection with row 3 on 5 pages.
        totalPages.value = 5;
        selectedPageSelection.value = createExplicitPageSelection(5, [3]);
        selectedPages.value = [3];
        await nextTick();

        selection.handleContainerKeyDown(keyEvent('ArrowDown', { shiftKey: true }));
        await nextTick();
        expect(selectedPageSelection.value).toEqual(createRangePageSelection(5, 3, 4));
        expect(selectedPages.value).toEqual([3, 4]);

        // Another external remap moves [3, 4] -> [1, 2]; Shift+Click page 5 extends from mapped anchor 1, not stale 3.
        selectedPageSelection.value = createExplicitPageSelection(5, [1, 2]);
        selectedPages.value = [1, 2];
        await nextTick();

        selection.handleThumbnailClick(new MouseEvent('click', { shiftKey: true }), 5);
        expect(selectedPageSelection.value).toEqual(createRangePageSelection(5, 1, 5));
        expect(selectedPages.value).toEqual([1, 2, 3, 4, 5]);
    });

    it('narrows Shift+ArrowUp from page 2 to page 1 after inverting 4-6 and deleting 3-6', async () => {
        const remapped = remapPageSelectionThroughIdentityDelta(invertPageSelection(createRangePageSelection(6, 4, 6)), {
            previousPageCount: 6,
            nextPageCount: 2,
            ranges: [
                { kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 2 },
                { kind: 'delete', fromPageNumber: 3, count: 4 },
            ],
        })!;
        const { selection, selectedPageSelection, selectedPages } = createSelectionHarness({
            totalPages: 2,
            currentPage: 2,
            selectedPages: [1, 2],
            pageSelection: remapped,
        });

        selection.handleContainerKeyDown(keyEvent('ArrowUp', { shiftKey: true }));
        await nextTick();

        expect(selectedPageSelection.value).toEqual(createRangePageSelection(2, 1, 1));
        expect(selectedPages.value).toEqual([1]);
    });
});
