// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';

// AppSlider has its own tests; here it is a native range input.
vi.mock('@app/components/AppSlider.vue', async () => ({
    default: (await import('@tests/helpers/nativeRangeSliderStub')).NativeRangeSliderStub,
}));
import { createApp, defineComponent, h, nextTick, ref, type PropType } from 'vue';
import { LOCALE_MESSAGES } from '@i18n-app';
import { formatTranslationLeaf, getNestedTranslationLeaf } from '@i18n-core';
import PdfOptimizeDialog from '@app/modules/pdf-viewer/components/PdfOptimizeDialog.vue';
import type { IPdfOptimizeDraft, TPdfOptimizeDraftOptions } from '@app/types/pdfOptimizeDraft';
import type {
    IPdfOptimizeCandidateResult,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizeProgress,
} from '@contracts/electronApiDocuments';
import { requireRequestId } from '@contracts/shared';

const isAndroidAppMock = vi.hoisted(() => vi.fn(() => false));
vi.mock('@app/utils/platform', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/utils/platform')>()),
    isInstalledAndroidApp: isAndroidAppMock,
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, string | number>) => {
            const leaf = getNestedTranslationLeaf(LOCALE_MESSAGES.en, key);
            if (leaf === null) {
                throw new Error(`Unknown i18n key in test: "${key}"`);
            }
            return formatTranslationLeaf(leaf, params, 'en');
        },
        locale: ref('en'),
    }),
}));

const passthrough = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('div', slots.default?.()),
});

const ModalStub = defineComponent({
    props: {
        contentClass: { type: String, default: '' },
        dismissible: { type: Boolean, default: true },
        close: { type: Boolean, default: true },
    },
    setup:
        (props, { slots }) =>
        () =>
            h(
                'section',
                {
                    'data-testid': 'modal',
                    'data-content-class': props.contentClass,
                    'data-dismissible': String(props.dismissible),
                    'data-close': String(props.close),
                },
                [slots.description?.(), slots.body?.(), h('footer', slots.footer?.())],
            ),
});

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        loading: Boolean,
        label: String,
    },
    setup:
        (props, { attrs, slots }) =>
        () =>
            h(
                'button',
                {
                    ...attrs,
                    disabled: props.disabled,
                    type: 'button',
                },
                slots.default?.() ?? props.label,
            ),
});

const RadioGroupStub = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: String,
        disabled: Boolean,
        variant: String,
        items: {
            type: Array as PropType<Array<{ value: string; label: string; description: string }>>,
            default: () => [],
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit, slots }) =>
        () =>
            h(
                'fieldset',
                { 'data-testid': attrs['data-testid'], 'data-variant': props.variant ?? '' },
                props.items.map((item) =>
                    h(
                        'button',
                        {
                            type: 'button',
                            'data-preset': item.value,
                            'aria-checked': String(props.modelValue === item.value),
                            disabled: props.disabled,
                            onClick: () => emit('update:modelValue', item.value),
                        },
                        [slots.label?.({ item }), slots.description?.({ item })],
                    ),
                ),
            ),
});

const AlertStub = defineComponent({
    inheritAttrs: false,
    props: {
        title: String,
        description: String,
    },
    setup:
        (props, { attrs, slots }) =>
        () =>
            h('div', { 'data-testid': attrs['data-testid'], role: 'alert' }, [
                h('strong', props.title),
                slots.description ? slots.description() : h('p', props.description),
                slots.actions?.(),
            ]),
});

const CollapsibleStub = defineComponent({
    props: { open: Boolean },
    emits: ['update:open'],
    setup:
        (props, { emit, slots }) =>
        () =>
            h('div', [
                h('div', { onClick: () => emit('update:open', !props.open) }, slots.default?.({ open: props.open })),
                props.open ? slots.content?.() : null,
            ]),
});

const CheckboxStub = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: Boolean,
        label: String,
        disabled: Boolean,
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h('label', [
                h('input', {
                    type: 'checkbox',
                    checked: props.modelValue,
                    disabled: props.disabled,
                    'data-testid': attrs['data-testid'],
                    onChange: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).checked),
                }),
                props.label,
            ]),
});

