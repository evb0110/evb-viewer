// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import {afterEach, describe, expect, it, vi} from 'vitest';
import {createApp, defineComponent, h, nextTick, ref, type PropType} from 'vue';
import {LOCALE_MESSAGES} from '@i18n-app';
import {formatTranslationLeaf, getNestedTranslationLeaf} from '@i18n-core';
import PdfOptimizeDialog from '@app/modules/pdf-viewer/components/PdfOptimizeDialog.vue';
import type {IPdfOptimizeDraft, TPdfOptimizeDraftOptions} from '@app/types/pdfOptimizeDraft';
import type {IPdfOptimizeCandidateResult, IPdfOptimizeInspection, IPdfOptimizeOptions} from '@contracts/electronApiDocuments';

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
        (_props, {slots}) =>
        () =>
            h('div', slots.default?.()),
});

const ModalStub = defineComponent({
    setup:
        (_props, {slots}) =>
        () =>
            h('section', [slots.description?.(), slots.body?.(), h('footer', slots.footer?.())]),
});

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        loading: Boolean,
        label: String,
    },
    setup:
        (props, {attrs, slots}) =>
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
        items: {
            type: Array as PropType<Array<{value: string; label: string; description: string}>>,
            default: () => [],
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit, slots}) =>
        () =>
            h(
                'fieldset',
                {'data-testid': attrs['data-testid']},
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
                        [slots.label?.({item}), slots.description?.({item})],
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
        (props, {attrs, slots}) =>
        () =>
            h('div', {'data-testid': attrs['data-testid'], role: 'alert'}, [
                h('strong', props.title),
                h('p', props.description),
                slots.actions?.(),
            ]),
});

const CollapsibleStub = defineComponent({
    props: {open: Boolean},
    emits: ['update:open'],
    setup:
        (props, {emit, slots}) =>
        () =>
            h('div', [
                h('div', {onClick: () => emit('update:open', !props.open)}, slots.default?.({open: props.open})),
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
        (props, {attrs, emit}) =>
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

const SliderStub = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: Number,
        disabled: Boolean,
    },
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit}) =>
        () =>
            h('input', {
                type: 'range',
                onInput: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).valueAsNumber),
                value: props.modelValue,
                disabled: props.disabled,
                'data-testid': attrs['data-testid'],
            }),
});

const INSPECTION: IPdfOptimizeInspection = {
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

const READY_CANDIDATE: Extract<IPdfOptimizeCandidateResult, {outcome: 'ready'}> = {
    outcome: 'ready',
    candidateId: 'candidate-1',
    validation: {
        isValid: true,
        tool: 'qpdf',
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
        linearizeRequested: false,
        changedPageNumbers: [1, 2, 3],
    },
};

type TDialogProps = Partial<{
    hasUnsavedChanges: boolean;
    draft: IPdfOptimizeDraft | null;
    inspection: {
        status: 'idle' | 'loading' | 'ready' | 'ineligible' | 'error';
        data: IPdfOptimizeInspection | null;
        ineligibleReason: 'signed' | 'encrypted' | 'pdfa' | 'xfa' | null;
    };
    isRunning: boolean;
    isCancelling: boolean;
    isSaving: boolean;
    notice: {
        kind: 'notSmaller' | 'invalid' | 'documentChanged' | 'failed';
        title: string;
        message: string;
        suggestion: 'switchToHighQuality' | 'disableLinearize' | 'openCustom' | null;
        options: IPdfOptimizeOptions | null;
    } | null;
    candidate: Extract<IPdfOptimizeCandidateResult, {outcome: 'ready'}> | null;
    readySizes: {original: string; optimized: string; percent: string} | null;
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
                    fileName: 'scan.pdf',
                    hasUnsavedChanges: props.value.hasUnsavedChanges ?? false,
                    inspection: props.value.inspection ?? {status: 'ready', data: INSPECTION, ineligibleReason: null},
                    isRunning: props.value.isRunning ?? false,
                    isCancelling: props.value.isCancelling ?? false,
                    isSaving: props.value.isSaving ?? false,
                    progress: null,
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
                    onAdjust: () => {
                        events.adjust += 1;
                    },
                    onSaveCopy: () => {
                        events.saveCopy += 1;
                    },
                }),
        }),
    );
    app.component('UModal', ModalStub);
    app.component('UButton', ButtonStub);
    app.component('URadioGroup', RadioGroupStub);
    app.component('UAlert', AlertStub);
    app.component('UCollapsible', CollapsibleStub);
    app.component('UCheckbox', CheckboxStub);
    app.component('USlider', SliderStub);
    app.component('UBadge', passthrough);
    app.component('UIcon', defineComponent({setup: () => () => null}));
    app.component('UInputNumber', defineComponent({setup: () => () => h('input', {type: 'number'})}));
    app.component('USelectMenu', defineComponent({setup: () => () => null}));
    app.component('UProgress', defineComponent({setup: () => () => h('progress')}));
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return {host, open, props, events};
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
});

