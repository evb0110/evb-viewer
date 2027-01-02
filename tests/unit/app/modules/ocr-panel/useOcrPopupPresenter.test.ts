import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import type { TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IOcrCancelResult } from '@contracts/electronApiOcr';
import type { IOcrLanguage } from '@contracts/shared';
import { requireRequestId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, nextTick, ref, type EffectScope } from 'vue';
import type { IOcrResults, IOcrRunReport, IOcrSettings, IOcrUiProgress } from '@app/utils/ocr/ocrTypes';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { cast } from '@tests/helpers/cast';
import type { TTranslateFn } from '@i18n-app';

const useOcrMock = vi.hoisted(() => vi.fn());
const copyClipboardTextMock = vi.hoisted(() => vi.fn());
const getDebugLogsMock = vi.hoisted(() => vi.fn());
const browserLoggerWarnMock = vi.hoisted(() => vi.fn());
const toastAddMock = vi.hoisted(() => vi.fn());
vi.stubGlobal('useToast', () => ({ add: toastAddMock }));
const timeoutStartMock = vi.hoisted(() => vi.fn());
const timeoutStopMock = vi.hoisted(() => vi.fn());
const translateMock = vi.hoisted(() => (key: string, params?: Record<string, unknown>) => {
    if (params === undefined) {
        return key;
    }
    return `${key}:${JSON.stringify(params)}`;
});

vi.mock('@app/composables/useOcr', () => ({ useOcr: useOcrMock }));
vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        locale: ref('en'),
        t: translateMock,
    }),
}));
vi.mock('@vueuse/core', () => ({
    useClipboard: () => ({ copy: copyClipboardTextMock }),
    useTimeoutFn: () => ({
        start: timeoutStartMock,
        stop: timeoutStopMock,
    }),
}));
const platformApi = createPlatformApiFixture({ overrides: { settings: { getDebugLogs: getDebugLogsMock } } });
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => platformApi,
}));
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: { warn: browserLoggerWarnMock } }));

const { useOcrPopupPresenter } = await import('@app/modules/ocr-panel/runtime/useOcrPopupPresenter');
const { describeOcrActivity } = await import('@app/modules/workspace-shell/documentActivity');

function createSettings(): IOcrSettings {
    return {
        pageRange: 'current',
        customRange: '',
        selectedLanguages: ['eng'],
        qualityProfile: 'balanced',
        preprocessingMode: 'off',
        pageSegmentationMode: null,
        supersessionPolicy: 'missing-only',
    };
}

function createProgress(): IOcrUiProgress {
    return {
        isRunning: false,
        phase: 'preparing',
        currentPage: 0,
        totalPages: 0,
        processedCount: 0,
        phaseProgress: null,
    };
}

function createResults(): IOcrResults {
    return {
        pages: new Map(),
        languages: [],
        completedAt: null,
        searchablePdfResult: null,
    };
}

function createLanguages(): IOcrLanguage[] {
    return [
        {
            code: 'eng',
            script: 'latin',
            direction: 'ltr',
        },
        {
            code: 'rus',
            script: 'cyrillic',
            direction: 'ltr',
        },
        {
            code: 'ell',
            script: 'greek',
            direction: 'ltr',
        },
        {
            code: 'ara',
            script: 'arabic',
            direction: 'rtl',
        },
        {
            code: 'heb',
            script: 'hebrew',
            direction: 'rtl',
        },
    ];
}