const INSPECTION: IPdfOptimizeInspection = {
    recommendedPreset: 'balancedScanned',
    pageCount: 24,
    fileBytes: 20 * 1024 * 1024,
    isPartial: false,
    bytesBreakdown: {
        jpegImages: 4_000_000,
        flateOrRawImages: 14_000_000,
        monochromeImages: 0,
        otherImages: 0,
        fonts: 100_000,
        contentStreams: 400_000,
        thumbnails: 0,
        other: 500_000,
    },
    imageSummary: {
        imageCount: 24,
        jpegCount: 4,
        flateOrRawCount: 20,
        monochromeCount: 0,
        minDpi: 290,
        maxDpi: 310,
        medianDpi: 300,
    },
    pageSummary: {
        scannedEligiblePages: 22,
        mixedPages: 2,
        vectorOrTextOnlyPages: 0,
    },
    samplePageNumber: 3,
};

const READY_CANDIDATE: Extract<IPdfOptimizeCandidateResult, { outcome: 'ready' }> = {
    outcome: 'ready',
    candidateId: 'candidate-1',
    validation: {
        isValid: true,
        tool: 'native',
        errors: [],
        warnings: [],
    },
    preset: 'balancedScanned',
    originalBytes: 20_000_000,
    optimizedBytes: 6_000_000,
    optimizedPages: 22,
    pageCount: 24,
    diagnostics: {
        replacedPages: 22,
        recompressedImages: 2,
        flateConvertedImages: 3,
        losslessJpegStripped: 1,
        losslessBilevelReencoded: 0,
        thumbnailsStripped: 0,
        changedPageNumbers: [1, 2, 3],
    },
};

type TDialogProps = Partial<{
    session: number;
    hasUnsavedChanges: boolean;
    draft: IPdfOptimizeDraft | null;
    inspection: {
        status: 'idle' | 'loading' | 'ready' | 'ineligible' | 'error';
        data: IPdfOptimizeInspection | null;
        ineligibleReason: 'signed' | 'encrypted' | 'xfa' | null;
        pdfaLevel?: string | null;
    };
    isRunning: boolean;
    progress: IPdfOptimizeProgress;
    isCancelling: boolean;
    isSaving: boolean;
    notice: {
        kind: 'notSmaller' | 'invalid' | 'documentChanged' | 'failed';
        title: string;
        message: string;
        suggestion: 'switchToHighQuality' | 'openCustom' | null;
        options: IPdfOptimizeOptions | null;
    } | null;
    candidate: Extract<IPdfOptimizeCandidateResult, { outcome: 'ready' }> | null;
    readySizes: { original: string; optimized: string; percent: string } | null;
}>;

const activeUnmounts = new Set<() => void>();

function mountDialog(initial: TDialogProps = {}) {
    const host = document.createElement('div');
    document.body.append(host);
    const open = ref(false);
    const props = ref<TDialogProps>(initial);
    const events = {
        submit: [] as IPdfOptimizeOptions[],
        cancel: 0,
        hide: 0,
        adjust: 0,
        saveCopy: 0,
        draft: [] as Array<TPdfOptimizeDraftOptions | null>,
    };
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfOptimizeDialog, {
                    open: open.value,
                    'onUpdate:open': (value: boolean) => {
                        open.value = value;
                    },
                    session: props.value.session ?? 1,
                    fileName: 'scan.pdf',
                    hasUnsavedChanges: props.value.hasUnsavedChanges ?? false,
                    inspection: props.value.inspection ?? { status: 'ready', data: INSPECTION, ineligibleReason: null },
                    isRunning: props.value.isRunning ?? false,
                    isCancelling: props.value.isCancelling ?? false,
                    isSaving: props.value.isSaving ?? false,
                    progress: props.value.progress ?? null,
                    notice: props.value.notice ?? null,
                    candidate: props.value.candidate ?? null,
                    readySizes: props.value.readySizes ?? null,
                    loadPreview: async () => null,
                    draft: props.value.draft ?? null,
                    onDraftOptions: (options: TPdfOptimizeDraftOptions | null) => events.draft.push(options),
                    onSubmit: (payload: IPdfOptimizeOptions) => events.submit.push(payload),
                    onCancel: () => {
                        events.cancel += 1;
                    },
                    onHide: () => {
                        events.hide += 1;
                    },
                    onAdjust: () => {
                        events.adjust += 1;
                    },
                    onSaveCopy: () => {
                        events.saveCopy += 1;
                    },
                }),
        }),
    );
    app.component('AppModal', ModalStub);
    app.component('AppButton', ButtonStub);
    app.component('AppRadioGroup', RadioGroupStub);
    app.component('AppAlert', AlertStub);
    app.component('AppCollapsible', CollapsibleStub);
    app.component('AppCheckbox', CheckboxStub);
    app.component('AppBadge', passthrough);
    app.component('AppIcon', defineComponent({ setup: () => () => null }));
    app.component('AppInputNumber', defineComponent({ setup: () => () => h('input', { type: 'number' }) }));
    app.component('AppSelect', defineComponent({ setup: () => () => null }));
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return { host, open, props, events };
}