describe('PdfOptimizeDialog', () => {
    it('auto-selects and badges the recommended preset once inspection is ready', async () => {
        const {host, events} = await openDialog();

        expect(presetButton(host, 'balancedScanned').getAttribute('aria-checked')).toBe('true');
        expect(presetButton(host, 'lossless').getAttribute('aria-checked')).toBe('false');
        // Mostly scanned pages: Balanced is both badged and selected by default.
        expect(presetButton(host, 'balancedScanned').querySelector('[data-testid="optimize-pdf-recommended"]')).not.toBeNull();
        expect(host.querySelectorAll('[data-testid="optimize-pdf-recommended"]')).toHaveLength(1);

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.click();
        expect(events.submit).toStrictEqual([{preset: 'balancedScanned'}]);
    });

    it('keeps a user-chosen preset when inspection finishes later', async () => {
        const {host, props, events} = await openDialog({
            inspection: {status: 'loading', data: null, ineligibleReason: null},
        });
        presetButton(host, 'smallScanned').click();
        await nextTick();

        props.value = {
            ...props.value,
            inspection: {status: 'ready', data: INSPECTION, ineligibleReason: null},
        };
        await nextTick();
        await nextTick();

        expect(presetButton(host, 'smallScanned').getAttribute('aria-checked')).toBe('true');
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.click();
        expect(events.submit).toStrictEqual([{preset: 'smallScanned'}]);
    });

    it('summarizes the document composition from its inspection', async () => {
        const {host} = await openDialog();

        expect(byTestId(host, 'optimize-pdf-summary')?.textContent).toContain('scan.pdf');
        expect(byTestId(host, 'optimize-pdf-summary')?.textContent).toContain('24 pages');
        expect(byTestId(host, 'optimize-pdf-composition')?.textContent?.trim()).toBe(
            '95% images · ~300 DPI · 20 Flate/raw, 4 JPEG · 22 scanned pages',
        );
    });

    it('refuses an ineligible document before any run', async () => {
        const {host, events} = await openDialog({
            inspection: {status: 'ineligible', data: null, ineligibleReason: 'signed'},
        });

        expect(byTestId(host, 'optimize-pdf-ineligible')?.textContent).toContain('digitally signed');
        const submit = byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!;
        expect(submit.disabled).toBe(true);
        submit.click();
        expect(events.submit).toStrictEqual([]);
    });

    it('notes that unsaved edits are saved first', async () => {
        const {host} = await openDialog({hasUnsavedChanges: true});

        expect(byTestId(host, 'optimize-pdf-dirty-note')?.textContent).toContain('Unsaved changes will be saved before optimizing.');
    });

    it('turns any edited control into custom settings, and a preset card resets them', async () => {
        const {host, events} = await openDialog();
        presetButton(host, 'highQuality').click();
        await nextTick();
        byTestId(host, 'optimize-pdf-custom-toggle')!.click();
        await nextTick();

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-dpi-150')!.click();
        await nextTick();
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-scale-75')!.click();
        await nextTick();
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
                linearize: false,
            },
        });

        presetButton(host, 'smallScanned').click();
        await nextTick();
        expect(byTestId(host, 'optimize-pdf-custom-badge')).toBeNull();
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.click();
        expect(events.submit.at(-1)).toStrictEqual({preset: 'smallScanned'});
    });

    it('disables lossy-only controls while lossless', async () => {
        const {host} = await openDialog();
        presetButton(host, 'lossless').click();
        await nextTick();
        byTestId(host, 'optimize-pdf-custom-toggle')!.click();
        await nextTick();

        expect(byTestId<HTMLInputElement>(host, 'optimize-pdf-quality')!.disabled).toBe(true);
        expect(byTestId<HTMLInputElement>(host, 'optimize-pdf-recompressFlateImages')!.disabled).toBe(true);
        expect(byTestId<HTMLButtonElement>(host, 'optimize-pdf-dpi-300')!.disabled).toBe(true);
        expect(byTestId<HTMLButtonElement>(host, 'optimize-pdf-scale-75')!.disabled).toBe(true);
        expect(byTestId<HTMLInputElement>(host, 'optimize-pdf-linearize')!.disabled).toBe(false);
    });

    it('keeps Cancel enabled while a run is in progress', async () => {
        const {host, events} = await openDialog({isRunning: true});

        const cancel = byTestId<HTMLButtonElement>(host, 'optimize-pdf-cancel')!;
        expect(cancel.disabled).toBe(false);
        expect(byTestId<HTMLButtonElement>(host, 'optimize-pdf-submit')!.disabled).toBe(true);
        expect(byTestId(host, 'optimize-pdf-progress')).not.toBeNull();
        cancel.click();
        expect(events.cancel).toBe(1);
    });

    it('offers a one-click retry from a not-smaller notice', async () => {
        const {host, events} = await openDialog({
            notice: {
                kind: 'notSmaller',
                title: 'No smaller copy with these settings',
                message: 'Lossless optimization found nothing to remove.',
                suggestion: 'switchToHighQuality',
                options: {preset: 'lossless'},
            },
        });
        presetButton(host, 'lossless').click();
        await nextTick();

        expect(byTestId(host, 'optimize-pdf-notice')?.textContent).toContain('found nothing to remove');
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-notice-action')!.click();
        await nextTick();
        expect(events.submit).toStrictEqual([{preset: 'highQuality'}]);
    });

    it('hides a notice about other settings than the selected ones', async () => {
        const {host} = await openDialog({
            notice: {
                kind: 'notSmaller',
                title: 'No smaller copy with these settings',
                message: 'Not smaller.',
                suggestion: null,
                options: {preset: 'blackAndWhite'},
            },
        });

        expect(byTestId(host, 'optimize-pdf-notice')).toBeNull();
        presetButton(host, 'blackAndWhite').click();
        await nextTick();
        expect(byTestId(host, 'optimize-pdf-notice')).not.toBeNull();
    });

    it('shows a ready candidate with its sizes and saves it from the click', async () => {
        const {host, events} = await openDialog({
            candidate: READY_CANDIDATE,
            readySizes: {original: '19.1 MB', optimized: '5.7 MB', percent: '70%'},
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
        expect(byTestId<HTMLButtonElement>(host, 'optimize-pdf-switch-balancedScanned')!.disabled).toBe(true);
        expect(byTestId<HTMLButtonElement>(host, 'optimize-pdf-switch-balancedScanned')!.textContent).toContain('-70%');

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-switch-smallScanned')!.click();
        await nextTick();
        expect(events.submit).toStrictEqual([{preset: 'smallScanned'}]);

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-save-copy')!.click();
        // The emit runs inside the click, so a browser picker keeps its user activation.
        expect(events.saveCopy).toBe(1);
        byTestId<HTMLButtonElement>(host, 'optimize-pdf-adjust')!.click();
        expect(events.adjust).toBe(1);
    });

    it('warns honestly when a lossy preset trims under 2% without compressing any image and offers a stronger preset', async () => {
        const {host, events} = await openDialog({
            candidate: {
                ...READY_CANDIDATE,
                preset: 'highQuality',
                originalBytes: 1_000_000,
                optimizedBytes: 992_000,
                optimizedPages: 0,
                diagnostics: {
                    ...READY_CANDIDATE.diagnostics!,
                    replacedPages: 0,
                    recompressedImages: 0,
                    flateConvertedImages: 0,
                    losslessJpegStripped: 0,
                    changedPageNumbers: [],
                },
            },
            readySizes: {original: '1.0 MB', optimized: '992 KB', percent: '<1%'},
        });

        expect(byTestId(host, 'optimize-pdf-minimal-savings')?.textContent).toContain('No images were recompressed');
        // Preview stays collapsed when no lossy pixel change happened.
        expect(byTestId(host, 'optimize-pdf-preview')).toBeNull();

        byTestId<HTMLButtonElement>(host, 'optimize-pdf-try-stronger')!.click();
        await nextTick();
        expect(events.submit).toStrictEqual([{preset: 'balancedScanned'}]);
    });

    it('keeps the inspected sample page first even when changedPageNumbers is capped below it', async () => {
        const previewRequests: number[] = [];
        const host = document.createElement('div');
        document.body.append(host);
        const open = ref(true);
        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(PdfOptimizeDialog, {
                        open: open.value,
                        'onUpdate:open': (value: boolean) => {
                            open.value = value;
                        },
                        fileName: 'long-scan.pdf',
                        hasUnsavedChanges: false,
                        inspection: {
                            status: 'ready',
                            data: {...INSPECTION, pageCount: 60, samplePageNumber: 60},
                            ineligibleReason: null,
                        },
                        isRunning: false,
                        isCancelling: false,
                        isSaving: false,
                        progress: null,
                        notice: null,
                        candidate: {
                            ...READY_CANDIDATE,
                            pageCount: 60,
                            optimizedPages: 60,
                            diagnostics: {
                                ...READY_CANDIDATE.diagnostics!,
                                changedPageNumbers: Array.from({length: 50}, (_, index) => index + 1),
                            },
                        },
                        readySizes: {original: '60 MB', optimized: '20 MB', percent: '67%'},
                        loadPreview: async (pageNumber: number) => {
                            previewRequests.push(pageNumber);
                            return null;
                        },
                    }),
            }),
        );
        app.component('UModal', ModalStub);
        app.component('UButton', ButtonStub);
        app.component('URadioGroup', RadioGroupStub);
        app.component('UAlert', AlertStub);
        app.component('UCollapsible', CollapsibleStub);
        app.component('UCheckbox', CheckboxStub);
        app.component('USlider', SliderStub);
        app.component('UBadge', passthrough);
        app.component('UIcon', defineComponent({setup: () => () => null}));
        app.component('UInputNumber', defineComponent({setup: () => () => h('input', {type: 'number'})}));
        app.component('USelectMenu', defineComponent({setup: () => () => null}));
        app.component('UProgress', defineComponent({setup: () => () => h('progress')}));
        app.mount(host);
        activeUnmounts.add(() => {
            app.unmount();
            host.remove();
        });
        await nextTick();
        await nextTick();

        expect(previewRequests[0]).toBe(60);
    });

    it('does not emit a second save while one is in flight', async () => {
        const {host, events} = await openDialog({
            candidate: READY_CANDIDATE,
            isSaving: true,
        });

        const save = byTestId<HTMLButtonElement>(host, 'optimize-pdf-save-copy')!;
        expect(save.disabled).toBe(true);
        save.click();
        expect(events.saveCopy).toBe(0);
    });

    it('disables Optimize while preflight inspection is loading and offers page 1 preview for structural-only savings', async () => {
        const loading = await openDialog({
            inspection: {status: 'loading', data: null, ineligibleReason: null},
        });
        expect(byTestId<HTMLButtonElement>(loading.host, 'optimize-pdf-submit')!.disabled).toBe(true);

        const structuralReady = await openDialog({
            candidate: {
                ...READY_CANDIDATE,
                optimizedPages: 0,
                diagnostics: {
                    ...READY_CANDIDATE.diagnostics!,
                    replacedPages: 0,
                    recompressedImages: 0,
                    flateConvertedImages: 0,
                    changedPageNumbers: [],
                },
            },
            readySizes: {original: '2.0 MB', optimized: '1.5 MB', percent: '25%'},
        });
        expect(byTestId(structuralReady.host, 'optimize-pdf-inspect-toggle')).not.toBeNull();
    });
});

