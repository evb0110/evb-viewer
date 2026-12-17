// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type App, type Ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import { DESKTOP_EDITOR_READER_COMMAND_SURFACE } from '@app/utils/readerCommandSurface';
import { createDefaultWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { TOcrPopupPresenter } from '@app/modules/ocr-panel/public/runtime';
import WorkspacePdfToolbarView from '@app/modules/workspace-shell/components/WorkspacePdfToolbarView.vue';
import { cast } from '@tests/helpers/cast';

// Only the toolbar's OCR slot: the trigger and its running dot.
vi.mock('@app/modules/pdf-viewer/public/component-exports/pdfToolbar', () => ({
    PdfToolbar: defineComponent({
        inheritAttrs: false,
        setup:
            (_props, { slots }) =>
            () =>
                h('nav', slots.ocr?.()),
    }),
}));

let app: App | null = null;
let host: HTMLElement | null = null;

afterEach(() => {
    app?.unmount();
    host?.remove();
    app = null;
    host = null;
});

function mountToolbar(ocrActive: Ref<boolean>) {
    host = document.createElement('div');
    document.body.append(host);
    // What the presentation reports while the run recognizes or applies: the trigger stays enabled.
    const snapshot = { ...createDefaultWorkspaceToolbarSnapshot(), hasPdf: true, totalPages: 4, ocrTriggerDisabled: false };
    const onOpen = vi.fn();
    app = createApp({
        render: () =>
            h(WorkspacePdfToolbarView, {
                snapshot,
                toolbarSurface: DESKTOP_EDITOR_READER_COMMAND_SURFACE,
                isFullscreen: false,
                fullscreenSupported: true,
                isOpeningDocument: false,
                ocrWorkingCopyPath: requireDocumentRef('/docs/ocr.pdf'),
                ocr: cast<TOcrPopupPresenter>({ isActive: ocrActive }),
                ocrPopupOpen: false,
                zoomDropdownOpen: false,
                pageDropdownOpen: false,
                'onUpdate:ocrPopupOpen': onOpen,
            }),
    });
    app.component(
        'AppTooltip',
        defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { slots }) =>
                () =>
                    slots.default?.(),
        }),
    );
    app.component(
        'AppButton',
        defineComponent({
            props: { disabled: { type: Boolean, default: false } },
            emits: ['click'],
            setup:
                (props, { slots, emit }) =>
                () =>
                    h('button', { disabled: props.disabled, onClick: () => emit('click') }, slots.default?.()),
        }),
    );
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.mount(host);
    return { host, onOpen };
}

describe('reader toolbar OCR trigger', () => {
    it('keeps the OCR trigger enabled during a hidden run without rendering a duplicate pulsing dot', async () => {
        const ocrActive = ref(false);
        const { host, onOpen } = mountToolbar(ocrActive);
        expect(host.querySelector('.ocr-running-dot')).toBeNull();

        ocrActive.value = true;
        await nextTick();
        expect(host.querySelector('.ocr-running-dot')).toBeNull();
        const trigger = host.querySelector('button')!;
        expect(trigger.disabled).toBe(false);
        trigger.click();
        expect(onOpen).toHaveBeenCalledWith(true);

        ocrActive.value = false;
        await nextTick();
        expect(host.querySelector('.ocr-running-dot')).toBeNull();
    });
});