async function openDialog(initial: TDialogProps = {}) {
    const mounted = mountDialog(initial);
    mounted.open.value = true;
    await nextTick();
    await nextTick();
    return mounted;
}

function byTestId<TElement extends HTMLElement = HTMLElement>(host: HTMLElement, testId: string) {
    return host.querySelector<TElement>(`[data-testid="${testId}"]`);
}

function presetButton(host: HTMLElement, preset: string) {
    return host.querySelector<HTMLButtonElement>(`[data-preset="${preset}"]`)!;
}

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    isAndroidAppMock.mockReturnValue(false);
});

describe('PdfOptimizeDialog', () => {
    it('announces coarse progress, canceling and a reviewable candidate without implying a save', async () => {
        isAndroidAppMock.mockReturnValue(true);
        const { host, props } = await openDialog();
        const status = host.querySelector('[role="status"][aria-live="polite"]')!;
        const hint = LOCALE_MESSAGES.en.androidShell.foregroundJobHint;
        expect(status.textContent).toBe('');
        expect(host.textContent).not.toContain(hint);

        const progress: IPdfOptimizeProgress = {
            requestId: requireRequestId('optimize-announcement'),
            preset: 'balancedScanned',
            phase: 'rendering',
            processed: 2,
            total: 24,
            percent: 24,
        };
        props.value = { isRunning: true, progress };
        await nextTick();
        expect(status.textContent).toBe('Processing pages... 20%');
        expect(host.textContent).toContain(hint);
        expect(status.textContent).not.toContain(hint);

        props.value.progress = { ...progress, phase: 'assembling', percent: 28 };
        await nextTick();
        expect(status.textContent).toBe('Processing pages... 20%');

        props.value.isCancelling = true;
        await nextTick();
        expect(status.textContent).toBe(LOCALE_MESSAGES.en.optimizePdf.cancelling);

        props.value = { isRunning: true, progress: { ...progress, phase: 'complete', percent: 100 } };
        await nextTick();
        expect(status.textContent).toBe('Validating PDF... 90%');
        expect(byTestId(host, 'optimize-pdf-save-copy')).toBeNull();

        props.value = { candidate: READY_CANDIDATE };
        await nextTick();
        expect(status.textContent).toBe('Optimized copy ready');
        expect(byTestId(host, 'optimize-pdf-save-copy')).not.toBeNull();
        expect(host.textContent).not.toContain(hint);
    });

    it('does not show the Android foreground hint in browsers', async () => {
        const { host } = await openDialog({ isRunning: true });
        expect(host.textContent).not.toContain(LOCALE_MESSAGES.en.androidShell.foregroundJobHint);
    });

    it('keeps a user-chosen preset when inspection finishes later', async () => {
        const { host, props, events } = await openDialog({
            inspection: { status: 'loading', data: null, ineligibleReason: null },
        });
        presetButton(host, 'smallScanned').click();
        await nextTick();

        props.value = {
            ...props.value,
            inspection: { status: 'ready', data: INSPECTION, ineligibleReason: null },
        };
        await nextTick();
        await nextTick();

        expect(presetButton(host, 'smallScanned').getAttribute('aria-checked')).toBe('true');
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.click();
        expect(events.submit).toStrictEqual([{ preset: 'smallScanned' }]);
    });

    it('refuses an ineligible document before any run and hides optimization controls', async () => {
        const { host, events } = await openDialog({
            inspection: { status: 'ineligible', data: null, ineligibleReason: 'signed' },
        });

        expect(byTestId(host, 'optimize-pdf-ineligible')?.textContent).toContain('digitally signed');
        expect(byTestId(host, 'optimize-pdf-presets')).toBeNull();
        expect(byTestId(host, 'optimize-pdf-custom-toggle')).toBeNull();
        const submit = byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!;
        expect(submit.disabled).toBe(true);
        submit.click();
        expect(events.submit).toStrictEqual([]);
    });

    it('lets the user accept removing PDF/A conformance before optimizing, forwards removePdfa, and resets on a new session', async () => {
        const { host, props, events } = await openDialog({
            inspection: {
                status: 'loading',
                data: null,
                ineligibleReason: null,
                pdfaLevel: null,
            },
        });
        props.value = {
            ...props.value,
            inspection: {
                status: 'ready',
                data: { ...INSPECTION, pdfaLevel: 'PDF/A-3B' },
                ineligibleReason: null,
                pdfaLevel: 'PDF/A-3B',
            },
        };
        await nextTick();
        await nextTick();

        const warning = byTestId(host, 'optimize-pdf-pdfa-warning');
        expect(warning?.textContent).toContain('PDF/A-3B');
        expect(byTestId(host, 'optimize-pdf-presets')).not.toBeNull();

        const submit = byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!;
        expect(submit.disabled).toBe(true);
        submit.click();
        expect(events.submit).toStrictEqual([]);

        const checkbox = byTestId<HTMLInputElement>(host, 'optimize-pdf-accept-remove-pdfa')!;
        expect(checkbox.checked).toBe(false);
        checkbox.checked = true;
        checkbox.dispatchEvent(new Event('change'));
        await nextTick();

        expect(submit.disabled).toBe(false);
        submit.click();
        expect(events.submit).toStrictEqual([{ preset: 'balancedScanned', removePdfa: true }]);

        // Ready candidate shows PDF/A removed chip and keeps removePdfa when comparing presets.
        props.value = {
            ...props.value,
            candidate: READY_CANDIDATE,
            readySizes: { original: '19.1 MB', optimized: '5.7 MB', percent: '70%' },
        };
        await nextTick();
        expect(byTestId(host, 'optimize-pdf-pdfa-warning')).toBeNull();
        expect(byTestId(host, 'optimize-pdf-diagnostics')?.textContent).toContain('PDF/A removed');
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-switch-smallScanned')!.click();
        await nextTick();
        expect(events.submit.at(-1)).toStrictEqual({ preset: 'smallScanned', removePdfa: true });

        // Starting a new session requires opting in again.
        props.value = {
            ...props.value,
            session: 2,
            candidate: null,
            readySizes: null,
        };
        await nextTick();
        expect(byTestId<HTMLInputElement>(host, 'optimize-pdf-accept-remove-pdfa')!.checked).toBe(false);
        expect(byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.disabled).toBe(true);
    });

    it('turns any edited control into custom settings, and a preset card resets them', async () => {
        const { host, events } = await openDialog();
        presetButton(host, 'highQuality').click();
        await nextTick();
        byTestId(host, 'optimize-pdf-custom-toggle')!.click();
        await nextTick();

        expect(byTestId(host, 'optimize-pdf-presets')?.dataset.variant).toBe('table');
        const dpi150 = byTestId<HTMLButtonElement>(host, 'optimize-pdf-dpi-150')!;
        expect(dpi150.getAttribute('role')).toBe('radio');
        dpi150.click();
        await nextTick();
        expect(dpi150.getAttribute('aria-checked')).toBe('true');

        const scale100 = byTestId<HTMLButtonElement>(host, 'optimize-pdf-scale-100')!;
        scale100.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
        await nextTick();
        expect(byTestId<HTMLButtonElement>(host, 'optimize-pdf-scale-75')!.getAttribute('aria-checked')).toBe('true');
        expect(byTestId(host, 'optimize-pdf-custom-badge')).not.toBeNull();
        expect(presetButton(host, 'highQuality').getAttribute('aria-checked')).toBe('false');

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.click();
        expect(events.submit.at(-1)).toStrictEqual({
            preset: 'custom',
            settings: {
                mode: 'lossy',
                maxDpi: 150,
                imageScale: 0.75,
                jpegQuality: 78,
                colorMode: 'original',
                scope: 'all',
                recompressFlateImages: true,
                losslessImageOptimization: true,
                stripThumbnails: false,
            },
        });

        presetButton(host, 'smallScanned').click();
        await nextTick();
        expect(byTestId(host, 'optimize-pdf-custom-badge')).toBeNull();
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.click();
        expect(events.submit.at(-1)).toStrictEqual({ preset: 'smallScanned' });
    });

    it('never asks for 1-bit embedded images, which the engine refuses', async () => {
        const { host, events } = await openDialog();
        presetButton(host, 'highQuality').click();
        await nextTick();
        byTestId(host, 'optimize-pdf-custom-toggle')!.click();
        await nextTick();
        const choose = async (id: string) => {
            byTestId<HTMLButtonElement>(host, id)!.click();
            await nextTick();
            byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.click();
            return events.submit.at(-1);
        };
        await choose('optimize-pdf-scope-embeddedImagesOnly');
        expect(await choose('optimize-pdf-color-blackAndWhite')).toMatchObject({ settings: { colorMode: 'blackAndWhite', scope: 'all' } });
        expect(await choose('optimize-pdf-scope-embeddedImagesOnly')).toMatchObject({
            settings: { colorMode: 'grayscale', scope: 'embeddedImagesOnly' },
        });
    });

    it('shows a ready candidate with its sizes and saves it from the click', async () => {
        const { host, events } = await openDialog({
            candidate: READY_CANDIDATE,
            readySizes: { original: '19.1 MB', optimized: '5.7 MB', percent: '70%' },
        });

        expect(byTestId(host, 'optimize-pdf-ready-sizes')?.textContent).toContain('19.1 MB → 5.7 MB');
        expect(byTestId(host, 'optimize-pdf-ready-sizes')?.textContent).toContain('70% smaller');
        expect(byTestId(host, 'optimize-pdf-diagnostics')?.textContent).toContain('22 pages optimized');
        expect(byTestId(host, 'optimize-pdf-diagnostics')?.textContent).toContain('3 photos converted to JPEG');
        expect(byTestId(host, 'optimize-pdf-submit')).toBeNull();
        expect(byTestId(host, 'optimize-pdf-inspect-toggle')).not.toBeNull();
        // Lossy candidates that changed images/pages open the sample preview automatically.
        expect(byTestId(host, 'optimize-pdf-preview')).not.toBeNull();
        expect(byTestId(host, 'optimize-pdf-compare-presets')).not.toBeNull();
        const activePresetSwitch = byTestId<HTMLButtonElement>(host, 'optimize-pdf-switch-balancedScanned')!;
        expect(activePresetSwitch.disabled).toBe(false);
        expect(activePresetSwitch.getAttribute('aria-current')).toBe('true');
        expect(activePresetSwitch.getAttribute('role')).toBeNull();
        expect(activePresetSwitch.textContent).toContain('-70%');

        // Clicking the active preset or arrowing through Compare Presets does not launch a run.
        activePresetSwitch.click();
        activePresetSwitch.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
        activePresetSwitch.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
        await nextTick();
        expect(events.submit).toStrictEqual([]);

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-switch-smallScanned')!.click();
        await nextTick();
        expect(events.submit).toStrictEqual([{ preset: 'smallScanned' }]);

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-save-copy')!.click();
        // The emit runs inside the click, so a browser picker keeps its user activation.
        expect(events.saveCopy).toBe(1);
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-adjust')!.click();
        expect(events.adjust).toBe(1);
    });

    it('keeps one modal width across settings, a ready candidate, its sample and Adjust', async () => {
        const { host, props } = await openDialog();
        const width = () => byTestId(host, 'modal')!.dataset.contentClass;
        const settingsWidth = width();
        expect(settingsWidth).toBe('optimize-dialog');

        byTestId(host, 'optimize-pdf-custom-toggle')!.click();
        await nextTick();
        expect(width()).toBe(settingsWidth);

        props.value = { ...props.value, candidate: READY_CANDIDATE };
        await nextTick();
        // A lossy candidate opens its sample comparison.
        expect(byTestId(host, 'optimize-pdf-preview')).not.toBeNull();
        expect(width()).toBe(settingsWidth);

        byTestId(host, 'optimize-pdf-inspect-toggle')!.click();
        await nextTick();
        expect(byTestId(host, 'optimize-pdf-preview')).toBeNull();
        expect(width()).toBe(settingsWidth);

        props.value = { ...props.value, candidate: null };
        await nextTick();
        expect(width()).toBe(settingsWidth);
    });

    it('cannot be dismissed and shows no close button while the copy is being written', async () => {
        const { host, props } = await openDialog({ candidate: READY_CANDIDATE });
        const modal = () => byTestId(host, 'modal')!;
        expect(modal().dataset.dismissible).toBe('true');
        expect(modal().dataset.close).toBe('true');

        props.value = { ...props.value, isSaving: true };
        await nextTick();
        expect(modal().dataset.dismissible).toBe('false');
        expect(modal().dataset.close).toBe('false');

        props.value = { ...props.value, isSaving: false };
        await nextTick();
        expect(modal().dataset.dismissible).toBe('true');
        expect(modal().dataset.close).toBe('true');
    });

    it('keeps its choices when hidden and revealed, and starts over only for a new session', async () => {
        const { host, open, props } = await openDialog();
        presetButton(host, 'smallScanned').click();
        byTestId(host, 'optimize-pdf-custom-toggle')!.click();
        await nextTick();

        open.value = false;
        await nextTick();
        open.value = true;
        await nextTick();
        expect(presetButton(host, 'smallScanned').getAttribute('aria-checked')).toBe('true');
        expect(byTestId(host, 'optimize-pdf-custom-settings')).not.toBeNull();

        props.value = { ...props.value, session: 2 };
        await nextTick();
        expect(presetButton(host, 'smallScanned').getAttribute('aria-checked')).toBe('false');
        expect(byTestId(host, 'optimize-pdf-custom-settings')).toBeNull();
    });

    it('does not emit a second save while one is in flight', async () => {
        const { host, events } = await openDialog({
            candidate: READY_CANDIDATE,
            isSaving: true,
        });

        const save = byTestId<HTMLButtonElement>(host, 'optimize-pdf-save-copy')!;
        expect(save.disabled).toBe(true);
        save.click();
        expect(events.saveCopy).toBe(0);
    });
});