it('labels a one-page JPEG draft, retires its URLs immediately, and keeps Save Copy gated on Ready', async () => {
    const makeUrl = vi.spyOn(URL, 'createObjectURL');
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    const {host, props, events} = await openDialog({hasUnsavedChanges: true});
    presetButton(host, 'highQuality').click();
    await nextTick();
    byTestId(host, 'optimize-pdf-custom-toggle')!.click();
    await nextTick();
    const slider = byTestId<HTMLInputElement>(host, 'optimize-pdf-quality')!;
    slider.value = '65';
    slider.dispatchEvent(new Event('input'));
    await nextTick();
    expect(events.draft.at(-1)).toMatchObject({jpegQuality: 65});

    const sample = {pageNumber: 3, width: 200, height: 300, dpi: 96, png: new Uint8Array([1])};
    const frame = {sample, jpeg: new Uint8Array([2])};
    props.value.draft = {pageNumber: 3, status: 'ready', frame};
    await nextTick();
    const draft = byTestId(host, 'optimize-pdf-draft')!;
    expect(draft.textContent).toContain('Draft preview · page 3');
    expect(draft.textContent).toContain('JPEG quality sample');
    expect(draft.textContent).toContain('Last saved revision');
    expect(byTestId(draft, 'optimize-pdf-preview-page')).toBeNull();
    expect(byTestId(host, 'optimize-pdf-save-copy')).toBeNull();
    expect(makeUrl.mock.calls.map(([blob]) => (blob instanceof Blob ? blob.type : null))).toEqual(['image/png', 'image/jpeg']);

    const firstUrls = makeUrl.mock.results.map(({value}) => value);
    props.value.draft = {pageNumber: 3, status: 'loading', frame: null};
    await nextTick();
    expect(byTestId(draft, 'optimize-pdf-preview-after')).toBeNull();
    expect(revoke.mock.calls.flat()).toEqual(firstUrls);

    props.value.draft = {pageNumber: 3, status: 'ready', frame};
    await nextTick();
    presetButton(host, 'lossless').click();
    await nextTick();
    expect(events.draft.at(-1)).toBeNull();
    props.value.candidate = READY_CANDIDATE;
    await nextTick();
    expect(byTestId(host, 'optimize-pdf-draft')).toBeNull();
    expect(byTestId(host, 'optimize-pdf-save-copy')).not.toBeNull();
    expect(revoke.mock.calls.flat()).toEqual(makeUrl.mock.results.map(({value}) => value));
    makeUrl.mockRestore();
    revoke.mockRestore();
});
