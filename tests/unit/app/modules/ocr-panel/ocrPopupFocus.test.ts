// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireRequestId, type IOcrLanguage } from '@contracts/shared';
import { LOCALE_MESSAGES } from '@i18n-app';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, effectScope, h, nextTick, ref, type EffectScope } from 'vue';
import type { IOcrResults, IOcrRunReport, IOcrSettings, IOcrUiProgress } from '@app/utils/ocr/ocrTypes';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

const popupSource = readFileSync('app/modules/ocr-panel/components/OcrPopup.vue', 'utf8');

const useOcrMock = vi.hoisted(() => vi.fn());
const isAndroidAppMock = vi.hoisted(() => vi.fn(() => false));

function resolveEnglishMessage(key: string, params?: Record<string, unknown>): string {
    const value = key.split('.').reduce<unknown>((node, segment) => {
        if (node && typeof node === 'object' && segment in node) {
            return (node as Record<string, unknown>)[segment];
        }
        return undefined;
    }, LOCALE_MESSAGES.en);
    if (typeof value !== 'string') {
        return key;
    }
    if (!params) {
        return value;
    }
    return value.replace(/\{(\w+)\}/gu, (_match, name: string) => String(params[name] ?? ''));
}

vi.mock('@app/composables/useCompactViewport', () => ({ useCompactViewport: () => ({ isCompactViewport: ref(false) }) }));
vi.mock('@app/composables/useOcr', () => ({ useOcr: useOcrMock }));
vi.mock('@app/utils/appLocaleRuntime', async (importOriginal) => importOriginal());
vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        locale: ref('en'),
        t: resolveEnglishMessage,
    }),
}));
vi.mock('@vueuse/core', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@vueuse/core')>()),
    useClipboard: () => ({ copy: vi.fn(async () => {}) }),
    useTimeoutFn: () => ({
        start: vi.fn(),
        stop: vi.fn(),
    }),
}));
const platformApi = createElectronPlatformApiFixture();
vi.mock('@app/utils/platform', () => ({
    isInstalledAndroidApp: isAndroidAppMock,
    getPlatformAPI: () => platformApi,
    requestBrowserToolPanelPrewarm: vi.fn(),
}));

vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
const { useOcrPopupPresenter } = await import('@app/modules/ocr-panel/runtime/useOcrPopupPresenter');
const { default: OcrPopup } = await import('@app/modules/ocr-panel/components/OcrPopup.vue');
const { default: AppTranslation } = await import('@app/components/AppTranslation.vue');

const ModalStub = defineComponent({
    props: {
        open: { type: Boolean, default: false },
        dismissible: { type: Boolean, default: true },
        contentClass: { type: [String, Array, Object], default: undefined },
        bodyClass: { type: [String, Array, Object], default: undefined },
        footerClass: { type: [String, Array, Object], default: undefined },
    },
    setup:
        (props, { slots }) =>
        () =>
            props.open
                ? h('div', { role: 'dialog', class: props.contentClass, 'data-dismissible': String(props.dismissible) }, [
                      slots.description?.(),
                      slots.default?.(),
                      h('div', { class: props.bodyClass }, slots.body?.()),
                      h('div', { class: props.footerClass }, slots.footer?.()),
                  ])
                : null,
});

const SlotPassthroughStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            h('div', [slots.legend?.(), slots.label?.(), slots.default?.({ open: false }), slots.content?.()]),
});

const RadioGroupStub = defineComponent({
    props: {
        name: { type: String, required: true },
        legend: { type: String, default: undefined },
        variant: { type: String, default: undefined },
        items: { type: Array<{ label: string }>, required: true },
        legendClass: { type: String, default: undefined },
    },
    setup:
        (props, { slots }) =>
        () =>
            h(
                'fieldset',
                {
                    'data-name': props.name,
                    'data-variant': props.variant,
                },
                [
                    props.legend || slots.legend ? h('legend', { class: props.legendClass }, slots.legend?.() ?? props.legend) : null,
                    ...props.items.map((item) => h('label', { 'data-slot': 'label' }, item.label)),
                ],
            ),
});

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: { label: { type: String, default: '' }, disabled: { type: Boolean, default: false } },
    setup:
        (props, { attrs, slots }) =>
        () =>
            h('button', { ...attrs, type: 'button', disabled: props.disabled }, slots.default?.() ?? props.label),
});

