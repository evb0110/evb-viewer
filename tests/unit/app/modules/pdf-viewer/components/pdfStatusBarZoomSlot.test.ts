// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type App } from 'vue';
import PdfStatusBar from '@app/modules/pdf-viewer/components/PdfStatusBar.vue';

const SlotStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});

describe('the status bar zoom', () => {
    let app: App | null = null;
    let host: HTMLElement | null = null;

    afterEach(() => {
        app?.unmount();
        host?.remove();
    });

    it('keeps the box of the widest zoom it can show, so a zoom change moves nothing beside it', async () => {
        const zoomLabel = ref('Zoom: 75%');
        const saveState = ref<'clean' | 'idle'>('clean');
        app = createApp({
            render: () =>
                h(PdfStatusBar, {
                    filePath: '/documents/long/path/to/file.pdf',
                    fileSizeLabel: '1.2 MB',
                    zoomLabel: zoomLabel.value,
                    canShowInFolder: true,
                    showInFolderTooltip: 'Show in folder',
                    showInFolderAriaLabel: 'Show in folder',
                    saveState: saveState.value,
                    saveDotTooltip: 'Saved',
                    saveDotAriaLabel: 'Saved',
                    canSave: false,
                }),
        });
        app.component('AppTooltip', SlotStub);
        app.component('AppIcon', SlotStub);
        host = document.createElement('div');
        document.body.append(host);
        app.mount(host);

        const zoom = () => host!.querySelector<HTMLElement>('.status-bar-zoom')!;
        // The slot reserves the largest zoom (1000%) in the current locale, outside the item's text.
        expect(zoom().dataset.zoomWidest).toBe('status.zoomValue:{"zoom":1000}');
        expect(zoom().textContent!.trim()).toBe('Zoom: 75%');
        expect(host.querySelector('.status-save-label')?.textContent?.trim()).toBe('status.saved');

        zoomLabel.value = 'Zoom: 125%';
        await nextTick();
        expect(zoom().dataset.zoomWidest).toBe('status.zoomValue:{"zoom":1000}');
        expect(zoom().textContent!.trim()).toBe('Zoom: 125%');
        // Long work shows in its pane's activity chip; the status bar carries no activity of its own.
        expect(host.querySelector('[role="status"]')).toBeNull();

        saveState.value = 'idle';
        await nextTick();
        const saveButton = host.querySelector<HTMLButtonElement>('.status-save-dot-button');
        expect(saveButton?.disabled).toBe(true);
        expect(saveButton?.classList.contains('is-idle')).toBe(true);
        expect(host.querySelector('.status-save-label')).toBeNull();
    });
});
