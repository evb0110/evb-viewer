// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick, type PropType } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IManagedDocuments, IManagedPdf } from '@app/utils/managedDocuments';
import ManagedLibraryDialog from '@app/modules/workspace-shell/components/ManagedLibraryDialog.vue';
import { provideBackStack } from '@app/modules/workspace-shell/composables/androidBackStack';
import { provideManagedLibrary, useManagedLibrary } from '@app/composables/useManagedLibrary';

const pdf: IManagedPdf = { ref: requireDocumentRef('browser://documents/evb/pdf'), name: 'A report.pdf', size: 3100 };

function mountLibrary(overrides: Partial<IManagedDocuments>) {
    const documents: IManagedDocuments = {
        manages: () => false,
        list: async () => [pdf],
        importPdf: async () => null,
        open: vi.fn(),
        exportPdf: vi.fn(),
        sharePdf: vi.fn(),
        remove: vi.fn(),
        ...overrides,
    };
    const close = vi.fn();
    const host = document.createElement('div');
    const app = createApp(
        defineComponent({
            setup() {
                provideBackStack(() => true);
                return () => h(ManagedLibraryDialog, { documents, onClose: close });
            },
        }),
    );
    app.component(
        'UModal',
        defineComponent({
            props: { open: Boolean, title: String },
            setup:
                (props, { slots }) =>
                () =>
                    props.open ? h('section', [props.title, slots.body?.(), slots.footer?.()]) : null,
        }),
    );
    app.component(
        'UButton',
        defineComponent({
            props: { label: String },
            setup: (props) => () => h('button', props.label),
        }),
    );
    type TMenu = { label: string; onSelect: () => void }[][];
    app.component(
        'UDropdownMenu',
        defineComponent({
            props: { items: { type: Array as PropType<TMenu>, required: true } },
            setup: (props) => () =>
                h(
                    'div',
                    props.items.flat().map((item) => h('button', { onClick: item.onSelect }, item.label)),
                ),
        }),
    );
    app.mount(host);
    onTestFinished(() => app.unmount());
    const button = (text: string) => {
        const el = [...host.querySelectorAll('button')].find((item) => item.textContent === text);
        expect(el, text).toBeDefined();
        return el!;
    };
    const alert = () => host.querySelector('[role=alert]')?.textContent;
    const confirm = () => host.querySelector<HTMLButtonElement>('[data-library-confirm]');
    const row = () => host.querySelector<HTMLButtonElement>('[data-library-document]');
    return { host, close, button, documents, alert, confirm, row };
}

it('does not expose a library command without the native capability', () => {
    const entry = defineComponent({
        setup() {
            const open = useManagedLibrary();
            return () => (open ? h('button', { onClick: open }) : null);
        },
    });
    const app = createApp(
        defineComponent({
            setup() {
                provideManagedLibrary();
                return () => h(entry);
            },
        }),
    );
    const host = document.createElement('div');
    app.mount(host);
    onTestFinished(() => app.unmount());
    expect(host.querySelector('button')).toBeNull();
});

it('retries listing, respects picker cancellation and keeps an imported file visible when the initial open fails', async () => {
    const list = vi.fn<IManagedDocuments['list']>().mockRejectedValueOnce(new Error()).mockResolvedValue([]);
    const importPdf = vi.fn<IManagedDocuments['importPdf']>().mockResolvedValueOnce(null).mockResolvedValue(pdf);
    const open = vi.fn<IManagedDocuments['open']>().mockRejectedValueOnce(new Error()).mockResolvedValue(undefined);
    const { host, button, alert, close, row } = mountLibrary({ list, importPdf, open });
    await vi.waitFor(() => expect(alert()).toBe('localPdf.listFailed'));
    button('common.retry').click();
    await vi.waitFor(() => expect(host.textContent).toContain('localPdf.empty'));
    button('localPdf.import').click();
    await nextTick();
    expect(importPdf).toHaveBeenCalledOnce();
    await vi.waitFor(() => expect(button('localPdf.import').disabled).toBe(false));
    expect(open).not.toHaveBeenCalled();
    expect(close).not.toHaveBeenCalled();
    button('localPdf.import').click();
    await vi.waitFor(() => expect(alert()).toBe('localPdf.openFailed'));
    expect(row()?.textContent).toContain(pdf.name);
    expect(open).toHaveBeenCalledWith(pdf.ref);
    row()!.click();
    await vi.waitFor(() => expect(close).toHaveBeenCalledOnce());
});

it('exports or shares the saved revision and only removes on explicit confirmation, respecting Android Back and the open-file guard', async () => {
    const remove = vi
        .fn<IManagedDocuments['remove']>()
        .mockRejectedValueOnce(new DOMException('', 'InvalidStateError'))
        .mockResolvedValue(undefined);
    const { host, documents, button, alert, confirm, close, row } = mountLibrary({ remove });
    await vi.waitFor(() => expect(row()).not.toBeNull());
    button('localPdf.exportSaved').click();
    await nextTick();
    expect(documents.exportPdf).toHaveBeenCalledWith(pdf.ref);
    button('localPdf.shareSaved').click();
    await nextTick();
    expect(documents.sharePdf).toHaveBeenCalledWith(pdf.ref);
    button('localPdf.delete').click();
    await nextTick();
    expect(confirm()).not.toBeNull();
    window.dispatchEvent(new Event('evb:back', { cancelable: true }));
    await nextTick();
    expect(confirm()).toBeNull();
    expect(remove).not.toHaveBeenCalled();
    expect(close).not.toHaveBeenCalled();
    button('localPdf.delete').click();
    await nextTick();
    confirm()!.click();
    await vi.waitFor(() => expect(alert()).toBe('localPdf.closeFirst'));
    expect(row()?.textContent).toContain(pdf.name);
    button('localPdf.delete').click();
    await nextTick();
    confirm()!.click();
    await vi.waitFor(() => expect(host.textContent).toContain('localPdf.empty'));
    expect(remove).toHaveBeenCalledWith(pdf.ref);
    expect(remove).toHaveBeenCalledTimes(2);
});