function createOcrMock() {
    const settings = ref(createSettings());
    const activeRunSettings = ref<IOcrSettings | null>(null);
    const lastCompletedRunSettings = ref<IOcrSettings | null>(null);
    const progress = ref(createProgress());
    const results = ref(createResults());
    const error = ref<string | null>(null);
    const lastRunReport = ref<IOcrRunReport | null>(null);
    const languages = ref(createLanguages());
    const clearResults = vi.fn(() => {
        results.value = createResults();
    });
    const clearRunSettingsHistory = vi.fn(() => {
        activeRunSettings.value = null;
        lastCompletedRunSettings.value = null;
    });
    const clearLastRunReport = vi.fn(() => {
        lastRunReport.value = null;
    });

    const cancelOcr = vi.fn<() => Promise<IOcrCancelResult>>(async () => ({ canceled: true }));
    return {
        availableLanguages: languages,
        languageLoadState: ref<'idle' | 'loading' | 'ready' | 'error'>('ready'),
        settings,
        activeRunSettings,
        lastCompletedRunSettings,
        progress,
        results,
        error,
        lastRunReport,
        hasResults: computed(() => results.value.searchablePdfResult !== null),
        progressPercent: computed(() => 0),
        loadLanguages: vi.fn(async () => {}),
        runOcr: vi.fn(async () => {}),
        cancelOcr,
        clearResults,
        clearLastRunReport,
        clearRunSettingsHistory,
    };
}

type TOcrMock = ReturnType<typeof createOcrMock>;

function setSearchableResult(ocr: TOcrMock, requestId: string, pdfPath: string) {
    ocr.results.value = {
        pages: new Map(),
        languages: [...ocr.settings.value.selectedLanguages],
        completedAt: requireEpochMs(1),
        searchablePdfResult: {
            requestId: requireRequestId(requestId),
            pdfPath: requireDocumentRef(pdfPath),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('source-revision-token'),
            requiresCleanupAck: true,
        },
    };
}

function createPresenterHarness(ocr: TOcrMock = createOcrMock()) {
    useOcrMock.mockReturnValue(ocr);

    const currentPage = ref(3);
    const totalPages = ref(12);
    const workingCopyPath = ref<TDocumentRef | null>(requireDocumentRef('/tmp/source.pdf'));
    let finishApply: (applied: boolean) => void = () => {};
    const onOcrComplete = vi.fn(
        () =>
            new Promise<boolean>((resolve) => {
                finishApply = resolve;
            }),
    );
    const busy = ref(false);

    const scope = effectScope();
    const presenter = scope.run(() =>
        useOcrPopupPresenter({
            context: {
                currentPage,
                totalPages,
                workingCopyPath,
                busy,
            },
            applyResult: onOcrComplete,
        }),
    );

    if (!presenter) {
        throw new Error('Failed to create OCR popup presenter');
    }
    // What one view's popup adds to the document's run.
    const disabled = ref(false);
    const externalError = ref<string | null | undefined>(null);
    const isOpen = ref(false);
    const view = scope.run(() =>
        presenter.createViewState({
            disabled,
            externalError,
            open: isOpen,
            setOpen: (value) => {
                isOpen.value = value;
            },
        }),
    );

    if (!view) {
        throw new Error('Failed to create OCR view state');
    }

    return {
        scope,
        documentPresenter: presenter,
        presenter: {
            ...presenter,
            ...view,
        },
        ocr,
        currentPage,
        totalPages,
        workingCopyPath,
        isOpen,
        disabled,
        externalError,
        busy,
        events: { onOcrComplete },
        completeApply: async (applied = true) => {
            finishApply(applied);
            await Promise.resolve();
            await nextTick();
        },
    };
}

function stopHarness(scope: EffectScope) {
    scope.stop();
}

