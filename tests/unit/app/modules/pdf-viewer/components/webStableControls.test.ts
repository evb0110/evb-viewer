// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { createApp, defineComponent, h, nextTick, ref, type Component } from 'vue';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import StartRecentFiles from '@app/modules/pdf-viewer/components/StartRecentFiles.vue';
import PdfStatusBar from '@app/modules/pdf-viewer/components/PdfStatusBar.vue';
import PdfAnnotationCommentsList from '@app/modules/pdf-viewer/components/PdfAnnotationCommentsList.vue';
import PdfToolbar from '@app/modules/pdf-viewer/components/PdfToolbar.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));

const SlotStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {
        label: String,
        disabled: Boolean,
        icon: String,
    },
    setup:
        (props, { attrs, slots }) =>
        () =>
            h(
                'button',
                {
                    ...attrs,
                    type: 'button',
                    disabled: props.disabled,
                },
                slots.default?.() ?? props.label,
            ),
});

const IconStub = defineComponent({
    inheritAttrs: false,
    props: { name: String },
    setup:
        (props, { attrs }) =>
        () =>
            h('span', { ...attrs, 'data-icon': props.name }),
});

function mountComponent(component: Component, renderProps: () => Record<string, unknown>) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({
        render: () => h(component, renderProps()),
    });
    app.component('AppTooltip', SlotStub);
    app.component('AppDropdownMenu', SlotStub);
    app.component('AppButton', ButtonStub);
    app.component('AppIcon', IconStub);
    app.component('AppModal', SlotStub);
    app.component(
        'AppInput',
        defineComponent({
            setup:
                (_props, { attrs }) =>
                () =>
                    h('input', attrs),
        }),
    );
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

describe('web controls stay in place instead of hiding', () => {
    it('keeps Clear History visible and disabled when recent files is empty', async () => {
        const recentFiles = ref<Array<{ originalPath: ReturnType<typeof requireDocumentRef>; fileName: string; timestamp: number }>>([]);
        const host = mountComponent(StartRecentFiles, () => ({ recentFiles: recentFiles.value }));

        const button = host.querySelector<HTMLButtonElement>('button.recent-clear');
        expect(button).not.toBeNull();
        expect(button?.disabled).toBe(true);

        recentFiles.value = [
            {
                originalPath: requireDocumentRef('/docs/sample.pdf'),
                fileName: 'sample.pdf',
                timestamp: Date.now(),
            },
        ];
        await nextTick();
        expect(button?.disabled).toBe(false);
    });

    it('keeps the status-bar save indicator in place and disabled while idle', () => {
        const host = mountComponent(PdfStatusBar, () => ({
            filePath: 'No file open',
            fileSizeLabel: '',
            zoomLabel: '',
            canShowInFolder: false,
            showInFolderTooltip: 'No file open',
            showInFolderAriaLabel: 'No file open',
            saveState: 'idle',
            saveDotTooltip: 'No file open',
            saveDotAriaLabel: 'No file open',
            canSave: false,
        }));

        const button = host.querySelector<HTMLButtonElement>('.status-save-dot-button');
        expect(button).not.toBeNull();
        expect(button?.disabled).toBe(true);
        expect(button?.classList.contains('is-idle')).toBe(true);
        expect(button?.querySelector('[data-icon]')?.getAttribute('data-icon')).toBe('i-ph-floppy-disk');
        expect(button?.querySelector('.status-save-label')).toBeNull();
    });

    it('keeps the annotation count (0) visible when the list is empty', () => {
        const host = mountComponent(PdfAnnotationCommentsList, () => ({
            comments: [],
            status: 'ready',
        }));

        const count = host.querySelector<HTMLElement>('.notes-count');
        expect(count).not.toBeNull();
        expect(count?.textContent?.trim()).toBe('(0)');
        expect(count?.style.display).not.toBe('none');
    });

    it('shows the Settings gear on the toolbar when the wide menubar is not hosting it', async () => {
        const showSettingsButton = ref(false);
        const openedSettings = vi.fn();
        const host = mountComponent(PdfToolbar, () => ({
            hasPdf: true,
            canSave: false,
            canUndo: false,
            canRedo: false,
            isSaving: false,
            isSavingAs: false,
            isAnySaving: false,
            isHistoryBusy: false,
            isFitWidthActive: false,
            isFitHeightActive: false,
            continuousScroll: true,
            showSidebar: false,
            dragMode: false,
            annotationTool: 'none',
            showSettingsButton: showSettingsButton.value,
            onOpenSettings: openedSettings,
        }));

        const settingsButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="toolbar.settings"]');
        expect(settingsButton()).toBeNull();

        showSettingsButton.value = true;
        await nextTick();
        expect(settingsButton()).not.toBeNull();
        settingsButton()?.click();
        expect(openedSettings).toHaveBeenCalledOnce();
    });
});
