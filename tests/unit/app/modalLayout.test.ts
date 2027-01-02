// @vitest-environment happy-dom

import { readFileSync } from 'node:fs';
import { createApp, defineComponent, effectScope, h, nextTick, ref, type Component } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import { useOpenModalState } from '@app/composables/useOpenModalState';
import { materializePageSelection } from '@pdf-core/pdfPageSelection';
import PdfCropDialog from '@app/modules/pdf-viewer/components/PdfCropDialog.vue';
import PdfExportScopeDialog from '@app/modules/pdf-viewer/components/PdfExportScopeDialog.vue';
import PdfPrintDialog from '@app/modules/pdf-viewer/components/PdfPrintDialog.vue';
import DocumentPasswordDialog from '@app/modules/workspace-shell/components/DocumentPasswordDialog.vue';
import AppButton from '@app/components/ui/AppButton.vue';
import AppInput from '@app/components/ui/AppInput.vue';
import AppModal from '@app/components/ui/AppModal.vue';
import { useDocumentPasswordPrompt } from '@app/modules/workspace-shell/composables/useDocumentPasswordPrompt';

vi.mock('@app/utils/appLocaleRuntime', async (importOriginal) => importOriginal());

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

function mountDialog(dialog: Component, props: Record<string, unknown> = {}, controls: Record<string, Component> = {}) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(dialog, props);
    app.component('AppModal', modal);
    app.component(
        'AppButton',
        defineComponent({
            props: { label: String },
            setup(button, { slots }) {
                return () => h('button', slots.default?.() ?? button.label);
            },
        }),
    );
    app.component(
        'AppFormField',
        defineComponent({
            props: { label: String },
            setup(field, { slots }) {
                return () => h('label', [field.label, slots.default?.()]);
            },
        }),
    );
    for (const [name, component] of Object.entries({
        AppInput: input,
        AppInputNumber: input,
        AppRadioGroup: defineComponent({ setup: () => () => null }),
        AppIcon: defineComponent({ setup: () => () => null }),
        ...controls,
    })) {
        app.component(name, component);
    }
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        host.remove();
    });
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
    expect(preview?.closest('.crop-layout')).toBeTruthy();
    expect(preview?.parentElement?.classList).toContain('crop-main');
    expect(margins?.classList).toContain('crop-margins');
    expect(margins?.querySelectorAll('input.crop-margin-input')).toHaveLength(4);
    const cropSource = readFileSync('app/modules/pdf-viewer/components/PdfCropDialog.vue', 'utf8');
    expect(cropSource).toMatch(/\.crop-layout \{[^}]*container-type: inline-size;/u);
    expect(cropSource).toMatch(/@container \(width >= 20rem\) \{\s*\.crop-main \{\s*flex-direction: row;/u);
    expect(cropSource).toMatch(/\.crop-margins \{[^}]*min-width: 0;/u);
    expect(cropSource).toMatch(/\.crop-footer-actions \{[^}]*flex-wrap: wrap;/u);
    expect(Array.from(host.querySelectorAll('footer > .crop-footer-actions > button'), (button) => button.textContent)).toEqual([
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
    const summaryClass = kind === 'print' ? 'print-summary' : 'export-scope-summary';
    const source = readFileSync(
        kind === 'print'
            ? 'app/modules/pdf-viewer/components/PdfPrintDialog.vue'
            : 'app/modules/pdf-viewer/components/PdfExportScopeDialog.vue',
        'utf8',
    );
    expect(summary?.classList).toContain(summaryClass);
    expect(summary?.parentElement?.classList).toContain(kind === 'print' ? 'print-layout' : 'export-scope-layout');
    expect(source).toMatch(new RegExp(`@container \\(width < 27rem\\) \\{\\s*\\.${summaryClass} \\{\\s*min-block-size: 2lh;`, 'u'));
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
    const submit = host.querySelector<HTMLButtonElement>('footer button:last-child')!;
    field.dispatchEvent(new Event('focus'));
    await nextTick();
    expect(submit.disabled).toBe(true);
    field.value = '5, 1-2, 5';
    field.dispatchEvent(new Event('input'));
    await nextTick();
    submit.click();
    expect(onSubmit).toHaveBeenCalledOnce();
    expect(materializePageSelection(onSubmit.mock.calls[0]![0].pageSelection)).toEqual([1, 2, 5]);
});

it('allows an unbroken filename to wrap in the password prompt', () => {
    const prompt = useDocumentPasswordPrompt();
    const fileName = `${'a'.repeat(200)}.pdf`;
    const request = prompt.requestPassword(fileName);
    onTestFinished(() => prompt.closePasswordPrompt(request));
    const host = mountDialog(DocumentPasswordDialog);
    expect(host.querySelector('form p.password-text')?.textContent).toContain(fileName);
    expect(readFileSync('app/modules/workspace-shell/components/DocumentPasswordDialog.vue', 'utf8')).toMatch(
        /\.password-text \{[^}]*overflow-wrap: anywhere;/u,
    );
});

it('puts the caret in the password field when the prompt opens', () => {
    const prompt = useDocumentPasswordPrompt();
    const request = prompt.requestPassword('locked.pdf');
    onTestFinished(() => prompt.closePasswordPrompt(request));
    const host = mountDialog(DocumentPasswordDialog, {}, { AppInput });
    expect(document.activeElement).toBe(host.querySelector('input[type="password"]'));
});

it('wraps shared footer actions while preserving the fixed modal scroll gutter', () => {
    const modalSource = readFileSync('app/components/ui/AppModal.vue', 'utf8');
    expect(modalSource).toMatch(/class="app-modal__footer app-scroll-region--balanced"/u);
    expect(modalSource).toMatch(/\.app-modal__footer \{[^}]*flex-shrink: 0;[^}]*flex-wrap: wrap;/u);
    expect(modalSource).toMatch(/\.app-modal__header,\s*\.app-modal__footer \{[^}]*overflow: hidden;/u);
});

it('tracks nested modal open counts and clears html[data-modal-open] on close or dispose', () => {
    const { hasOpenModal, openModalCount, trackModalOpen } = useOpenModalState();
    const outerOpen = ref(false);
    const innerOpen = ref(false);

    const outerScope = effectScope();
    const innerScope = effectScope();
    onTestFinished(() => {
        innerScope.stop();
        outerScope.stop();
    });

    outerScope.run(() => trackModalOpen(() => outerOpen.value));
    innerScope.run(() => trackModalOpen(() => innerOpen.value));

    expect(hasOpenModal.value).toBe(false);
    expect(openModalCount.value).toBe(0);
    expect(document.documentElement.hasAttribute('data-modal-open')).toBe(false);

    outerOpen.value = true;
    expect(hasOpenModal.value).toBe(true);
    expect(openModalCount.value).toBe(1);
    expect(document.documentElement.hasAttribute('data-modal-open')).toBe(true);

    innerOpen.value = true;
    expect(openModalCount.value).toBe(2);
    expect(document.documentElement.hasAttribute('data-modal-open')).toBe(true);

    // Disposing a mounted modal while open decrements its count cleanly.
    innerScope.stop();
    expect(openModalCount.value).toBe(1);
    expect(document.documentElement.hasAttribute('data-modal-open')).toBe(true);

    outerOpen.value = false;
    expect(hasOpenModal.value).toBe(false);
    expect(openModalCount.value).toBe(0);
    expect(document.documentElement.hasAttribute('data-modal-open')).toBe(false);
});

async function mountRealModal(slots: { body?: () => unknown; footer?: () => unknown }, options: { coarsePointer?: boolean } = {}) {
    if (options.coarsePointer !== undefined) {
        vi.spyOn(window, 'matchMedia').mockImplementation(
            (query: string) =>
                ({
                    matches: query === '(pointer: coarse)' ? options.coarsePointer : false,
                    media: query,
                    addEventListener: () => {},
                    removeEventListener: () => {},
                }) as unknown as MediaQueryList,
        );
    }
    const open = ref(false);
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(
                    AppModal,
                    {
                        open: open.value,
                        title: 'Dialog',
                        transition: false,
                        'onUpdate:open': (next: boolean) => {
                            open.value = next;
                        },
                    },
                    slots,
                ),
        }),
    );
    app.component('AppButton', AppButton);
    app.component('AppIcon', defineComponent({ setup: () => () => null }));
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        host.remove();
        vi.restoreAllMocks();
    });
    open.value = true;
    await nextTick();
    await nextTick();
    return { open };
}