describe('useOcrPopupPresenter', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        copyClipboardTextMock.mockResolvedValue(undefined);
        getDebugLogsMock.mockResolvedValue([
            {
                source: 'ocr',
                message: 'trace line',
                timestamp: '2026-06-28T00:00:00.000Z',
            },
        ]);
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('counts an already open view until it unmounts, independently of other views', async () => {
        const { scope, documentPresenter, isOpen } = createPresenterHarness();
        const second = effectScope();
        try {
            expect(documentPresenter.isDialogPresented.value).toBe(false);
            second.run(() =>
                documentPresenter.createViewState({
                    disabled: false,
                    externalError: null,
                    open: true,
                    setOpen: () => {},
                }),
            );
            expect(documentPresenter.isDialogPresented.value).toBe(true);
            isOpen.value = true;
            await nextTick();
            second.stop();
            expect(documentPresenter.isDialogPresented.value).toBe(true);
            isOpen.value = false;
            await nextTick();
            expect(documentPresenter.isDialogPresented.value).toBe(false);
        } finally {
            second.stop();
            scope.stop();
        }
    });

    it('keeps a usable 5th draft language when an earlier entry is unavailable once inventory loads', async () => {
        const ocr = createOcrMock();
        ocr.availableLanguages.value = [];
        ocr.languageLoadState.value = 'loading';
        // `fra` is a valid registry code but unavailable in this inventory; `eng` is the 5th valid entry.
        ocr.settings.value = {
            ...ocr.settings.value,
            selectedLanguages: ['fra', 'rus', 'ell', 'heb', 'eng'],
        };
        const harness = createPresenterHarness(ocr);

        try {
            await nextTick();
            // Do not truncate before inventory arrives.
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['fra', 'rus', 'ell', 'heb', 'eng']);

            // Once inventory arrives without `fra`, filter unavailable codes first, then cap at 4 so `eng` survives.
            ocr.availableLanguages.value = createLanguages();
            ocr.languageLoadState.value = 'ready';
            await nextTick();

            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['rus', 'ell', 'heb', 'eng']);
            expect(harness.presenter.selectedLanguagesModel.value).toEqual(['rus', 'ell', 'heb', 'eng']);
            expect(harness.presenter.canRunOcr.value).toBe(true);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('falls back to English (or the first available language) when all draft languages are corrupt or unavailable', async () => {
        const ocr = createOcrMock();
        ocr.settings.value = {
            ...ocr.settings.value,
            selectedLanguages: ['hebx', 'fra'],
        };
        const harness = createPresenterHarness(ocr);

        try {
            await nextTick();
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng']);
            expect(harness.presenter.selectedLanguagesModel.value).toEqual(['eng']);
            expect(harness.presenter.canRunOcr.value).toBe(true);

            // When English is absent from inventory, fall back to the first available language.
            ocr.availableLanguages.value = createLanguages().filter((language) => language.code !== 'eng');
            harness.ocr.settings.value = {
                ...harness.ocr.settings.value,
                selectedLanguages: ['not-a-language'],
            };
            await nextTick();

            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['rus']);
            expect(harness.presenter.selectedLanguagesModel.value).toEqual(['rus']);
            expect(harness.presenter.canRunOcr.value).toBe(true);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('labels a run as downloading when a selected model or the early-print models a Latin-only run reads are missing', async () => {
        const ocr = createOcrMock();
        ocr.availableLanguages.value = createLanguages().map((language) => ({
            ...language,
            modelState: 'installed' as const,
            ...(language.script === 'latin' ? { earlyPrintModelState: 'missing' as const } : {}),
        }));
        const harness = createPresenterHarness(ocr);

        try {
            // English is installed, but an English-only run also fetches ita_old and fra.
            expect(harness.presenter.selectedLanguagesModel.value).toEqual(['eng']);
            expect(harness.presenter.hasSelectedLanguageDownload.value).toBe(true);

            // A mixed-script run reads no early-print models, so nothing downloads.
            harness.presenter.toggleLanguageSelection('rus');
            expect(harness.presenter.hasSelectedLanguageDownload.value).toBe(false);

            harness.presenter.toggleLanguageSelection('rus');
            ocr.availableLanguages.value = ocr.availableLanguages.value.map((language) =>
                language.code === 'eng' ? { ...language, earlyPrintModelState: 'installed' as const } : language,
            );
            expect(harness.presenter.hasSelectedLanguageDownload.value).toBe(false);

            ocr.availableLanguages.value = ocr.availableLanguages.value.map((language) =>
                language.code === 'eng' ? { ...language, modelState: 'missing' as const } : language,
            );
            expect(harness.presenter.hasSelectedLanguageDownload.value).toBe(true);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('caps multi-select at 4 languages, badges index 0 as Primary, promotes secondary languages, guards final language removal, and shows the note iff >1 selected', async () => {
        const harness = createPresenterHarness();

        try {
            expect(harness.presenter.selectedLanguagesModel.value).toEqual(['eng']);
            expect(harness.presenter.hasMultipleSelectedLanguages.value).toBe(false);
            expect(harness.presenter.languagePickerItems.value.find((item) => item.value === 'eng')?.isPrimary).toBe(true);
            expect(harness.presenter.languagePickerItems.value.find((item) => item.value === 'eng')?.isLastSelected).toBe(true);

            // Clicking the final remaining selected language keeps it selected (never produces []).
            harness.presenter.toggleLanguageSelection('eng');
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng']);
            expect(harness.presenter.selectedLanguagesModel.value).toEqual(['eng']);

            harness.presenter.toggleLanguageSelection('rus');
            harness.presenter.toggleLanguageSelection('ell');
            harness.presenter.toggleLanguageSelection('heb');
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng', 'rus', 'ell', 'heb']);
            expect(harness.presenter.hasMultipleSelectedLanguages.value).toBe(true);
            expect(harness.presenter.languagePickerItems.value.find((item) => item.value === 'eng')?.isLastSelected).toBe(false);

            // Attempting to select a 5th language is ignored while unselected languages are marked disabled.
            expect(harness.presenter.languagePickerItems.value.find((item) => item.value === 'ara')?.isDisabled).toBe(true);
            harness.presenter.toggleLanguageSelection('ara');
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng', 'rus', 'ell', 'heb']);

            // One-click promote moves a secondary language to index 0 and preserves the remaining order.
            harness.presenter.promotePrimaryLanguage('ell');
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['ell', 'eng', 'rus', 'heb']);
            const selectedItems = harness.presenter.languagePickerItems.value.filter((item) => item.group === 'selected');
            expect(selectedItems.map((item) => [item.value, item.isPrimary])).toEqual([
                ['ell', true],
                ['eng', false],
                ['rus', false],
                ['heb', false],
            ]);

            // Unchecking works cleanly even at the 4-language cap, and the multi-language note hides once back to 1.
            harness.presenter.toggleLanguageSelection('ell');
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng', 'rus', 'heb']);
            expect(harness.presenter.languagePickerItems.value.find((item) => item.value === 'ara')?.isDisabled).toBe(false);
            harness.presenter.toggleLanguageSelection('rus');
            harness.presenter.toggleLanguageSelection('heb');
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng']);
            expect(harness.presenter.hasMultipleSelectedLanguages.value).toBe(false);
            expect(harness.presenter.languagePickerItems.value.find((item) => item.value === 'eng')?.isLastSelected).toBe(true);

            // Attempting to uncheck the final remaining language again still keeps it selected.
            harness.presenter.toggleLanguageSelection('eng');
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng']);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('clears source tracking when canceled before completion so late results are not applied', async () => {
        const harness = createPresenterHarness();

        try {
            harness.presenter.handleRunOcr();
            harness.presenter.handleCancel();
            setSearchableResult(harness.ocr, 'req-canceled', '/tmp/canceled.pdf');
            await nextTick();

            expect(harness.ocr.runOcr).toHaveBeenCalledWith(3, 12, '/tmp/source.pdf');
            expect(harness.ocr.cancelOcr).toHaveBeenCalledTimes(1);
            expect(harness.events.onOcrComplete).not.toHaveBeenCalled();

            harness.isOpen.value = true;
            await nextTick();
            harness.isOpen.value = false;
            await nextTick();
            expect(harness.ocr.clearResults).toHaveBeenCalled();
            expect(harness.ocr.clearRunSettingsHistory).toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('keeps source tracking when cancellation is unconfirmed so a late result is applied', async () => {
        const harness = createPresenterHarness();
        harness.ocr.cancelOcr.mockResolvedValueOnce({
            canceled: false,
            reason: 'failed',
            error: 'cancel transport down',
        });

        try {
            harness.presenter.handleRunOcr();
            await harness.presenter.handleCancel();
            setSearchableResult(harness.ocr, 'req-late-success', '/tmp/late-success.pdf');
            await nextTick();

            expect(harness.events.onOcrComplete).toHaveBeenCalledWith(
                expect.objectContaining({
                    requestId: 'req-late-success',
                    pdfPath: '/tmp/late-success.pdf',
                    sourceWorkingCopyPath: '/tmp/source.pdf',
                    sourcePageToRestore: 3,
                }),
            );
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('keeps source tracking when cancel is stopping so finished pages are applied', async () => {
        const harness = createPresenterHarness();
        harness.ocr.cancelOcr.mockResolvedValueOnce({ canceled: true, stopping: true });

        try {
            harness.presenter.handleRunOcr();
            await harness.presenter.handleCancel();
            setSearchableResult(harness.ocr, 'req-stopped', '/tmp/stopped.pdf');
            await nextTick();

            expect(harness.events.onOcrComplete).toHaveBeenCalledWith(
                expect.objectContaining({
                    requestId: 'req-stopped',
                    pdfPath: '/tmp/stopped.pdf',
                    sourceWorkingCopyPath: '/tmp/source.pdf',
                    sourcePageToRestore: 3,
                }),
            );
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('cancels and clears on source changes, then preserves applied results across document reload', async () => {
        const harness = createPresenterHarness();

        try {
            harness.presenter.handleRunOcr();
            harness.ocr.progress.value = {
                ...harness.ocr.progress.value,
                isRunning: true,
            };
            await nextTick();

            harness.workingCopyPath.value = requireDocumentRef('/tmp/other.pdf');
            await nextTick();
            setSearchableResult(harness.ocr, 'req-stale', '/tmp/stale.pdf');
            await nextTick();

            expect(harness.ocr.cancelOcr).toHaveBeenCalledTimes(1);
            expect(harness.ocr.clearResults).toHaveBeenCalledTimes(1);
            expect(harness.events.onOcrComplete).not.toHaveBeenCalled();

            harness.ocr.progress.value = {
                ...harness.ocr.progress.value,
                isRunning: false,
            };
            harness.currentPage.value = 7;
            harness.presenter.handleRunOcr();
            setSearchableResult(harness.ocr, 'req-applied', '/tmp/applied.pdf');
            await nextTick();
            expect(harness.events.onOcrComplete).toHaveBeenCalledTimes(1);

            await harness.completeApply();

            expect(harness.presenter.viewState.value).toBe('results');
            expect(harness.ocr.clearResults).toHaveBeenCalledTimes(1);
            expect(harness.ocr.clearRunSettingsHistory).toHaveBeenCalledTimes(1);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('switches existing-text policy from the dialog choices', async () => {
        const harness = createPresenterHarness();

        try {
            harness.presenter.supersessionPolicyModel.value = 'replace-all';
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-all');
            expect(harness.presenter.supersessionPolicyModel.value).toBe('replace-all');
            expect(harness.presenter.canRunOcr.value).toBe(true);

            harness.presenter.supersessionPolicyModel.value = 'replace-evb';
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-evb');
            expect(harness.presenter.supersessionPolicyModel.value).toBe('replace-evb');

            harness.presenter.supersessionPolicyModel.value = 'replace-all';
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-all');

            harness.isOpen.value = true;
            await nextTick();
            harness.isOpen.value = false;
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-all');
            expect(harness.presenter.canRunOcr.value).toBe(true);

            harness.presenter.supersessionPolicyModel.value = 'missing-only';
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('missing-only');
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    // #969: a view closes its dialog while a seeded running OCR state settles; the run's results and settings stay.
    it('keeps a view-closed dialog closed while seeded OCR results and settings settle', async () => {
        const harness = createPresenterHarness();

        try {
            harness.isOpen.value = true;
            await nextTick();
            harness.presenter.handleRunOcr();
            harness.ocr.progress.value = {
                ...harness.ocr.progress.value,
                isRunning: true,
            };
            const runSettings = harness.ocr.settings.value;
            harness.ocr.activeRunSettings.value = runSettings;
            harness.ocr.lastCompletedRunSettings.value = runSettings;
            setSearchableResult(harness.ocr, 'req-shared', '/tmp/shared-result.pdf');
            const sharedResults = harness.ocr.results.value;
            await nextTick();

            harness.isOpen.value = false;
            await nextTick();
            await nextTick();
            expect(harness.isOpen.value).toBe(false);
            expect(harness.ocr.results.value).toBe(sharedResults);
            expect(harness.ocr.activeRunSettings.value).toBe(runSettings);
            expect(harness.ocr.lastCompletedRunSettings.value).toBe(runSettings);

            harness.ocr.progress.value = {
                ...harness.ocr.progress.value,
                isRunning: false,
            };
            await nextTick();
            await nextTick();
            expect(harness.isOpen.value).toBe(false);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('stays active from recognition through applying, and a dialog closed while it applies keeps the results', async () => {
        const harness = createPresenterHarness();
        const recognized = Promise.withResolvers<undefined>();
        harness.ocr.runOcr.mockImplementation(async () => {
            harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: true };
            await recognized.promise;
            setSearchableResult(harness.ocr, 'req-applying', '/tmp/applying.pdf');
            // useOcr ends its run before the searchable PDF is applied.
            harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: false };
        });

        try {
            expect(harness.documentPresenter.isActive.value).toBe(false);
            harness.isOpen.value = true;
            await nextTick();
            harness.presenter.handleRunOcr();
            expect(harness.documentPresenter.isActive.value).toBe(true);
            expect(harness.presenter.viewState.value).toBe('running');

            recognized.resolve(undefined);
            await vi.waitFor(() => {
                expect(harness.events.onOcrComplete).toHaveBeenCalled();
            });
            await nextTick();
            expect(harness.ocr.progress.value.isRunning).toBe(false);
            expect(harness.presenter.viewState.value).toBe('applying');
            expect(harness.documentPresenter.isActive.value).toBe(true);

            // Closing the dialog while the result applies dismisses nothing.
            harness.isOpen.value = false;
            await nextTick();
            expect(harness.ocr.clearResults).not.toHaveBeenCalled();
            expect(harness.ocr.clearRunSettingsHistory).not.toHaveBeenCalled();
            expect(harness.presenter.viewState.value).toBe('applying');

            await harness.completeApply();
            expect(harness.documentPresenter.isActive.value).toBe(false);
            harness.isOpen.value = true;
            await nextTick();
            expect(harness.presenter.viewState.value).toBe('configure');
            expect(harness.ocr.results.value.searchablePdfResult?.requestId).toBe('req-applying');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('keeps applying active when an unrelated language-loading error arrives before applyResult settles', async () => {
        const harness = createPresenterHarness();
        harness.ocr.loadLanguages.mockImplementation(async () => {
            harness.ocr.error.value = 'errors.ocr.loadLanguages';
        });

        try {
            harness.presenter.handleRunOcr();
            setSearchableResult(harness.ocr, 'req-applying-lang-error', '/tmp/applying-lang-error.pdf');
            await vi.waitFor(() => {
                expect(harness.events.onOcrComplete).toHaveBeenCalledTimes(1);
            });
            await nextTick();
            expect(harness.documentPresenter.isActive.value).toBe(true);
            expect(harness.presenter.viewState.value).toBe('applying');

            // Reopening the dialog triggers loadLanguages(), which sets error.value while applyResult is still pending.
            harness.isOpen.value = true;
            await nextTick();
            await nextTick();
            expect(harness.ocr.error.value).toBe('errors.ocr.loadLanguages');
            expect(harness.documentPresenter.isActive.value).toBe(true);
            expect(harness.presenter.viewState.value).toBe('applying');

            await harness.completeApply();
            expect(harness.documentPresenter.isActive.value).toBe(false);
            expect(harness.presenter.viewState.value).toBe('results');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('hides with the dialog while it runs or applies, keeping a chip row that reopens it, and closing over results dismisses', async () => {
        const harness = createPresenterHarness();
        const recognized = Promise.withResolvers<undefined>();
        harness.ocr.runOcr.mockImplementation(async () => {
            harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: true, phase: 'processing', totalPages: 12 };
            await recognized.promise;
            setSearchableResult(harness.ocr, 'req-hidden', '/tmp/hidden.pdf');
            harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: false };
        });
        const activity = () => describeOcrActivity(harness.documentPresenter, cast<TTranslateFn>(translateMock));
        const view = { openDropdown: vi.fn((_dropdown: 'ocr') => {}) };

        try {
            expect(activity()).toBeNull();
            harness.isOpen.value = true;
            await nextTick();
            harness.presenter.handleRunOcr();
            // An admitted UI Start immediately hides the dialog into the chip.
            expect(harness.isOpen.value).toBe(false);
            harness.ocr.progress.value = { ...harness.ocr.progress.value, processedCount: 5 };
            await nextTick();
            expect(harness.ocr.cancelOcr).not.toHaveBeenCalled();
            expect(harness.ocr.clearRunSettingsHistory).not.toHaveBeenCalled();
            expect(harness.presenter.viewState.value).toBe('running');
            expect(activity()).toMatchObject({
                id: 'ocr',
                kind: 'ocr',
                label: 'ocr.button',
                detail: 'activity.count:{"completed":5,"total":12}',
                surface: 'chip',
                immediate: true,
            });

            // Details reopens this view's dialog at the live progress.
            expect(activity()).toHaveProperty('cancel', expect.any(Function));
            activity()!.open!(view);
            expect(view.openDropdown).toHaveBeenCalledWith('ocr');

            recognized.resolve(undefined);
            await vi.waitFor(() => {
                expect(harness.events.onOcrComplete).toHaveBeenCalled();
            });
            await nextTick();
            expect(harness.presenter.viewState.value).toBe('applying');
            expect(activity()).toMatchObject({ detail: 'ocr.progressStage.applying', percent: null, open: expect.any(Function) });
            expect(activity()).not.toHaveProperty('cancel');

            // Clean hidden completion suppresses the Results view so reopening Aa goes to Configure.
            await harness.completeApply();
            expect(activity()).toBeNull();
            expect(harness.ocr.hasResults.value).toBe(true);
            harness.isOpen.value = true;
            await nextTick();
            expect(harness.presenter.viewState.value).toBe('configure');

            // Closing the dialog clears completed results as before.
            harness.isOpen.value = false;
            await nextTick();
            expect(harness.ocr.clearResults).toHaveBeenCalled();
            expect(harness.presenter.viewState.value).toBe('configure');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('surfaces hidden OCR failures and partial warnings via a dismissible settled row, without firing on offline language-load errors', async () => {
        toastAddMock.mockReset();
        const harness = createPresenterHarness();
        const activity = () => describeOcrActivity(harness.documentPresenter, cast<TTranslateFn>(translateMock));

        try {
            // Opening offline sets error.value without running OCR: must never produce a settled warning chip.
            harness.ocr.loadLanguages.mockImplementationOnce(async () => {
                harness.ocr.error.value = 'errors.ocr.loadLanguages';
            });
            harness.isOpen.value = true;
            await nextTick();
            await nextTick();
            harness.isOpen.value = false;
            await nextTick();
            expect(activity()).toBeNull();

            // Inline validation failure leaves the dialog open (progress.isRunning stays false).
            harness.ocr.error.value = null;
            harness.ocr.runOcr.mockImplementationOnce(async () => {
                harness.ocr.error.value = 'errors.ocr.noValidPages';
            });
            harness.isOpen.value = true;
            await nextTick();
            harness.presenter.handleRunOcr();
            expect(harness.isOpen.value).toBe(true);
            expect(activity()).toBeNull();

            // Admitted run that ends with a blank-scan diagnostic while hidden shows a settled warning row synchronously
            // before runOcr's trailing loadLanguages() resolves (preventing background host eviction).
            const failedRun = Promise.withResolvers<undefined>();
            const trailingReload = Promise.withResolvers<undefined>();
            harness.ocr.runOcr.mockImplementationOnce(async () => {
                harness.ocr.error.value = null;
                harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: true, phase: 'processing', totalPages: 1 };
                await failedRun.promise;
                harness.ocr.error.value = 'Page 1: no text was recognized; the page was left unchanged.';
                harness.ocr.lastRunReport.value = {
                    requestId: requireRequestId('req-blank'),
                    success: false,
                    outcome: null,
                    errorCode: null,
                    processedCount: 1,
                    totalPages: 1,
                    errors: [],
                    diagnostics: [],
                    omittedCount: 0,
                };
                harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: false };
                await trailingReload.promise;
            });
            harness.presenter.handleRunOcr();
            expect(harness.isOpen.value).toBe(false);
            failedRun.resolve(undefined);
            await nextTick();
            expect(activity()).toMatchObject({
                id: 'ocr',
                settled: 'warning',
                detail: 'Page 1: no text was recognized; the page was left unchanged.',
            });
            trailingReload.resolve(undefined);
            expect(toastAddMock).toHaveBeenCalledWith(
                expect.objectContaining({
                    color: 'warning',
                    description: 'Page 1: no text was recognized; the page was left unchanged.',
                }),
            );

            // Dismissing a settled warning clears both the row and the stored error.
            const secondFailedRun = Promise.withResolvers<undefined>();
            harness.ocr.runOcr.mockImplementationOnce(async () => {
                harness.ocr.error.value = null;
                harness.ocr.results.value = { ...harness.ocr.results.value, searchablePdfResult: null };
                harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: true, phase: 'processing', totalPages: 1 };
                await secondFailedRun.promise;
                harness.ocr.error.value = 'Page 1: no text was recognized; the page was left unchanged.';
                harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: false };
            });
            harness.presenter.handleRunOcr();
            secondFailedRun.resolve(undefined);
            await nextTick();
            expect(activity()).toMatchObject({ id: 'ocr', settled: 'warning' });
            activity()!.dismiss!();
            await nextTick();
            expect(activity()).toBeNull();
            expect(harness.ocr.error.value).toBeNull();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('cancels a hidden run from its chip row, and offers no second Cancel once one is requested', async () => {
        const harness = createPresenterHarness();
        const activity = () => describeOcrActivity(harness.documentPresenter, cast<TTranslateFn>(translateMock));

        try {
            harness.ocr.progress.value = { ...harness.ocr.progress.value, isRunning: true, phase: 'model-prep' };
            expect(activity()).toMatchObject({ detail: 'ocr.preparing', cancel: expect.any(Function) });
            activity()!.cancel!();
            expect(harness.ocr.cancelOcr).toHaveBeenCalledOnce();

            harness.ocr.progress.value = { ...harness.ocr.progress.value, status: 'cancel-requested' };
            expect(activity()).not.toHaveProperty('cancel');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('disables starting OCR while the document is busy', async () => {
        const harness = createPresenterHarness();

        try {
            harness.busy.value = true;
            await nextTick();

            expect(harness.presenter.canRunOcr.value).toBe(false);
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });
});
