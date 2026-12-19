// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireRequestId, type IOcrLanguage } from '@contracts/shared';
import { LOCALE_MESSAGES } from '@i18n-app';
import { formatTranslationLeaf, getNestedTranslationLeaf, type TMessageParams } from '@i18n-core';
import AppInput from '@app/components/ui/AppInput.vue';
import AppButton from '@app/components/ui/AppButton.vue';
import AppCheckbox from '@app/components/ui/AppCheckbox.vue';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, effectScope, h, nextTick, ref, type EffectScope } from 'vue';
import type { IOcrResults, IOcrRunReport, IOcrSettings, IOcrUiProgress } from '@app/utils/ocr/ocrTypes';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

const popupSource = readFileSync('app/modules/ocr-panel/components/OcrPopup.vue', 'utf8');

const useOcrMock = vi.hoisted(() => vi.fn());
const isAndroidAppMock = vi.hoisted(() => vi.fn(() => false));

function resolveEnglishMessage(key: string, params?: TMessageParams) {
    return formatTranslationLeaf(getNestedTranslationLeaf(LOCALE_MESSAGES.en, key) ?? key, params, 'en');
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
}));

vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
const { useOcrPopupPresenter } = await import('@app/modules/ocr-panel/runtime/useOcrPopupPresenter');
const { default: OcrPopup } = await import('@app/modules/ocr-panel/components/OcrPopup.vue');
const { default: AppTranslation } = await import('@app/components/AppTranslation.vue');

const ModalStub = defineComponent({
    props: {
        open: { type: Boolean, default: false },
        title: { type: String, required: true },
        content: { type: Object, required: true },
        dismissible: { type: Boolean, default: true },
        contentClass: { type: [String, Array, Object], default: undefined },
        bodyClass: { type: [String, Array, Object], default: undefined },
        footerClass: { type: [String, Array, Object], default: undefined },
    },
    setup:
        (props, { slots }) =>
        () =>
            props.open
                ? h(
                      'div',
                      {
                          role: 'dialog',
                          class: props.contentClass,
                          'data-dismissible': String(props.dismissible),
                          onKeydown: (event: KeyboardEvent) => {
                              if (event.key === 'Escape') {
                                  props.content.onEscapeKeyDown(event);
                              }
                          },
                      },
                      [
                          h('h2', props.title),
                          slots.description?.(),
                          slots.default?.(),
                          h('div', { class: props.bodyClass }, slots.body?.()),
                          h('div', { class: props.footerClass }, slots.footer?.()),
                      ],
                  )
                : null,
});

const SlotPassthroughStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            h('div', [slots.legend?.(), slots.label?.(), slots.default?.({ open: false }), slots.content?.()]),
});

const SelectStub = defineComponent({
    props: {
        items: { type: Array<{ label: string; value: string }>, required: true },
        modelValue: { type: String, required: true },
        content: { type: Object, default: undefined },
    },
    emits: ['update:modelValue'],
    setup:
        (props, { emit }) =>
        () =>
            h(
                'select',
                {
                    role: 'combobox',
                    value: props.modelValue,
                    onChange: (event: Event) => {
                        if (event.target instanceof HTMLSelectElement) {
                            emit('update:modelValue', event.target.value);
                            void nextTick(() => props.content?.onCloseAutoFocus(new Event('closeAutoFocus')));
                        }
                    },
                },
                props.items.map((item) => h('option', { value: item.value }, item.label)),
            ),
});

const activeCleanups = new Set<() => void>();
const updateOpen = vi.fn();