const activeCleanups = new Set<() => void>();
const updateOpen = vi.fn();

function mountPopup(options: { isExportingDocx?: boolean } = {}) {
    const languages = ref<IOcrLanguage[]>([
        { code: 'eng', script: 'latin', direction: 'ltr', modelState: 'installed' },
        { code: 'heb', script: 'hebrew', direction: 'rtl', modelState: 'installed' },
        { code: 'grc', script: 'greek', direction: 'ltr', modelState: 'missing' },
        { code: 'rus', script: 'cyrillic', direction: 'ltr', modelState: 'installed' },
    ]);
    const settings = ref<IOcrSettings>({
        pageRange: 'all',
        customRange: '',
        selectedLanguages: ['eng'],
        qualityProfile: 'balanced',
        preprocessingMode: 'off',
        pageSegmentationMode: null,
        supersessionPolicy: 'replace-all',
    });
    const results = ref<IOcrResults>({
        pages: new Map(),
        languages: [],
        completedAt: null,
        searchablePdfResult: null,
    });
    const progress = ref<IOcrUiProgress>({
        isRunning: false,
        phase: 'preparing',
        currentPage: 0,
        totalPages: 0,
        processedCount: 0,
        phaseProgress: null,
    });
    const applyResult = Promise.withResolvers<boolean>();

    useOcrMock.mockReturnValue({
        availableLanguages: languages,
        languageLoadState: ref<'idle' | 'loading' | 'ready' | 'error'>('ready'),
        settings,
        activeRunSettings: ref<IOcrSettings | null>(null),
        lastCompletedRunSettings: ref<IOcrSettings | null>(null),
        progress,
        results,
        error: ref<string | null>(null),
        lastRunReport: ref<IOcrRunReport | null>(null),
        isExporting: ref(false),
        hasResults: computed(() => results.value.searchablePdfResult !== null),
        progressPercent: computed(() => 0),
        loadLanguages: vi.fn(async () => {}),
        runOcr: vi.fn(async () => {}),
        cancelOcr: vi.fn(async () => ({ canceled: true })),
        clearResults: vi.fn(),
        clearLastRunReport: vi.fn(),
        clearRunSettingsHistory: vi.fn(),
        exportDocx: vi.fn(),
    });

    const workingCopyPath = ref(requireDocumentRef('/tmp/focus-test.pdf'));
    const scope: EffectScope = effectScope();
    const presenter = scope.run(() =>
        useOcrPopupPresenter({
            context: {
                currentPage: ref(1),
                totalPages: ref(3),
                workingCopyPath,
                busy: ref(false),
            },
            applyResult: () => applyResult.promise,
        }),
    )!;

    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(OcrPopup, {
                    presenter,
                    currentPage: 1,
                    totalPages: 3,
                    workingCopyPath: workingCopyPath.value,
                    open: true,
                    isExportingDocx: options.isExportingDocx,
                    'onUpdate:open': updateOpen,
                }),
        }),
    );
    app.component('AppTranslation', AppTranslation);
    app.component('AppModal', ModalStub);
    app.component('AppButton', ButtonStub);
    app.component('AppIcon', SlotPassthroughStub);
    app.component('AppRadioGroup', RadioGroupStub);
    app.component('AppInput', SlotPassthroughStub);
    app.component('AppCollapsible', SlotPassthroughStub);
    app.component('AppCheckbox', SlotPassthroughStub);
    app.component('AppFormField', SlotPassthroughStub);
    app.component('AppSelect', SlotPassthroughStub);
    app.component('AppTooltip', SlotPassthroughStub);
    app.component('AppPopover', SlotPassthroughStub);
    app.component('AppSearchInput', SlotPassthroughStub);
    app.mount(host);

    const cleanup = () => {
        app.unmount();
        scope.stop();
        host.remove();
        activeCleanups.delete(cleanup);
    };
    activeCleanups.add(cleanup);

    const chipToggle = (code: string) => host.querySelector<HTMLButtonElement>(`[data-language-code="${code}"] .language-chip-toggle`);
    const promoteButton = (code: string) => host.querySelector<HTMLButtonElement>(`[data-language-code="${code}"] .chip-promote-button`);

    return {
        host,
        settings,
        progress,
        results,
        applyResult,
        chipToggle,
        promoteButton,
    };
}

