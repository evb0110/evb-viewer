// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import AppFatalRuntimeDialog from '@app/components/AppFatalRuntimeDialog.vue';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requireEpochMs } from '@contracts/timestamps';

const AlertStub = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('section', [slots.title?.(), slots.description?.()]),
});

const ButtonStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { attrs, slots }) =>
        () =>
            h(
                'button',
                {
                    ...attrs,
                    type: 'button',
                },
                slots.default?.(),
            ),
});

const activeUnmounts = new Set<() => void>();

function mountDialog(
    detail: string | null = 'Error: renderer failed',
    initiallyOpen = true,
    failure: IFailureReceipt | null = null,
    errorIdLabel = 'Error ID',
) {
    const host = document.createElement('div');
    document.body.append(host);
    const open = ref(initiallyOpen);
    let reloadCount = 0;
    let copyCount = 0;
    let copiedText: string | undefined;
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(
                    AppFatalRuntimeDialog,
                    {
                        open: open.value,
                        title: 'EVB Viewer stopped',
                        description: 'Reload the application to recover.',
                        detail,
                        detailLabel: 'Details',
                        errorIdLabel,
                        failure,
                        reloadLabel: 'Reload',
                        copyLabel: 'Copy Details',
                        copied: false,
                        onReload: () => {
                            reloadCount += 1;
                        },
                        onCopy: (text?: string) => {
                            copyCount += 1;
                            copiedText = text;
                        },
                    },
                    {
                        default: () => [h('button', { 'data-workspace-action': '' }, 'Workspace action')],
                    },
                ),
        }),
    );
    app.component('AppAlert', AlertStub);
    app.component('AppButton', ButtonStub);
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    return {
        counters: () => ({
            copy: copyCount,
            reload: reloadCount,
        }),
        copiedText: () => copiedText,
        dialog: () => host.querySelector<HTMLElement>('[role="alertdialog"]')!,
        heading: () => host.querySelector<HTMLHeadingElement>('#fatal-runtime-title')!,
        host,
        open,
        unmount,
        workspace: () => host.querySelector<HTMLElement>('[data-fatal-runtime-workspace]')!,
    };
}

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

describe('AppFatalRuntimeDialog', () => {
    it('presents a modal alert and makes the failed workspace inert', async () => {
        const mounted = mountDialog();
        await nextTick();

        const dialog = mounted.dialog();
        expect(dialog.getAttribute('aria-modal')).toBe('true');
        expect(dialog.getAttribute('aria-labelledby')).toBe('fatal-runtime-title');
        expect(dialog.getAttribute('aria-describedby')).toBe('fatal-runtime-description fatal-runtime-detail');
        expect((dialog as HTMLDialogElement).open).toBe(true);
        expect(mounted.workspace().hasAttribute('inert')).toBe(true);
        expect(document.activeElement).toBe(mounted.heading());
    });

    it('keeps Reload and Copy Details operable without an Escape dismissal path', async () => {
        const mounted = mountDialog();
        await nextTick();
        const reload = mounted.host.querySelector<HTMLButtonElement>('[data-fatal-runtime-action="reload"]')!;
        const copy = mounted.host.querySelector<HTMLButtonElement>('[data-fatal-runtime-action="copy"]')!;

        reload.click();
        copy.click();
        mounted.dialog().dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                cancelable: true,
                key: 'Escape',
            }),
        );

        expect(mounted.counters()).toEqual({
            copy: 1,
            reload: 1,
        });
        const dialogAfterEscape = mounted.host.querySelector<HTMLDialogElement>('[role="alertdialog"]');
        expect(dialogAfterEscape).not.toBeNull();
        expect(dialogAfterEscape?.open).toBe(true);
        expect(mounted.workspace().hasAttribute('inert')).toBe(true);
    });

    it('shows one short localized Error ID and copies the full receipt with local details', async () => {
        const failure: IFailureReceipt = {
            eventId: '0123456789abcdef0123456789abcdef' as IFailureReceipt['eventId'],
            code: 'UNCLASSIFIED_RENDERER_ERROR',
            occurredAt: requireEpochMs(Date.now()),
            severity: 'error',
        };
        const mounted = mountDialog('Renderer stack details', true, failure, 'Идентификатор ошибки');
        await nextTick();

        const dialog = mounted.dialog();
        expect(dialog.textContent).toContain('Идентификатор ошибки');
        expect(dialog.textContent).not.toContain('Error ID');
        expect(dialog.textContent).toContain('01234567');
        expect(dialog.textContent).not.toContain(failure.eventId);

        mounted.host.querySelector<HTMLButtonElement>('[data-fatal-runtime-action="copy"]')!.click();

        expect(mounted.copiedText()).toContain(`Error ID: ${failure.eventId}`);
        expect(mounted.copiedText()).toContain('EVB Viewer stopped');
        expect(mounted.copiedText()).toContain('Renderer stack details');
    });

    it('does not leak a document focusin listener if unmounted immediately after opening', async () => {
        const addSpy = vi.spyOn(document, 'addEventListener');
        const removeSpy = vi.spyOn(document, 'removeEventListener');
        try {
            const mounted = mountDialog('Crash', false);
            mounted.open.value = true;
            mounted.unmount();
            await nextTick();

            const focusinAdds = addSpy.mock.calls.filter(([eventName]) => eventName === 'focusin').length;
            const focusinRemoves = removeSpy.mock.calls.filter(([eventName]) => eventName === 'focusin').length;
            expect(focusinRemoves).toBeGreaterThanOrEqual(focusinAdds);
        } finally {
            addSpy.mockRestore();
            removeSpy.mockRestore();
        }
    });
});