function mountPopup(options: { isExportingDocx?: boolean } = {}) {
    const languages = ref<IOcrLanguage[]>([
        { code: 'eng', script: 'latin', direction: 'ltr', modelState: 'installed' },
        { code: 'heb', script: 'hebrew', direction: 'rtl', modelState: 'installed' },
        { code: 'deu', script: 'latin', direction: 'ltr', modelState: 'missing' },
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

    const languageLoadState = ref<'idle' | 'loading' | 'ready' | 'error'>('ready');
    const error = ref<string | null>(null);
    const runOcr = vi.fn(async () => {});
    useOcrMock.mockReturnValue({
        availableLanguages: languages,
        languageLoadState,
        settings,
        activeRunSettings: ref<IOcrSettings | null>(null),
        lastCompletedRunSettings: ref<IOcrSettings | null>(null),
        progress,
        results,
        error,
        lastRunReport: ref<IOcrRunReport | null>(null),
        isExporting: ref(false),
        hasResults: computed(() => results.value.searchablePdfResult !== null),
        progressPercent: computed(() => 0),
        loadLanguages: vi.fn(async () => {}),
        runOcr,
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
                    documentTitle: 'focus-test.pdf',
                    currentPage: 1,
                    totalPages: 3,
                    workingCopyPath: workingCopyPath.value,
                    open: true,
                    isExportingDocx: options.isExportingDocx ?? false,
                    'onUpdate:open': updateOpen,
                }),
        }),
    );
    app.component('AppTranslation', AppTranslation);
    app.component('AppModal', ModalStub);
    app.component('AppButton', AppButton);
    app.component('AppIcon', SlotPassthroughStub);
    app.component('AppInput', AppInput);
    app.component('AppCheckbox', AppCheckbox);
    app.component('AppSelect', SelectStub);
    app.component('AppTooltip', SlotPassthroughStub);
    app.mount(host);

    const cleanup = () => {
        app.unmount();
        scope.stop();
        host.remove();
        activeCleanups.delete(cleanup);
    };
    activeCleanups.add(cleanup);

    const language = (code: string) => host.querySelector<HTMLElement>(`[data-language-code="${code}"]`)!;
    const checkbox = (code: string) => language(code).querySelector<HTMLButtonElement>('[role="checkbox"]')!;
    const button = (label: string) =>
        Array.from(host.querySelectorAll('button')).find(
            (node) => (node.getAttribute('aria-label') ?? node.textContent?.trim()) === label,
        )!;
    const select = (label: string) => host.querySelector<HTMLSelectElement>(`select[aria-label="${label}"]`)!;
    const change = async (label: string, value: string) => {
        const input = select(label);
        input.value = value;
        input.dispatchEvent(new Event('change'));
        await nextTick();
        await nextTick();
    };
    const openLanguages = async () => {
        host.querySelector<HTMLButtonElement>('.language-summary')!.click();
        await nextTick();
        return host.querySelector<HTMLInputElement>('.language-search input')!;
    };
    return {
        host,
        settings,
        progress,
        results,
        applyResult,
        languages,
        languageLoadState,
        runOcr,
        error,
        language,
        checkbox,
        button,
        select,
        change,
        openLanguages,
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
    it('keeps selection visible during search, groups availability once and restores focus on Done', async () => {
        const { host, settings, openLanguages, language, button } = mountPopup();
        const summary = host.querySelector<HTMLButtonElement>('.language-summary')!;
        expect(summary.textContent).toContain('English');
        expect(host.querySelector('.language-picker')).toBeNull();
        const search = await openLanguages();
        expect(document.activeElement).toBe(search);
        expect(host.querySelector('h2')?.textContent).toBe('Recognition languages');
        expect(host.textContent?.match(/Available to download/gu)).toHaveLength(1);
        expect(host.textContent?.match(/Installed/gu)).toHaveLength(1);
        expect(language('eng').querySelector('.language-remove')).toBeNull();
        expect(host.querySelector('[role="note"]')).toBeNull();
        search.value = 'de';
        search.dispatchEvent(new Event('input'));
        await nextTick();
        expect(language('eng').textContent).toContain('Primary');
        expect(language('deu').textContent).toContain('German');
        expect(language('heb')).toBeNull();
        search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await nextTick();
        await nextTick();
        expect(settings.value.selectedLanguages).toEqual(['eng']);
        expect(search.value).toBe('');
        expect(document.activeElement).toBe(search);
        expect(host.querySelector('.language-selection-count')?.textContent).toBe('2 of 4');
        expect(host.querySelector('[role="note"]')?.textContent).toContain('primary language');
        button('Make primary: German').click();
        await nextTick();
        await nextTick();
        expect(language('deu').dataset.primary).toBe('true');
        expect(document.activeElement).toBe(search);
        button('Done').click();
        await nextTick();
        expect(host.querySelector('h2')?.textContent).toBe('Recognize text');
        expect(document.activeElement).toBe(host.querySelector('.language-summary'));
        expect(document.activeElement?.textContent).toContain('German, English');
        expect(settings.value.selectedLanguages).toEqual(['deu', 'eng']);
        expect(host.querySelector('.ocr-download')?.textContent).toContain('1 language pack');
        expect(button('Download & start OCR').disabled).toBe(false);
    });

    it('keeps the list position on pointer selection and prevents adding a fifth language', async () => {
        const { host, settings, openLanguages, checkbox, button } = mountPopup();
        const search = await openLanguages();
        const list = host.querySelector<HTMLElement>('.language-available')!;
        list.scrollTop = 160;
        checkbox('heb').dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
        list.scrollTop = 130;
        await nextTick();
        await nextTick();
        expect(list.scrollTop).toBe(160);
        expect(document.activeElement).toBe(search);
        checkbox('grc').click();
        checkbox('rus').click();
        await nextTick();
        expect(host.querySelector('.language-selection-count')?.textContent).toBe('4 of 4');
        expect(checkbox('deu').disabled).toBe(true);
        expect(host.textContent).toContain('Remove a language to add another');
        button('Remove Hebrew').click();
        await nextTick();
        expect(checkbox('deu').disabled).toBe(false);
        expect(checkbox('heb').getAttribute('aria-checked')).toBe('false');
        button('Cancel').click();
        await nextTick();
        expect(settings.value.selectedLanguages).toEqual(['eng']);
        expect(document.activeElement).toBe(host.querySelector('.language-summary'));
    });

    it('clears a filter on Escape, then cancels the editor without closing the dialog', async () => {
        const { host, settings, openLanguages, checkbox } = mountPopup();
        const search = await openLanguages();
        checkbox('heb').click();
        await nextTick();
        search.value = 'zzzz';
        search.dispatchEvent(new Event('input'));
        await nextTick();
        expect(host.textContent).toContain('No matching languages');
        const escape = () => search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        expect(escape()).toBe(false);
        await nextTick();
        expect(search.value).toBe('');
        expect(checkbox('deu')).not.toBeNull();
        expect(escape()).toBe(false);
        await nextTick();
        expect(settings.value.selectedLanguages).toEqual(['eng']);
        expect(document.activeElement).toBe(host.querySelector('.language-summary'));
        expect(updateOpen).not.toHaveBeenCalled();
    });

    it('shows failed downloads on the affected language and keeps retry diagnostics visible', async () => {
        const { host, error, openLanguages, language, button, settings } = mountPopup();
        settings.value.selectedLanguages = ['deu'];
        error.value = 'Failed to download OCR language model "deu"';
        await nextTick();
        expect(host.querySelector('[role="alert"]')?.textContent).toContain(LOCALE_MESSAGES.en.ocr.languagePicker.retryDownload);
        expect(button('Copy logs')).toBeDefined();
        expect(button('Download & start OCR').disabled).toBe(false);
        await openLanguages();
        expect(language('deu').textContent).toContain('Download failed');
    });

    it('keeps a stale language inventory from starting OCR after a failed refresh', async () => {
        const { host, languageLoadState, button, runOcr } = mountPopup();
        languageLoadState.value = 'error';
        await nextTick();
        expect(host.querySelector('[role="alert"]')?.textContent).toContain(LOCALE_MESSAGES.en.ocr.languagePicker.inventoryUnavailable);
        expect(button('Start OCR').disabled).toBe(true);
        button('Start OCR').click();
        expect(runOcr).not.toHaveBeenCalled();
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

    it('keeps one footer from Configure through Running, Applying and Results', async () => {
        const { host, progress, results, applyResult } = mountPopup();
        const dialog = host.querySelector('[role="dialog"]')!;
        const footer = dialog.querySelector('.ocr-dialog-footer')!;
        expect(dialog.querySelectorAll('[role="combobox"]')).toHaveLength(2);
        expect(dialog.querySelector('.ocr-document')?.textContent).toBe('focus-test.pdf');
        expect(Array.from(footer.querySelectorAll('button'), (button) => button.textContent)).toEqual(['Cancel', 'Start OCR']);
        expect(footer.querySelectorAll('.app-button--solid')).toHaveLength(1);

        Array.from(footer.querySelectorAll('button'))
            .find((button) => button.textContent === 'Start OCR')!
            .click();
        progress.value.isRunning = true;
        await nextTick();
        expect(dialog.querySelector('[role="combobox"]')).toBeNull();
        expect(footer.querySelector('button')?.textContent).toBe('Cancel OCR');

        progress.value.isRunning = false;
        results.value.searchablePdfResult = {
            requestId: requireRequestId('ocr-layout'),
            pdfPath: requireDocumentRef('/tmp/ocr-layout-result.pdf'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('ocr-layout-source'),
            requiresCleanupAck: true,
        };
        await nextTick();
        expect(dialog.querySelector('[role="combobox"]')).toBeNull();
        expect(dialog.querySelector('.ocr-dialog-footer')).toBe(footer);
        expect(footer.querySelector('button')?.textContent).toBe('Hide');

        applyResult.resolve(true);
        await applyResult.promise;
        await nextTick();
        expect(dialog.querySelector('[role="combobox"]')).toBeNull();
        expect(dialog.querySelector('.ocr-results-panel')).not.toBeNull();
    });

    it('exposes all policies and explains the active policy before a run', async () => {
        const { host, settings, select, change } = mountPopup();
        expect(Array.from(host.querySelectorAll('.ocr-setting-row label, .ocr-link strong'), (node) => node.textContent)).toEqual([
            'Pages',
            'Languages',
            'Existing text',
            'Options',
        ]);
        expect(select('Pages').selectedOptions[0]?.textContent).toBe('All 3 pages');
        const policy = select('Existing text');
        expect(Array.from(policy.options, (item) => item.textContent)).toEqual([
            'Replace existing OCR',
            'Replace only EVB OCR',
            'Fill missing text',
        ]);
        for (const value of ['replace-all', 'replace-evb', 'missing-only'] as const) {
            await change('Existing text', value);
            expect(settings.value.supersessionPolicy).toBe(value);
            expect(document.getElementById(policy.getAttribute('aria-describedby')!)?.textContent).toBe(
                LOCALE_MESSAGES.en.ocr.supersession.help[value],
            );
        }
    });

    it('focuses the custom range, blocks every invalid part, and re-enables a valid selection', async () => {
        const { host, button, settings, change } = mountPopup();
        await change('Pages', 'custom');
        const range = host.querySelector<HTMLInputElement>('input[aria-label="Custom range"]')!;
        expect(document.activeElement).toBe(range);
        expect(button('Start OCR').disabled).toBe(true);
        range.value = '1, 2-4';
        range.dispatchEvent(new Event('input'));
        await nextTick();
        expect(range.getAttribute('aria-invalid')).toBe('true');
        expect(document.getElementById(range.getAttribute('aria-describedby')!)?.textContent).toContain('1–3');
        expect(button('Start OCR').disabled).toBe(true);
        range.value = '1–2, 3';
        range.dispatchEvent(new Event('input'));
        await nextTick();
        expect(settings.value.customRange).toBe('1-2, 3');
        expect(range.hasAttribute('aria-invalid')).toBe(false);
        expect(button('Start OCR').disabled).toBe(false);
        await change('Pages', 'current');
        expect(host.querySelector('.custom-input')).toBeNull();
        expect(settings.value.pageRange).toBe('current');
    });

    it('stages profile defaults and layout, then restores options focus after Done or Escape', async () => {
        const { host, button, settings, select, change } = mountPopup();
        const open = async () => {
            host.querySelector<HTMLButtonElement>('.recognition-toggle')!.click();
            await nextTick();
            expect(document.activeElement).toBe(select('Mode'));
            expect(host.querySelector('h2')?.textContent).toBe('Recognition options');
        };
        await open();
        expect(Array.from(select('Mode').options, (item) => item.textContent)).toEqual(
            Object.values(LOCALE_MESSAGES.en.ocr.qualityProfile.options),
        );
        await change('Mode', 'poor-scan');
        expect(select('Preprocessing').value).toBe('clean');
        expect(host.textContent).toContain(LOCALE_MESSAGES.en.ocr.qualityProfile.help['poor-scan']);
        await change('Text layout', '6');
        expect(settings.value.qualityProfile).toBe('balanced');
        button('Done').click();
        await nextTick();
        expect(settings.value).toMatchObject({ qualityProfile: 'poor-scan', preprocessingMode: 'clean', pageSegmentationMode: 6 });
        expect(document.activeElement?.textContent).toContain('Poor scan · Clean scan · Single block');
        await open();
        button('Use defaults').click();
        await nextTick();
        expect(select('Mode').value).toBe('balanced');
        expect(select('Preprocessing').value).toBe('off');
        select('Mode').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await nextTick();
        expect(settings.value.qualityProfile).toBe('poor-scan');
        expect(document.activeElement).toBe(host.querySelector('.recognition-toggle'));
        await open();
        button('Use defaults').click();
        button('Done').click();
        await nextTick();
        expect(settings.value).toMatchObject({ qualityProfile: 'balanced', preprocessingMode: 'off', pageSegmentationMode: null });
        expect(document.activeElement?.textContent).toContain('Balanced');
        expect(document.activeElement?.textContent).not.toContain('Off');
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