afterEach(() => {
    for (const cleanup of [...activeCleanups]) {
        cleanup();
    }
    vi.clearAllMocks();
    isAndroidAppMock.mockReturnValue(false);
});

describe('OcrPopup language picker keyboard focus and accessible controls', () => {
    it('keeps the pointer scroll offset and the list ahead of the multilingual note when a second language moves groups', async () => {
        const { host, chipToggle, settings } = mountPopup();
        await nextTick();
        const list = host.querySelector<HTMLElement>('.language-picker-list')!;
        Object.defineProperties(list, {
            clientHeight: { value: 100 },
            scrollHeight: { value: 400 },
        });
        list.scrollTop = 160;

        const hebrewBefore = chipToggle('heb')!;
        hebrewBefore.focus();
        const focusSpy = vi.spyOn(HTMLElement.prototype, 'focus');
        hebrewBefore.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
        // Model the browser adjusting the offset when the clicked chip leaves the list group.
        list.scrollTop = 130;
        await nextTick();
        await nextTick();

        const hebrewAfter = chipToggle('heb')!;
        expect(settings.value.selectedLanguages).toEqual(['eng', 'heb']);
        expect(hebrewAfter).not.toBe(hebrewBefore);
        expect(document.activeElement).toBe(hebrewAfter);
        expect(focusSpy).toHaveBeenCalledWith({ preventScroll: true });
        focusSpy.mockRestore();
        expect(list.scrollTop).toBe(160);
        // The note scrolls with the list as its last item, so the page keeps a single scroll region.
        expect(list.lastElementChild?.getAttribute('role')).toBe('note');
    });

    it('restores focus to the affected language checkbox after toggling and after clicking Make primary', async () => {
        const { chipToggle, promoteButton, settings } = mountPopup();
        await nextTick();

        // Checking Hebrew moves it from Installed to Selected (remounting the checkbox) and restores focus to it.
        const hebrewBefore = chipToggle('heb')!;
        hebrewBefore.focus();
        hebrewBefore.click();
        await nextTick();
        await nextTick();

        expect(settings.value.selectedLanguages).toEqual(['eng', 'heb']);
        const hebrewAfterSelect = chipToggle('heb')!;
        expect(hebrewAfterSelect.getAttribute('aria-checked')).toBe('true');
        expect(document.activeElement).toBe(hebrewAfterSelect);

        // Activating "Make primary" promotes Hebrew and removes that button; focus lands on Hebrew's checkbox.
        const promoteHebrew = promoteButton('heb')!;
        expect(promoteHebrew.getAttribute('aria-label')).toContain(promoteHebrew.textContent?.trim() ?? '');
        promoteHebrew.focus();
        promoteHebrew.click();
        await nextTick();
        await nextTick();

        expect(settings.value.selectedLanguages).toEqual(['heb', 'eng']);
        expect(promoteButton('heb')).toBeNull();
        expect(document.activeElement).toBe(chipToggle('heb'));

        // Unchecking Hebrew moves it back out of Selected and restores focus to its checkbox.
        chipToggle('heb')!.click();
        await nextTick();
        await nextTick();

        expect(settings.value.selectedLanguages).toEqual(['eng']);
        const hebrewAfterUnselect = chipToggle('heb')!;
        expect(hebrewAfterUnselect.getAttribute('aria-checked')).toBe('false');
        expect(document.activeElement).toBe(hebrewAfterUnselect);
    });
});