it('focuses the first usable form control when a modal body has a form', async () => {
    await mountRealModal({
        body: () =>
            h('form', [
                h('button', { type: 'button', role: 'radio', tabindex: '-1', id: 'unchecked' }, 'Unchecked'),
                h('button', { type: 'button', role: 'radio', tabindex: '0', id: 'checked' }, 'Checked'),
            ]),
        footer: () => h(AppButton, { label: 'Apply' }),
    });
    expect(document.activeElement?.id).toBe('checked');
});

it('starts in the footer and skips destructive buttons for a question without a form', async () => {
    await mountRealModal({
        body: () => [
            h('p', 'Save without password protection?'),
            h('button', { type: 'button', role: 'checkbox', id: 'dont-ask' }, 'Do not show again'),
        ],
        footer: () => [
            h(AppButton, { color: 'error', label: 'Discard changes' }),
            h(AppButton, { color: 'neutral', variant: 'ghost', label: 'Cancel' }),
            h(AppButton, { color: 'primary', label: 'Continue' }),
        ],
    });
    expect(document.activeElement?.textContent?.trim()).toBe('Cancel');
});

it('leaves default focus untouched on coarse pointers', async () => {
    await mountRealModal(
        {
            body: () => h('form', [h('input', { type: 'text', id: 'margin' })]),
            footer: () => h(AppButton, { label: 'Apply' }),
        },
        { coarsePointer: true },
    );
    expect(document.activeElement?.id).not.toBe('margin');
});