it('labels a one-page JPEG draft, retires its URLs immediately, and keeps Save Copy gated on Ready', async () => {
    const makeUrl = vi.spyOn(URL, 'createObjectURL');
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    const { host, props, events } = await openDialog({ hasUnsavedChanges: true });
    presetButton(host, 'highQuality').click();
    await nextTick();
    byTestId(host, 'optimize-pdf-custom-toggle')!.click();
    await nextTick();
    const slider = byTestId<HTMLInputElement>(host, 'optimize-pdf-quality')!;
    slider.value = '65';
    slider.dispatchEvent(new Event('input'));
    await nextTick();
    expect(events.draft.at(-1)).toMatchObject({ jpegQuality: 65 });

    const sample = { pageNumber: 3, width: 200, height: 300, dpi: 96, png: new Uint8Array([1]) };
    const frame = { sample, jpeg: new Uint8Array([2]) };
    props.value.draft = { pageNumber: 3, status: 'ready', frame };
    await nextTick();
    const draft = byTestId(host, 'optimize-pdf-draft')!;
    expect(draft.textContent).toContain('Draft preview · page 3');
    expect(draft.textContent).toContain('JPEG quality sample');
    expect(draft.textContent).toContain('Last saved revision');
    expect(byTestId(draft, 'optimize-pdf-preview-page')).toBeNull();
    expect(byTestId(host, 'optimize-pdf-save-copy')).toBeNull();
    expect(makeUrl.mock.calls.map(([blob]) => (blob instanceof Blob ? blob.type : null))).toEqual(['image/png', 'image/jpeg']);

    const firstUrls = makeUrl.mock.results.map(({ value }) => value);
    props.value.draft = { pageNumber: 3, status: 'loading', frame: null };
    await nextTick();
    expect(byTestId(draft, 'optimize-pdf-preview-after')).toBeNull();
    expect(revoke.mock.calls.flat()).toEqual(firstUrls);

    props.value.draft = { pageNumber: 3, status: 'ready', frame };
    await nextTick();
    presetButton(host, 'lossless').click();
    await nextTick();
    expect(events.draft.at(-1)).toBeNull();
    props.value.candidate = READY_CANDIDATE;
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-draft')).toBeNull();
    expect(byTestId(host, 'optimize-pdf-save-copy')).not.toBeNull();
    expect(revoke.mock.calls.flat()).toEqual(makeUrl.mock.results.map(({ value }) => value));
    makeUrl.mockRestore();
    revoke.mockRestore();
});