describe('OcrPopup layout', () => {
    it.each([true, false])('shows the foreground hint during a run only in the installed Android app (%s)', async (installed) => {
        isAndroidAppMock.mockReturnValue(installed);
        const { host, progress } = mountPopup();
        const hint = LOCALE_MESSAGES.en.androidShell.foregroundJobHint;
        expect(host.textContent).not.toContain(hint);

        progress.value.isRunning = true;
        await nextTick();
        expect(host.textContent?.includes(hint)).toBe(installed);
        expect(host.querySelector('.ocr-progress-panel[role="status"]')?.textContent).not.toContain(hint);

        progress.value.isRunning = false;
        await nextTick();
        expect(host.textContent).not.toContain(hint);
    });

    it('anchors only Configure and reserves a button row from Running through Applying to Results', async () => {
        const { host, progress, results, applyResult } = mountPopup();
        const dialog = host.querySelector('[role="dialog"]')!;
        const footer = dialog.querySelector('.ocr-dialog-footer')!;
        expect(dialog.classList.contains('is-configuring')).toBe(true);
        expect(popupSource.match(/:global\(\.ocr-dialog-content\) \{([^}]+)\}/u)?.[1]).not.toMatch(/\b(?:top|translate):/u);
        expect(popupSource).toMatch(
            /:global\(\.ocr-dialog-content\.is-configuring\) \{[^}]*top: var\(--app-ocr-dialog-top\);[^}]*translate: -50% 0;/u,
        );
        expect(popupSource).toMatch(/:global\(\.ocr-dialog-footer\) \{[^}]*min-block-size:\s*calc\(var\(--app-control-height-sm\)/u);

        Array.from(footer.querySelectorAll('button'))
            .find((button) => button.textContent === 'Start OCR')!
            .click();
        progress.value.isRunning = true;
        await nextTick();
        expect(dialog.classList.contains('is-configuring')).toBe(false);
        expect(footer.querySelector('button')?.textContent).toBe('Cancel OCR');

        progress.value.isRunning = false;
        results.value.searchablePdfResult = {
            requestId: requireRequestId('ocr-layout'),
            pdfPath: requireDocumentRef('/tmp/ocr-layout-result.pdf'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('ocr-layout-source'),
            requiresCleanupAck: true,
        };
        await nextTick();
        expect(dialog.classList.contains('is-configuring')).toBe(false);
        expect(dialog.querySelector('.ocr-dialog-footer')).toBe(footer);
        expect(footer.querySelector('button')?.textContent).toBe('Hide');

        applyResult.resolve(true);
        await applyResult.promise;
        await nextTick();
        expect(dialog.classList.contains('is-configuring')).toBe(false);
        expect(dialog.querySelector('.ocr-results-panel')).not.toBeNull();
    });

    it('stacks the settings row and allows the Recognition mode labels to wrap at narrow dialog widths', () => {
        const { host } = mountPopup();
        const row = host.querySelector('.section-row')!;
        expect(row.querySelector('[data-name^="ocrPreprocessingMode-"]')).not.toBeNull();
        expect(row.querySelectorAll('.section')).toHaveLength(2);

        const labels = host.querySelectorAll('[data-name^="ocrQualityProfile-"] [data-slot="label"]');
        expect(Array.from(labels, (label) => label.textContent)).toEqual(Object.values(LOCALE_MESSAGES.en.ocr.qualityProfile.options));
        expect(popupSource).toMatch(
            /@container ocr-dialog \(width <= 28rem\) \{\s*\.section-row \{\s*grid-template-columns: minmax\(0, 1fr\)/u,
        );
        const radioGroupSource = readFileSync('app/components/ui/AppRadioGroup.vue', 'utf8');
        expect(popupSource).toMatch(/block\s+class="ocr-segmented"/u);
        expect(radioGroupSource).toMatch(
            /\.app-radio-group--block \.app-radio-group__label \{[^}]*white-space: normal;\s*overflow-wrap: var\(--app-radio-label-overflow-wrap, anywhere\);/u,
        );
        expect(popupSource).toMatch(
            /@media \(width <= 30rem\) \{\s*:global\(\.ocr-dialog-content\) \{\s*width: var\(--app-overlay-viewport-width\)/u,
        );
    });

    it('uses unified segmented tables without gap or truncation, sentence-case titles, and shared disclosure and note roles', async () => {
        const { host, chipToggle } = mountPopup();
        await nextTick();

        const segmentedFieldsets = Array.from(host.querySelectorAll<HTMLFieldSetElement>('fieldset[data-variant="table"]'));
        expect(segmentedFieldsets).toHaveLength(3);
        for (const fieldset of segmentedFieldsets) {
            expect(fieldset.classList.contains('gap-x-1')).toBe(false);
            const legend = fieldset.querySelector('legend');
            expect(legend?.classList.contains('app-inspector-title')).toBe(true);
            for (const label of fieldset.querySelectorAll('[data-slot="label"]')) {
                expect(label.classList.contains('truncate')).toBe(false);
            }
        }

        const disclosure = host.querySelector<HTMLButtonElement>('.supersession-advanced-toggle');
        expect(disclosure?.classList.contains('app-disclosure')).toBe(true);

        chipToggle('heb')!.click();
        await nextTick();
        const note = host.querySelector<HTMLElement>('.language-multilingual-note[role="note"]');
        expect(note?.classList.contains('app-inspector-note')).toBe(true);
    });

    it('announces the complete progress phrase and preserves the counter width through a digit boundary', async () => {
        const { host, progress } = mountPopup();
        progress.value = { ...progress.value, isRunning: true, phase: 'processing', processedCount: 9, totalPages: 500 };
        await nextTick();
        const status = host.querySelector('[role="status"][aria-live="polite"]')!;
        const counter = status.querySelector<HTMLElement>('.progress-page-count')!;
        expect(status.textContent).toBe('Processing pages: 9/500 completed');
        expect(counter.style.minInlineSize).toBe('3ch');
        expect(popupSource).toMatch(/\.progress-page-count \{[^}]*font-variant-numeric: tabular-nums;/u);

        progress.value.processedCount = 10;
        await nextTick();
        expect(status.textContent).toBe('Processing pages: 10/500 completed');
        expect(counter.style.minInlineSize).toBe('3ch');
    });

    it('hides on Esc or Close in every state: running, applying, and results with a DOCX export underway', async () => {
        const { host, progress, results, applyResult } = mountPopup({ isExportingDocx: true });
        const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
        progress.value.isRunning = true;
        await nextTick();
        expect(dialog.dataset.dismissible).toBe('true');
        const hideRunning = Array.from(dialog.querySelectorAll('button')).find((button) => button.textContent === 'Hide')!;
        expect(hideRunning).toBeDefined();
        hideRunning.click();
        expect(updateOpen).toHaveBeenCalledWith(false);
        updateOpen.mockClear();

        progress.value.isRunning = false;
        results.value.searchablePdfResult = {
            requestId: requireRequestId('ocr-dismiss'),
            pdfPath: requireDocumentRef('/tmp/ocr-dismiss-result.pdf'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('ocr-dismiss-source'),
            requiresCleanupAck: true,
        };
        await nextTick();
        expect(dialog.dataset.dismissible).toBe('true');

        applyResult.resolve(true);
        await applyResult.promise;
        await nextTick();
        expect(dialog.dataset.dismissible).toBe('true');
        const close = Array.from(dialog.querySelectorAll('button')).find((button) => button.textContent === 'Close')!;
        expect(close.disabled).toBe(false);
        close.click();
        expect(updateOpen).toHaveBeenCalledWith(false);
    });
});