it('submits a modal form on Enter from a radio', async () => {
    const submitted = vi.fn();
    await mountRealModal({
        body: () =>
            h(
                'form',
                {
                    id: 'modal-enter-test',
                    onSubmit: (event: Event) => {
                        event.preventDefault();
                        submitted();
                    },
                },
                [h('button', { type: 'button', role: 'radio', tabindex: '0', id: 'scope' }, 'All')],
            ),
        footer: () => h('button', { type: 'submit', form: 'modal-enter-test' }, 'Go'),
    });
    const radio = document.getElementById('scope')!;
    radio.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    expect(submitted).toHaveBeenCalledOnce();
});

it.each([
    ['isComposing', { isComposing: true, keyCode: 13 }],
    ['Safari composition end keyCode 229', { isComposing: false, keyCode: 229 }],
] as const)('blocks modal form Enter submission during IME composition (%s)', async (_label, init) => {
    const submitted = vi.fn();
    await mountRealModal({
        body: () =>
            h(
                'form',
                {
                    id: 'modal-ime-test',
                    onSubmit: (event: Event) => {
                        event.preventDefault();
                        submitted();
                    },
                },
                [
                    h('input', { type: 'text', id: 'ime-field' }),
                    h('button', { type: 'button', role: 'radio', tabindex: '0', id: 'ime-radio' }, 'All'),
                ],
            ),
        footer: () => h('button', { type: 'submit', form: 'modal-ime-test' }, 'Go'),
    });

    for (const id of ['ime-field', 'ime-radio']) {
        const event = new KeyboardEvent('keydown', {
            key: 'Enter',
            isComposing: init.isComposing,
            keyCode: init.keyCode,
            bubbles: true,
            cancelable: true,
        });
        document.getElementById(id)!.dispatchEvent(event);
        expect(event.defaultPrevented).toBe(true);
    }
    expect(submitted).not.toHaveBeenCalled();
});
