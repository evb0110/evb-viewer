// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type VNode } from 'vue';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requireEpochMs } from '@contracts/timestamps';

const toastAdd = vi.fn((_options: unknown) => undefined);
const toastUpdate = vi.fn();

function installUseToastStub() {
    vi.stubGlobal('useToast', () => ({
        add: toastAdd,
        update: toastUpdate,
    }));
}

interface IPresentedToast {
    color: string;
    title: string;
    description: () => VNode;
    actions: Array<{
        label: string;
        onClick: () => void;
    }>;
}

function presentedToast(index = 0) {
    return toastAdd.mock.calls[index]?.[0] as IPresentedToast;
}

function renderDescription(toast: IPresentedToast) {
    const host = document.createElement('div');
    const app = createApp({ render: toast.description });
    app.mount(host);
    const text = [...host.querySelectorAll('span > span')].map((line) => line.textContent);
    app.unmount();
    return text;
}

function createFailure(): IFailureReceipt {
    return {
        eventId: '0123456789abcdef0123456789abcdef' as IFailureReceipt['eventId'],
        code: 'UNCLASSIFIED_RENDERER_ERROR',
        occurredAt: requireEpochMs(1767225600000),
        severity: 'error',
    };
}

async function loadFailureToast() {
    return import('@app/composables/useFailureToast');
}

describe('useFailureToast', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        installUseToastStub();
    });

    afterEach(() => {
        vi.doUnmock('@app/composables/useTypedI18n');
        vi.unstubAllGlobals();
    });

    it('presents one short Error ID and keeps the full receipt local to copy', async () => {
        const { formatFailurePresentationCopy, useFailureToast } = await loadFailureToast();
        const { presentFailureToast } = useFailureToast();
        const failure = createFailure();
        const presentation = {
            failure,
            title: 'Renderer failure',
            description: 'The document could not be opened.',
        };

        presentFailureToast(presentation);

        const toast = presentedToast();
        expect(toast).toMatchObject({
            color: 'error',
            title: 'Renderer failure',
        });
        expect(renderDescription(toast)).toEqual(['The document could not be opened.', 'errors.runtime.errorId: 01234567']);
        expect(formatFailurePresentationCopy(presentation)).toBe(
            [`Error ID: ${failure.eventId}`, 'Renderer failure', 'The document could not be opened.'].join('\n'),
        );
    });
    it("puts the caller's actions first and always keeps Copy details", async () => {
        const { useFailureToast } = await loadFailureToast();
        const { presentFailureToast } = useFailureToast();
        const actions = [
            {
                label: 'Details',
                onClick: vi.fn(),
            },
        ];

        presentFailureToast({
            failure: createFailure(),
            title: 'Renderer failure',
            actions,
        });

        expect(presentedToast().actions.map((action) => action.label)).toEqual(['Details', 'errors.runtime.copy']);
    });
    it('names the toast by its receipt so the toaster keeps one toast per failure', async () => {
        const { useFailureToast } = await loadFailureToast();
        const failure = createFailure();

        useFailureToast().presentFailureToast({
            failure,
            title: 'Failed to open file',
        });

        expect(toastAdd.mock.calls[0]?.[0]).toMatchObject({ id: failure.eventId });
    });
    it('does not create another toast when the presenter owner rerenders', async () => {
        const { useFailureToast } = await loadFailureToast();
        const failure = createFailure();
        const revision = ref(0);
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup: () => {
                    useFailureToast().presentFailureToast({
                        failure,
                        title: 'Renderer failure',
                    });
                    return () => h('span', revision.value);
                },
            }),
        );

        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });
        revision.value += 1;
        await nextTick();

        expect(toastAdd).toHaveBeenCalledOnce();
    });

    it('rejects malformed failure presentations and filters blank detail lines', async () => {
        const { getNonEmptyDetails, isFailurePresentation } = await loadFailureToast();
        const failure = createFailure();

        expect(
            isFailurePresentation({
                failure,
                title: 'Valid failure',
                description: 'Reason',
            }),
        ).toBe(true);
        expect(
            isFailurePresentation({
                failure,
                title: 'Valid failure without description',
            }),
        ).toBe(true);
        expect(isFailurePresentation({ failure: 123 })).toBe(false);
        expect(
            isFailurePresentation({
                failure,
                title: 42,
            }),
        ).toBe(false);
        expect(
            isFailurePresentation({
                failure,
                title: 'Bad description',
                description: 99,
            }),
        ).toBe(false);
        expect(
            isFailurePresentation({
                failure: { eventId: '' },
                title: 'Incomplete receipt',
            }),
        ).toBe(false);

        expect(getNonEmptyDetails([undefined, '   ', 'First line', '', 'Second line'])).toBe('First line\nSecond line');
    });

    it('supports a caller-provided toast id and onDismiss callback', async () => {
        const { useFailureToast } = await loadFailureToast();
        const failure = createFailure();
        const onDismiss = vi.fn();

        const returnedId = useFailureToast().presentFailureToast({
            id: 'page-1-failure',
            failure,
            title: 'PDF page 1',
            onDismiss,
        });

        expect(returnedId).toBe('page-1-failure');
        const options = toastAdd.mock.calls[0]?.[0] as { id?: string; 'onUpdate:open'?: (open: boolean) => void };
        expect(options.id).toBe('page-1-failure');
        options['onUpdate:open']?.(true);
        expect(onDismiss).not.toHaveBeenCalled();
        options['onUpdate:open']?.(false);
        expect(onDismiss).toHaveBeenCalledOnce();
    });

    it('dismisses only open, closeable toasts and notifies onDismiss once each', async () => {
        const { dismissAllToasts, getDismissibleToasts } = await loadFailureToast();
        const onDismissA = vi.fn();
        const onDismissB = vi.fn();
        const onDismissClosed = vi.fn();
        const onDismissConsent = vi.fn();
        const toasts = ref([
            { id: 'a', open: true, 'onUpdate:open': (open: boolean) => open || onDismissA() },
            { id: 'b', open: true, close: true, 'onUpdate:open': (open: boolean) => open || onDismissB() },
            { id: 'already-closing', open: false, 'onUpdate:open': (open: boolean) => open || onDismissClosed() },
            { id: 'consent', open: true, close: false, 'onUpdate:open': (open: boolean) => open || onDismissConsent() },
        ]);
        const removed: Array<string | number> = [];
        const toast = {
            toasts,
            remove: (id: string | number) => {
                removed.push(id);
                const entry = toasts.value.find((item) => item.id === id);
                if (entry) {
                    entry.open = false;
                }
            },
        };

        expect(getDismissibleToasts(toasts.value).map((entry) => entry.id)).toEqual(['a', 'b']);

        dismissAllToasts(toast);

        expect(removed).toEqual(['a', 'b']);
        expect(onDismissA).toHaveBeenCalledOnce();
        expect(onDismissB).toHaveBeenCalledOnce();
        expect(onDismissClosed).not.toHaveBeenCalled();
        expect(onDismissConsent).not.toHaveBeenCalled();
        expect(getDismissibleToasts(toasts.value)).toEqual([]);

        // A second click while toasts are closing is a no-op and never double-fires onDismiss.
        dismissAllToasts(toast);
        expect(removed).toEqual(['a', 'b']);
        expect(onDismissA).toHaveBeenCalledOnce();
        expect(onDismissB).toHaveBeenCalledOnce();
    });
});
