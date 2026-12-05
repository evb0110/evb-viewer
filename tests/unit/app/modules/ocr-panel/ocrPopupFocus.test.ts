// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import {requireDocumentRef} from '@contracts/documentRef';
import type {IOcrLanguage} from '@contracts/shared';
import {LOCALE_MESSAGES} from '@i18n-app';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {computed, createApp, defineComponent, effectScope, h, nextTick, ref, type EffectScope} from 'vue';
import type {IOcrResults, IOcrRunReport, IOcrSettings, IOcrUiProgress} from '@app/utils/ocr/ocrTypes';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';

const useOcrMock = vi.hoisted(() => vi.fn());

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

vi.mock('@app/composables/useOcr', () => ({useOcr: useOcrMock}));
vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        locale: ref('en'),
        t: resolveEnglishMessage,
    }),
}));
vi.mock('@vueuse/core', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@vueuse/core')>()),
    useClipboard: () => ({copy: vi.fn(async () => {})}),
    useTimeoutFn: () => ({
        start: vi.fn(),
        stop: vi.fn(),
    }),
}));
const platformApi = createElectronPlatformApiFixture();
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => platformApi,
    requestBrowserToolPanelPrewarm: vi.fn(),
}));

const {useOcrPopupPresenter} = await import('@app/modules/ocr-panel/runtime/useOcrPopupPresenter');
const {default: OcrPopup} = await import('@app/modules/ocr-panel/components/OcrPopup.vue');

const ModalStub = defineComponent({
    props: {open: {type: Boolean, default: false}},
    setup:
        (props, {slots}) =>
        () =>
            props.open ? h('div', {role: 'dialog'}, [slots.description?.(), slots.default?.(), slots.body?.(), slots.footer?.()]) : null,
});

const SlotPassthroughStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, {slots}) =>
        () =>
            h('div', [slots.legend?.(), slots.label?.(), slots.default?.({open: false}), slots.content?.()]),
});

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {label: {type: String, default: ''}, disabled: {type: Boolean, default: false}},
    setup:
        (props, {attrs, slots}) =>
        () =>
            h('button', {...attrs, type: 'button', disabled: props.disabled}, slots.default?.() ?? props.label),
});

const activeCleanups = new Set<() => void>();

function mountPopup() {
    const languages = ref<IOcrLanguage[]>([
        {code: 'eng', script: 'latin', direction: 'ltr', modelState: 'installed'},
        {code: 'heb', script: 'hebrew', direction: 'rtl', modelState: 'installed'},
        {code: 'grc', script: 'greek', direction: 'ltr', modelState: 'missing'},
        {code: 'rus', script: 'cyrillic', direction: 'ltr', modelState: 'installed'},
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
        cancelOcr: vi.fn(async () => ({canceled: true})),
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
            applyResult: vi.fn(async () => true),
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
                    hideTrigger: true,
                }),
        }),
    );
    app.component('UModal', ModalStub);
    app.component('UButton', ButtonStub);
    app.component('UIcon', SlotPassthroughStub);
    app.component('URadioGroup', SlotPassthroughStub);
    app.component('UInput', SlotPassthroughStub);
    app.component('UCollapsible', SlotPassthroughStub);
    app.component('UCheckbox', SlotPassthroughStub);
    app.component('UFormField', SlotPassthroughStub);
    app.component('USelect', SlotPassthroughStub);
    app.component('AppTooltip', SlotPassthroughStub);
    app.component('AppProgressBar', SlotPassthroughStub);
    app.component('AppSearchInput', SlotPassthroughStub);
    app.component('OcrSettingHelpTooltip', SlotPassthroughStub);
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
        chipToggle,
        promoteButton,
    };
}

afterEach(() => {
    for (const cleanup of [...activeCleanups]) {
        cleanup();
    }
    vi.clearAllMocks();
});

describe('OcrPopup language picker keyboard focus and accessible controls', () => {
    it('restores focus to the affected language checkbox after toggling and after clicking Make primary', async () => {
        const {chipToggle, promoteButton, settings} = mountPopup();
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

    it('marks the final remaining selected chip aria-disabled and ignores unchecking it', async () => {
        const {chipToggle, settings} = mountPopup();
        await nextTick();

        const englishToggle = chipToggle('eng')!;
        expect(englishToggle.getAttribute('aria-checked')).toBe('true');
        expect(englishToggle.getAttribute('aria-disabled')).toBe('true');

        englishToggle.click();
        await nextTick();

        expect(settings.value.selectedLanguages).toEqual(['eng']);
        expect(chipToggle('eng')!.getAttribute('aria-checked')).toBe('true');
    });
});
