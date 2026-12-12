// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick, type Component } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import { materializePageSelection } from '@pdf-core/pdfPageSelection';
import PdfCropDialog from '@app/modules/pdf-viewer/components/PdfCropDialog.vue';
import PdfExportScopeDialog from '@app/modules/pdf-viewer/components/PdfExportScopeDialog.vue';
import PdfPrintDialog from '@app/modules/pdf-viewer/components/PdfPrintDialog.vue';
import DocumentPasswordDialog from '@app/modules/workspace-shell/components/DocumentPasswordDialog.vue';
import { useDocumentPasswordPrompt } from '@app/modules/workspace-shell/composables/useDocumentPasswordPrompt';

vi.mock('vue-i18n', async () => {
    const { ref } = await import('vue');
    const { default: messages } = await import('@i18n-app/messages/en');
    return { useI18n: () => ({ locale: ref('en'), getLocaleMessage: () => messages }) };
});

const modal = defineComponent({
    setup(_, { slots }) {
        return () => h('div', [h('main', slots.body?.()), h('footer', slots.footer?.())]);
    },
});

const input = defineComponent({
    props: { modelValue: [String, Number] },
    setup(props, { emit }) {
        return () =>
            h('input', {
                value: props.modelValue,
                onInput: (event: Event) => {
                    if (event.target instanceof HTMLInputElement) {
                        emit('update:modelValue', event.target.value);
                    }
                },
            });
    },
});

function mountDialog(dialog: Component, props: Record<string, unknown> = {}) {
    const host = document.createElement('div');
    const app = createApp(dialog, props);
    app.component('UModal', modal);
    app.component(
        'UButton',
        defineComponent({
            props: { label: String },
            setup(button, { slots }) {
                return () => h('button', slots.default?.() ?? button.label);
            },
        }),
    );
    app.component(
        'UFormField',
        defineComponent({
            props: { label: String },
            setup(field, { slots }) {
                return () => h('label', [field.label, slots.default?.()]);
            },
        }),
    );
    app.component('UInput', input);
    app.component('UInputNumber', input);
    app.component('URadioGroup', defineComponent({ setup: () => () => null }));
    app.component('UIcon', defineComponent({ setup: () => () => null }));
    app.mount(host);
    onTestFinished(() => app.unmount());
    return host;
}

const pageProps = { open: true, totalPages: 2, currentPage: 1, selectedPages: [] };

it('uses a single column below the Crop layout threshold and lets the action group wrap', () => {
    const host = mountDialog(PdfCropDialog, {
        ...pageProps,
        initialMargins: { top: 0, bottom: 0, left: 0, right: 0 },
        geometry: { rotation: 0, userUnit: 1, cropBox: null, mediaBox: { x: 0, y: 0, width: 612, height: 792 } },
    });
    const preview = host.querySelector('.crop-preview-container');
    const margins = preview?.nextElementSibling;
    expect(preview?.closest('[class~="@container"]')).toBeTruthy();
    expect(preview?.parentElement?.classList).toContain('flex-col');
    expect(preview?.parentElement?.classList).toContain('@min-[20rem]:flex-row');
    expect(margins?.classList).toContain('min-w-0');
    expect(margins?.querySelectorAll('input.w-full')).toHaveLength(4);
    expect(Array.from(host.querySelectorAll('footer > .flex-wrap > button'), (button) => button.textContent)).toEqual([
        'Cancel',
        'Apply Crop',
    ]);
});

it.each([
    ['print', PdfPrintDialog, { defaultViewMode: 'single', isPreparing: false, status: null }],
    ['export', PdfExportScopeDialog, { mode: 'images' }],
] as const)('reserves two lines at narrow widths for the %s summary and its linked error', async (kind, dialog, props) => {
    const host = mountDialog(dialog, { ...pageProps, ...props });
    const rangeField = host.querySelector<HTMLInputElement>('input[aria-describedby]')!;
    const summaryId = rangeField.getAttribute('aria-describedby');
    const summary = host.querySelector(`[id="${summaryId}"]`);
    expect(summary?.closest('[class~="@container"]')).toBeTruthy();
    expect(summary?.classList).toContain('@max-[27rem]:[min-block-size:2lh]');
    expect(summary?.textContent).toMatch(kind === 'print' ? /^Printing/u : /will be exported/u);

    rangeField.dispatchEvent(new Event('focus'));
    rangeField.value = 'invalid';
    rangeField.dispatchEvent(new Event('input'));
    rangeField.dispatchEvent(new Event('blur'));
    await nextTick();
    expect(rangeField.getAttribute('aria-invalid')).toBe('true');
    expect(rangeField.getAttribute('aria-describedby')).toBe(summaryId);
    expect(summary?.textContent).toBe('Enter a valid page range.');
});

it('submits a list of pages and ranges for DOCX in document order', async () => {
    const onSubmit = vi.fn();
    const host = mountDialog(PdfExportScopeDialog, { ...pageProps, totalPages: 7, mode: 'docx', onSubmit });
    const field = host.querySelector<HTMLInputElement>('input[aria-describedby]')!;
    field.dispatchEvent(new Event('focus'));
    field.value = '5, 1-2, 5';
    field.dispatchEvent(new Event('input'));
    await nextTick();
    host.querySelector<HTMLButtonElement>('footer button:last-child')!.click();
    expect(onSubmit).toHaveBeenCalledOnce();
    expect(materializePageSelection(onSubmit.mock.calls[0]![0].pageSelection)).toEqual([1, 2, 5]);
});

it('allows an unbroken filename to wrap in the password prompt', () => {
    const prompt = useDocumentPasswordPrompt();
    const fileName = `${'a'.repeat(200)}.pdf`;
    const request = prompt.requestPassword(fileName);
    onTestFinished(() => prompt.closePasswordPrompt(request));
    const host = mountDialog(DocumentPasswordDialog);
    expect(host.querySelector('form p.wrap-anywhere')?.textContent).toContain(fileName);
});

it('wraps shared footer actions while preserving the fixed modal scroll gutter', async () => {
    vi.stubGlobal('defineAppConfig', <T>(config: T) => config);
    onTestFinished(() => {
        vi.unstubAllGlobals();
    });
    const { default: config } = await import('@app/app.config');
    expect(config.ui.modal.slots.footer.split(' ')).toEqual(expect.arrayContaining(['shrink-0', 'flex-wrap']));
    expect(config.ui.modal.variants.scrollable.false.footer.split(' ')).toEqual(
        expect.arrayContaining(['overflow-hidden', 'app-scroll-region--balanced']),
    );
});
