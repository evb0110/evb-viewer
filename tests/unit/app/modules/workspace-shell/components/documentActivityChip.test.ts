// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, provide, ref, type App } from 'vue';
import DocumentActivityChip from '@app/modules/workspace-shell/components/DocumentActivityChip.vue';
import { provideDocumentContext, type TDocumentContext } from '@app/modules/workspace-shell/documentContext';
import { provideDocumentViewContext, type TDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';
import { documentViewActivatePaneKey, type IDocumentActivity } from '@app/modules/workspace-shell/documentActivity';
import { cast } from '@tests/helpers/cast';

// Every key reads back with its parameters, plural ones included.
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: unknown) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`),
    }),
}));

const IconStub = defineComponent({
    setup:
        (_props, { attrs }) =>
        () =>
            h('span', attrs),
});
const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {
        label: { type: String, default: '' },
        disabled: { type: Boolean, default: false },
    },
    emits: ['click'],
    setup(props, { attrs, emit }) {
        return () =>
            h('button', { type: 'button', class: attrs.class, disabled: props.disabled, onClick: () => emit('click') }, props.label);
    },
});
const SlotStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});

function createActivity(overrides: Partial<IDocumentActivity> & Pick<IDocumentActivity, 'id'>): IDocumentActivity {
    return {
        kind: 'page-op',
        label: `Job ${overrides.id}`,
        surface: 'chip',
        ...overrides,
    };
}

describe('DocumentActivityChip', () => {
    const activity = ref<IDocumentActivity[]>([]);
    const surfaceMode = ref<'reader' | 'scan-cleanup'>('reader');
    const ocrDialogPresented = ref(false);
    const optimizeDialogPresented = ref(false);
    // The pane's view, where Details opens the owner's dialog.
    const paneView = { openDropdown: vi.fn() };
    const openScanCleanup = vi.fn();
    const activatePane = vi.fn();
    let app!: App;
    let host!: HTMLElement;

    beforeEach(() => {
        vi.useFakeTimers();
        activity.value = [];
        surfaceMode.value = 'reader';
        ocrDialogPresented.value = false;
        optimizeDialogPresented.value = false;
        activatePane.mockReset();
        paneView.openDropdown.mockReset();
        openScanCleanup.mockReset();
        app = createApp(
            defineComponent({
                setup() {
                    provideDocumentContext(
                        cast<TDocumentContext>({
                            documentActivity: activity,
                            ocr: { isDialogPresented: ocrDialogPresented },
                            save: { optimizeDialog: { isDialogPresented: optimizeDialogPresented } },
                            isMutationLocked: ref(false),
                            isMoving: ref(false),
                            file: { workingCopyPath: ref('/managed/test.pdf') },
                        }),
                    );
                    provideDocumentViewContext(
                        cast<TDocumentViewContext>({
                            view: paneView,
                            scanCleanup: { openScanCleanup },
                        }),
                    );
                    provide(documentViewActivatePaneKey, activatePane);
                    return () => h(DocumentActivityChip, { surfaceMode: surfaceMode.value });
                },
            }),
        );
        app.component('AppButton', ButtonStub);
        app.component('AppTooltip', SlotStub);
        app.component('AppIcon', IconStub);
        host = document.createElement('div');
        document.body.append(host);
        app.mount(host);
    });

    afterEach(() => {
        app.unmount();
        host.remove();
        vi.useRealTimers();
    });

    const chip = () => host.querySelector<HTMLElement>('.document-activity-chip')!;
    const rows = () => [...host.querySelectorAll<HTMLElement>('.document-activity-row:not(.document-activity-overflow)')];

    async function advance(ms: number) {
        await vi.advanceTimersByTimeAsync(ms);
        await nextTick();
    }

    it('shows a row 400 ms after its job starts, so an instant operation never appears', async () => {
        activity.value = [createActivity({ id: 'quick' })];
        await nextTick();
        expect(chip().hidden).toBe(true);
        activity.value = [];
        await advance(500);
        expect(rows()).toHaveLength(0);

        activity.value = [createActivity({ id: 'long' })];
        await advance(399);
        expect(rows()).toHaveLength(0);
        await advance(1);
        expect(chip().hidden).toBe(false);
        expect(rows().map((row) => row.querySelector('.document-activity-label')!.textContent)).toEqual(['Job long']);

        activity.value = [];
        await nextTick();
        expect(chip().hidden).toBe(true);
    });

    it('swaps the spinner for the outcome icon in the same slot once a job settles, keeping its row', async () => {
        const open = vi.fn();
        activity.value = [createActivity({ id: 'optimize', kind: 'optimize', detail: '42%', percent: 42, open })];
        await advance(400);
        const row = rows()[0]!;
        expect(row.querySelector('.document-activity-spinner')!.getAttribute('name')).toBe('i-ph-circle-notch');

        activity.value = [createActivity({ id: 'optimize', kind: 'optimize', detail: 'Optimized copy ready', settled: 'success', open })];
        await nextTick();
        expect(rows()).toHaveLength(1);
        const icon = rows()[0]!.querySelector('.document-activity-spinner')!;
        expect(icon.getAttribute('name')).toBe('i-ph-check-circle');
        expect(icon.classList.contains('document-activity-outcome-success')).toBe(true);
        expect(rows()[0]!.querySelector('.document-activity-cancel')).toBeNull();
        rows()[0]!.querySelector<HTMLButtonElement>('.document-activity-open')!.click();
        expect(open).toHaveBeenCalledOnce();
    });

    it('keeps one row structure from the first frame through the first percent, count rollover and completion', async () => {
        const job = (detail: string | undefined, percent: number | null) => [
            createActivity({ id: 'export', kind: 'raster-export', ...(detail === undefined ? {} : { detail }), percent }),
        ];
        activity.value = job(undefined, null);
        await advance(400);
        const structure = () =>
            [...rows()[0]!.children]
                .map((child) => [...child.classList].find((name) => name.startsWith('document-activity-')))
                .filter((name) => name !== 'document-activity-progress');
        const first = structure();
        expect(first).toEqual([
            'document-activity-spinner',
            'document-activity-label',
            'document-activity-detail',
            'document-activity-actions',
        ]);
        for (const [detail, percent] of [
            ['9/100', 9],
            ['10/100', 10],
            ['100/100', 100],
        ] as const) {
            activity.value = job(detail, percent);
            await nextTick();
            expect(structure()).toEqual(first);
            expect(rows()[0]!.querySelector('.document-activity-detail')!.textContent).toBe(detail);
        }
    });

    it("offers Details and Cancel as sibling buttons, each its own keyboard stop, and opens Details in the chip's view", async () => {
        const open = vi.fn();
        const cancel = vi.fn();
        activity.value = [createActivity({ id: 'ocr', kind: 'ocr', open, cancel })];
        await advance(400);
        const actions = rows()[0]!.querySelector('.document-activity-actions')!;
        const buttons = [...actions.children];
        expect(buttons.map((button) => button.tagName)).toEqual(['BUTTON', 'BUTTON']);
        expect(buttons.every((button) => button.querySelector('button') === null)).toBe(true);
        expect(buttons.map((button) => button.textContent)).toEqual(['activity.details', 'common.cancel']);
        (buttons[0] as HTMLButtonElement).click();
        (buttons[1] as HTMLButtonElement).click();
        expect(activatePane).toHaveBeenCalledOnce();
        expect(open).toHaveBeenCalledOnce();
        open.mock.calls[0]![0].openDropdown('ocr');
        expect(paneView.openDropdown).toHaveBeenCalledExactlyOnceWith('ocr');
        expect(activatePane.mock.invocationCallOrder[0]).toBeLessThan(open.mock.invocationCallOrder[0]!);
        expect(cancel).toHaveBeenCalledOnce();

        activity.value = [createActivity({ id: 'ocr', kind: 'ocr', open, cancelDisabled: true })];
        await nextTick();
        const disabledCancel = rows()[0]!.querySelector<HTMLButtonElement>('.document-activity-cancel')!;
        expect(disabledCancel).not.toBeNull();
        expect(disabledCancel.disabled).toBe(true);
        disabledCancel.click();
        expect(cancel).toHaveBeenCalledOnce();
    });

    it('shows immediate rows right away, suppresses rows while their modal is presented, and supports Scan Cleanup & Dismiss', async () => {
        const dismiss = vi.fn();
        activity.value = [
            createActivity({ id: 'ocr', kind: 'ocr', immediate: true, detail: '1/10' }),
            createActivity({ id: 'optimize', kind: 'optimize', immediate: true, detail: '50%' }),
            createActivity({ id: 'scan-cleanup', kind: 'scan-cleanup', immediate: true }),
            createActivity({ id: 'raster-export', kind: 'raster-export', immediate: true }),
        ];
        await nextTick();
        // Immediate rows appear without waiting 400 ms; MAX_ROWS caps at 3 + overflow.
        expect(rows()).toHaveLength(3);
        expect(host.querySelector('.document-activity-overflow')!.textContent!.trim()).toBe('activity.more:{"count":1}');

        // Presenting OCR and Optimize dialogs suppresses those rows without restarting the timer.
        ocrDialogPresented.value = true;
        optimizeDialogPresented.value = true;
        await nextTick();
        expect(rows().map((row) => row.dataset.activityKind)).toEqual(['scan-cleanup', 'raster-export']);

        // In Scan Cleanup surface, only the scan-cleanup row hides while raster-export stays visible.
        surfaceMode.value = 'scan-cleanup';
        await nextTick();
        expect(rows().map((row) => row.dataset.activityKind)).toEqual(['raster-export']);

        // Closing the OCR dialog restores the OCR row immediately without a 400 ms re-delay.
        surfaceMode.value = 'reader';
        ocrDialogPresented.value = false;
        activity.value = [createActivity({ id: 'ocr', kind: 'ocr', immediate: true, settled: 'warning', detail: 'No text', dismiss })];
        await nextTick();
        expect(rows().map((row) => row.dataset.activityKind)).toEqual(['ocr']);
        const dismissButton = rows()[0]!.querySelector<HTMLButtonElement>('.document-activity-dismiss')!;
        expect(dismissButton).not.toBeNull();
        dismissButton.click();
        expect(dismiss).toHaveBeenCalledOnce();
    });

    it('shows two concurrent jobs as two rows, at most three rows and then a "+N" row', async () => {
        activity.value = [createActivity({ id: 'page-op' }), createActivity({ id: 'raster-export', kind: 'raster-export' })];
        await advance(400);
        expect(rows()).toHaveLength(2);
        expect(host.querySelector('.document-activity-overflow')).toBeNull();

        activity.value = [...activity.value, createActivity({ id: 'a' }), createActivity({ id: 'b' }), createActivity({ id: 'c' })];
        await advance(400);
        expect(rows()).toHaveLength(3);
        expect(host.querySelector('.document-activity-overflow')!.textContent!.trim()).toBe('activity.more:{"count":2}');
    });

    it('leaves a job that draws its own overlay to that overlay', async () => {
        activity.value = [createActivity({ id: 'djvu-convert', kind: 'djvu-convert', surface: 'overlay' })];
        await advance(400);
        expect(rows()).toHaveLength(0);
        expect(chip().hidden).toBe(true);
    });
});
