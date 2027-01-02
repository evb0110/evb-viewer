// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type App, type PropType } from 'vue';
import { createReaderToolbarSurface } from '@app/utils/readerCommandSurface';
import { createDefaultWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { IBrowserMenuCommandItem } from '@app/composables/useBrowserMenuItems';
import ToolbarOverflowMenu from '@app/components/toolbar/ToolbarOverflowMenu.vue';

let app: App | null = null;

afterEach(() => {
    app?.unmount();
    app = null;
    document.body.innerHTML = '';
    vi.unstubAllGlobals();
});

function mountToolbar() {
    vi.stubGlobal('useRoute', () => ({ path: '/' }));
    vi.stubGlobal('useCompactViewport', () => ({ isCompactViewport: ref(false) }));
    const host = document.createElement('div');
    const row = document.createElement('div');
    row.id = 'editor-global-reader-tasks';
    document.body.append(row, host);
    const open = ref(false);
    const info = ref({
        ...createDefaultWorkspaceToolbarSnapshot(),
        hasPdf: true,
        totalPages: 4,
        ocrTriggerDisabled: false,
        scanCleanupDisabled: true,
    });
    const ocr = ref(true);
    const onOpenOcr = vi.fn();
    const onExportDocx = vi.fn();
    const onRepairSave = vi.fn();
    const onOptimizePdf = vi.fn();
    const onInsertPages = vi.fn();
    app = createApp({
        render: () =>
            h(ToolbarOverflowMenu, {
                open: open.value,
                documentInfo: info.value,
                surface: createReaderToolbarSurface({ ocr: ocr.value, scanCleanup: true }),
                compactAppCommands: [],
                scanCleanupRunning: false,
                scanCleanupLabel: '',
                equalizePageWidths: false,
                documentBusy: false,
                fullscreenSupported: true,
                hasPdf: true,
                isFullscreen: false,
                'onUpdate:open': (value: boolean) => {
                    open.value = value;
                },
                onOpenOcr,
                onExportDocx,
                onRepairSave,
                onOptimizePdf,
                onInsertPages,
            }),
    });
    app.component(
        'AppDropdownMenu',
        defineComponent({
            inheritAttrs: false,
            props: { open: Boolean, items: { type: Array as PropType<IBrowserMenuCommandItem[]>, required: true } },
            emits: ['update:open'],
            setup:
                (props, { slots, emit }) =>
                () =>
                    h('div', [
                        h('div', { onClick: () => emit('update:open', !props.open) }, slots.default?.()),
                        ...(props.open
                            ? props.items.map((item) =>
                                  h('button', { disabled: item.disabled, role: 'menuitem', onClick: () => item.onSelect() }, item.label),
                              )
                            : []),
                    ]),
        }),
    );
    app.component(
        'AppModal',
        defineComponent({
            inheritAttrs: false,
            props: { open: Boolean },
            emits: ['update:open'],
            setup:
                (props, { slots, emit }) =>
                () =>
                    props.open
                        ? h('div', [
                              h('button', { 'data-modal-close': '', onClick: () => emit('update:open', false) }, 'Close'),
                              ...(slots.body?.() ?? []),
                          ])
                        : null,
        }),
    );
    app.component(
        'AppTooltip',
        defineComponent({
            inheritAttrs: false,
            setup:
                (_, { slots }) =>
                () =>
                    slots.default?.(),
        }),
    );
    app.component('AppInput', defineComponent({ setup: () => () => h('input') }));
    app.component('AppButton', defineComponent({ setup: () => () => h('button') }));
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.mount(host);
    const item = (label: string) =>
        [...document.querySelectorAll<HTMLButtonElement>('[role=menuitem]')].find((button) => button.textContent?.trim() === label);
    return { row, host, onOpenOcr, onExportDocx, onRepairSave, onOptimizePdf, onInsertPages, info, ocr, item };
}

describe('reader task menus', () => {
    it('keeps the progress command available during a hidden run without a duplicate pulsing dot', async () => {
        const { row, info, item, onOpenOcr, ocr } = mountToolbar();
        const scan = row.querySelector<HTMLButtonElement>('button[aria-label="toolbar.scanAndOcr"]')!;
        scan.click();
        await nextTick();
        expect(item('toolbar.cleanUpScan')?.disabled).toBe(true);
        expect(item('menu.exportDocx')).toBeUndefined();
        expect(item('toolbar.crop')).toBeUndefined();
        expect(item('toolbar.recognizeText')?.disabled).toBe(false);
        info.value.isMutationLocked = true;
        await nextTick();
        expect(row.querySelector('.ocr-running-dot')).toBeNull();
        item('toolbar.recognizeText')!.click();
        await nextTick();
        expect(onOpenOcr).toHaveBeenCalledOnce();
        expect(scan.getAttribute('aria-expanded')).toBe('false');
        info.value.ocrTriggerDisabled = true;
        scan.click();
        await nextTick();
        expect(item('toolbar.recognizeText')?.disabled).toBe(true);
        ocr.value = false;
        await nextTick();
        expect(item('toolbar.recognizeText')).toBeUndefined();
    });

    it('offers a working Cancel command in File throughout a Word export', async () => {
        const { host, info, item, onExportDocx } = mountToolbar();
        info.value.canExportDocx = true;
        host.querySelector<HTMLButtonElement>('button[aria-label="toolbar.moreTools"]')!.click();
        await nextTick();
        item('menu.file')!.click();
        await nextTick();
        expect(item('menu.exportDocx')?.disabled).toBe(false);
        info.value.isExportingDocx = true;
        info.value.isMutationLocked = true;
        await nextTick();
        expect(item('menu.exportDocx')).toBeUndefined();
        item('toolbar.cancelDocxExport')!.click();
        expect(onExportDocx).toHaveBeenCalledOnce();
    });

    it('keeps Repair, Optimize, Pages and Annotate visible and disabled when unavailable', async () => {
        const { host, info, item, onRepairSave, onOptimizePdf, onInsertPages } = mountToolbar();
        info.value.isDjvuMode = true;
        info.value.viewerCapabilities = {
            ...info.value.viewerCapabilities,
            repairSave: false,
            optimizePdf: false,
            pdfMutationActions: false,
        };
        host.querySelector<HTMLButtonElement>('button[aria-label="toolbar.moreTools"]')!.click();
        await nextTick();
        expect(item('mobile.annotate')).toBeDefined();
        expect(item('sidebar.pages')).toBeDefined();

        item('menu.file')!.click();
        await nextTick();
        const repair = item('menu.repairAndSave');
        const optimize = item('menu.optimizePdfForInteraction');
        expect(repair?.disabled).toBe(true);
        expect(repair?.getAttribute('aria-disabled')).toBe('true');
        expect(optimize?.disabled).toBe(true);
        expect(optimize?.getAttribute('aria-disabled')).toBe('true');
        repair?.click();
        optimize?.click();
        expect(onRepairSave).not.toHaveBeenCalled();
        expect(onOptimizePdf).not.toHaveBeenCalled();

        host.querySelector<HTMLButtonElement>('[data-modal-close]')!.click();
        await nextTick();
        item('sidebar.pages')!.click();
        await nextTick();
        const insert = item('menu.insertPages');
        expect(insert?.disabled).toBe(true);
        expect(insert?.getAttribute('aria-disabled')).toBe('true');
        insert?.click();
        expect(onInsertPages).not.toHaveBeenCalled();
    });
});