it('keeps one comparison stage and the same-page draft under a loading indicator while the quality changes', async () => {
    const makeUrl = vi.spyOn(URL, 'createObjectURL');
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    const { host, props } = await openDialog();
    presetButton(host, 'highQuality').click();
    await nextTick();
    byTestId(host, 'optimize-pdf-custom-toggle')!.click();
    await nextTick();

    props.value.draft = { pageNumber: 3, status: 'loading', frame: null };
    await nextTick();
    const stage = byTestId(host, 'optimize-pdf-preview-stage')!;
    expect(byTestId(stage, 'optimize-pdf-preview-loading')).not.toBeNull();
    expect(byTestId(stage, 'optimize-pdf-preview-after')).toBeNull();

    const sample = { pageNumber: 3, width: 200, height: 300, dpi: 96, png: new Uint8Array([1]) };
    const frame = { sample, jpeg: new Uint8Array([2]) };
    props.value.draft = { pageNumber: 3, status: 'ready', frame };
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-preview-stage')).toBe(stage);
    expect(byTestId(stage, 'optimize-pdf-preview-loading')).toBeNull();
    const shownAfter = byTestId<HTMLImageElement>(stage, 'optimize-pdf-preview-after')!.src;
    const urlCount = makeUrl.mock.calls.length;

    // Another quality for the same page: the last frame stays under the indicator.
    props.value.draft = { pageNumber: 3, status: 'loading', frame };
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-preview-stage')).toBe(stage);
    expect(byTestId(stage, 'optimize-pdf-preview-loading')).not.toBeNull();
    expect(byTestId<HTMLImageElement>(stage, 'optimize-pdf-preview-after')!.src).toBe(shownAfter);
    expect(makeUrl.mock.calls.length).toBe(urlCount);
    expect(revoke).not.toHaveBeenCalled();

    // Another page: the stage empties, keeping its place.
    props.value.draft = { pageNumber: 4, status: 'loading', frame: null };
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-preview-stage')).toBe(stage);
    expect(byTestId(stage, 'optimize-pdf-preview-after')).toBeNull();
    expect(byTestId(stage, 'optimize-pdf-preview-loading')).not.toBeNull();
    expect(revoke).toHaveBeenCalledTimes(2);

    props.value.draft = { pageNumber: 4, status: 'unavailable', frame: null };
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-preview-stage')).toBe(stage);
    expect(byTestId(stage, 'optimize-pdf-preview-unavailable')).not.toBeNull();
    makeUrl.mockRestore();
    revoke.mockRestore();
});

it('replaces the spinning disabled Optimize submit button with Hide while running', async () => {
    const { host, props, events } = mountDialog({ isRunning: true });
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-submit')).toBeNull();
    expect(byTestId(host, 'optimize-pdf-cancel')).not.toBeNull();
    const hideButton = byTestId<HTMLButtonElement>(host, 'optimize-pdf-hide')!;
    expect(hideButton).not.toBeNull();
    expect(host.querySelector('[name="i-ph-circle-notch"]')).toBeNull();
    hideButton.click();
    expect(events.hide).toBe(1);
    props.value.isRunning = false;
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-hide')).toBeNull();
    expect(byTestId(host, 'optimize-pdf-submit')).not.toBeNull();
});
