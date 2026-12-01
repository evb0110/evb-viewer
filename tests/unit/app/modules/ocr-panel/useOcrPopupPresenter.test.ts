import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';
import type * as TOcrComposableModule from '@app/composables/useOcr';

import type {TDocumentRef} from '@contracts/documentRef';
import {requireDocumentRef} from '@contracts/documentRef';
import type {IOcrCancelResult} from '@contracts/electronApiOcr';
import type {IOcrLanguage} from '@contracts/shared';
import {requireRequestId} from '@contracts/shared';
import {requireEpochMs} from '@contracts/timestamps';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, effectScope, nextTick, ref, type EffectScope} from 'vue';
import type {IOcrResults, IOcrRunReport, IOcrSettings, IOcrUiProgress} from '@app/utils/ocr/ocrTypes';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';
import {cast} from '@tests/helpers/cast';
import type {IAgentOcrRunOptions} from '@contracts/agentOcr';
import {requirePageNumber} from '@contracts/pageNumbers';

const useOcrMock = vi.hoisted(() => vi.fn());
const copyClipboardTextMock = vi.hoisted(() => vi.fn());
const getDebugLogsMock = vi.hoisted(() => vi.fn());
const browserLoggerWarnMock = vi.hoisted(() => vi.fn());
const timeoutStartMock = vi.hoisted(() => vi.fn());
const timeoutStopMock = vi.hoisted(() => vi.fn());
const translateMock = vi.hoisted(() => (key: string, params?: Record<string, unknown>) => {
    if (params === undefined) {
        return key;
    }
    return `${key}:${JSON.stringify(params)}`;
});

vi.mock('@app/composables/useOcr', () => ({useOcr: useOcrMock}));
vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        locale: ref('en'),
        t: translateMock,
    }),
}));
vi.mock('@vueuse/core', () => ({
    useClipboard: () => ({copy: copyClipboardTextMock}),
    useTimeoutFn: () => ({
        start: timeoutStartMock,
        stop: timeoutStopMock,
    }),
}));
const platformApi = createElectronPlatformApiFixture({settings: {getDebugLogs: getDebugLogsMock}});
vi.mock('@app/utils/platform', () => ({getPlatformAPI: () => platformApi}));
vi.mock('@app/utils/browserLogger', () => ({BrowserLogger: {warn: browserLoggerWarnMock}}));

const {useOcrPopupPresenter} = await import('@app/modules/ocr-panel/runtime/useOcrPopupPresenter');
const {applyAgentOcrOptionsToSettings} = await import('@app/modules/ocr-panel/runtime/ocrPopupSettings');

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
    ];
}

function createRunReport(overrides: Partial<IOcrRunReport> = {}): IOcrRunReport {
    return {
        requestId: requireRequestId('req-report'),
        success: false,
        outcome: null,
        errorCode: null,
        processedCount: 0,
        totalPages: 0,
        errors: [],
        diagnostics: [],
        omittedCount: 0,
        ...overrides,
    };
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

    const cancelOcr = vi.fn<() => Promise<IOcrCancelResult>>(async () => ({canceled: true}));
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
        isExporting: ref(false),
        hasResults: computed(() => results.value.searchablePdfResult !== null),
        progressPercent: computed(() => 0),
        loadLanguages: vi.fn(async () => {}),
        runOcr: vi.fn(async () => {}),
        cancelOcr,
        clearResults,
        clearLastRunReport,
        clearRunSettingsHistory,
        toggleLanguage: vi.fn(),
        exportDocx: vi.fn(),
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
        events: {onOcrComplete},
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

    it('bounds the real model progress bar and keeps retries indeterminate', async () => {
        const {useOcr} = await vi.importActual<typeof TOcrComposableModule>('@app/composables/useOcr');
        vi.stubGlobal('useToast', () => ({add: vi.fn()}));
        const scope = effectScope();
        try {
            const ocr = scope.run(() => useOcr());
            if (!ocr) {
                throw new Error('OCR composable is unavailable');
            }
            ocr.progress.value.phase = 'model-prep';
            ocr.progress.value.modelDownload = {
                languageCode: 'deu',
                receivedBytes: 50,
                totalBytes: 100,
                attempt: 1,
                maxAttempts: 3,
                retrying: false,
            };
            expect(ocr.progressPercent.value).toBe(50);
            ocr.progress.value.modelDownload.receivedBytes = 101;
            expect(ocr.progressPercent.value).toBe(100);
            ocr.progress.value.modelDownload.retrying = true;
            expect(ocr.progressPercent.value).toBeNull();
        } finally {
            scope.stop();
            vi.unstubAllGlobals();
        }
    });

    it('shows received model bytes and retry attempts, then switches to recognition progress', () => {
        const harness = createPresenterHarness();
        try {
            harness.ocr.progress.value = {
                ...harness.ocr.progress.value,
                isRunning: true,
                phase: 'model-prep',
                modelDownload: {
                    languageCode: 'deu',
                    receivedBytes: 1_000_000,
                    totalBytes: 8_628_461,
                    attempt: 1,
                    maxAttempts: 3,
                    retrying: false,
                },
            };
            expect(harness.presenter.progressStatusText.value).toBe(
                'ocr.modelDownload.progress:{"language":"ocr.languagePicker.names.deu","received":"1.0","total":"8.6","percent":11}',
            );
            harness.ocr.progress.value.modelDownload!.receivedBytes = 2_000_000;
            expect(harness.presenter.progressStatusText.value).toContain('"received":"2.0"');
            expect(harness.presenter.progressStatusText.value).toContain('"percent":23');
            harness.ocr.progress.value.modelDownload!.attempt = 2;
            harness.ocr.progress.value.modelDownload!.retrying = true;
            expect(harness.presenter.progressStatusText.value).toBe(
                'ocr.modelDownload.retrying:{"language":"ocr.languagePicker.names.deu","attempt":2,"attempts":3}',
            );
            harness.ocr.progress.value.modelDownload!.retrying = false;
            expect(harness.presenter.progressStatusText.value).toContain('"attempt":2');
            harness.ocr.progress.value.phase = 'processing';
            expect(harness.presenter.progressStatusText.value).toBe('ocr.processingPages:{"processed":0,"total":0}');
            harness.ocr.progress.value.phase = 'model-prep';
            harness.ocr.progress.value.modelDownload = undefined;
            expect(harness.presenter.progressStatusText.value).toBe('ocr.preparing');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('normalizes agent settings and applies completed OCR results with the source page to restore', async () => {
        const harness = createPresenterHarness();
        const resultPath = '/tmp/result.pdf';
        harness.currentPage.value = 5;
        harness.ocr.runOcr.mockImplementation(async () => {
            harness.ocr.lastCompletedRunSettings.value = {
                ...harness.ocr.settings.value,
                selectedLanguages: [...harness.ocr.settings.value.selectedLanguages],
            };
            setSearchableResult(harness.ocr, 'req-success', resultPath);
            await nextTick();
        });

        try {
            const resultPromise = harness.presenter.runOcrForAgent({
                open: true,
                pageRange: 'custom',
                customRange: '2-5',
                languages: ['rus'],
                qualityProfile: 'poor-scan',
                preprocessingMode: 'clean',
                pageSegmentationMode: 6,
                supersessionPolicy: 'replace-all',
                replaceAllAcknowledged: true,
            });
            let settled = false;
            void resultPromise.finally(() => {
                settled = true;
            });
            await vi.waitFor(() => {
                expect(harness.events.onOcrComplete).toHaveBeenCalled();
            });
            await nextTick();
            expect(settled).toBe(false);
            expect(harness.presenter.showSuccessState.value).toBe(false);
            expect(harness.presenter.viewState.value).toBe('applying');
            await harness.completeApply();
            const result = await resultPromise;

            expect(harness.ocr.settings.value).toMatchObject({
                pageRange: 'custom',
                customRange: '2-5',
                selectedLanguages: ['rus'],
                qualityProfile: 'poor-scan',
                preprocessingMode: 'clean',
                pageSegmentationMode: 6,
                supersessionPolicy: 'replace-all',
            });
            expect(harness.ocr.runOcr).toHaveBeenCalledWith(5, 12, '/tmp/source.pdf');
            expect(harness.events.onOcrComplete).toHaveBeenCalledWith({
                requestId: 'req-success',
                pdfPath: resultPath,
                sourceDocumentRevisionToken: requireDocumentRevisionToken('source-revision-token'),
                requiresCleanupAck: true,
                sourceWorkingCopyPath: '/tmp/source.pdf',
                sourcePageToRestore: 5,
            });
            expect(result).toMatchObject({
                ok: true,
                ocr: {
                    hasResults: true,
                    selectedLanguages: ['rus'],
                },
            });
            expect(harness.presenter.showSuccessState.value).toBe(true);
            expect(harness.presenter.viewState.value).toBe('results');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('preserves saved multilingual settings until the user chooses one language', async () => {
        const harness = createPresenterHarness();
        harness.ocr.settings.value = {
            ...harness.ocr.settings.value,
            selectedLanguages: ['eng', 'rus'],
        };

        harness.ocr.runOcr.mockImplementation(async () => {
            setSearchableResult(harness.ocr, 'req-multilingual', '/tmp/multilingual.pdf');
        });

        try {
            await nextTick();
            expect(harness.presenter.hasSavedMultipleLanguages.value).toBe(true);
            expect(harness.presenter.selectedLanguageModel.value).toBeUndefined();
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng', 'rus']);
            expect(harness.presenter.canRunOcr.value).toBe(false);
            expect(harness.presenter.languagePickerItems.value.filter((item) => item.group === 'selected')).toHaveLength(2);

            harness.presenter.selectedLanguageModel.value = 'rus';
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['rus']);
            expect(harness.presenter.hasSavedMultipleLanguages.value).toBe(false);
            expect(harness.presenter.canRunOcr.value).toBe(true);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('can run from a working copy when the fallback toolbar has no PDF object', async () => {
        const harness = createPresenterHarness();
        harness.ocr.runOcr.mockImplementation(async () => {
            setSearchableResult(harness.ocr, 'req-no-pdf-object', '/tmp/no-pdf-object.pdf');
        });

        try {
            expect(harness.presenter.canRunOcr.value).toBe(true);
            const pending = harness.presenter.runOcrForAgent({open: false});
            await vi.waitFor(() => {
                expect(harness.events.onOcrComplete).toHaveBeenCalled();
            });
            await harness.completeApply();
            await expect(pending).resolves.toMatchObject({
                ok: true,
                ocr: {hasResults: true},
            });
            expect(harness.ocr.runOcr).toHaveBeenCalledWith(3, 12, '/tmp/source.pdf');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('reports agent OCR success even if the dialog closes while the searchable PDF is applying before runOcr finishes', async () => {
        const harness = createPresenterHarness();
        const postResultRefresh = Promise.withResolvers<undefined>();
        harness.ocr.runOcr.mockImplementation(async () => {
            setSearchableResult(harness.ocr, 'req-close-during-apply', '/tmp/close-during-apply.pdf');
            // Hold runOcr open after publishing the result (mirroring the final language refresh).
            await postResultRefresh.promise;
        });

        try {
            harness.isOpen.value = true;
            await nextTick();
            const pending = harness.presenter.runOcrForAgent({open: true});
            await vi.waitFor(() => {
                expect(harness.events.onOcrComplete).toHaveBeenCalled();
            });
            // Dismiss the dialog before runOcr's trailing refresh resolves.
            harness.isOpen.value = false;
            await nextTick();
            postResultRefresh.resolve(undefined);
            await nextTick();
            await harness.completeApply();
            await expect(pending).resolves.toMatchObject({ok: true});
        } finally {
            stopHarness(harness.scope);
        }
    });

    it.each(['aborted', 'replaced'] as const)('starts no agent OCR when its command is %s while languages load', async (change) => {
        const harness = createPresenterHarness();
        const languagesLoaded = Promise.withResolvers<undefined>();
        harness.ocr.loadLanguages.mockImplementation(() => languagesLoaded.promise);
        const command = new AbortController();
        let documentReplaced = false;

        try {
            const run = harness.presenter.runOcrForAgent(
                {open: false},
                {
                    signal: command.signal,
                    assertCurrentDocument: () => {
                        if (documentReplaced) {
                            throw new Error('The document changed');
                        }
                    },
                },
            );
            if (change === 'aborted') {
                command.abort(new DOMException('Interrupted', 'AbortError'));
            } else {
                documentReplaced = true;
            }
            languagesLoaded.resolve(undefined);

            await expect(run).rejects.toThrow(change === 'aborted' ? 'Interrupted' : 'The document changed');
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('cancels a running agent OCR when its command is aborted', async () => {
        const harness = createPresenterHarness();
        const command = new AbortController();
        harness.ocr.runOcr.mockImplementation(async () => {
            command.abort(new DOMException('Interrupted', 'AbortError'));
        });

        try {
            await harness.presenter.runOcrForAgent(
                {open: false},
                {
                    signal: command.signal,
                    assertCurrentDocument: () => undefined,
                },
            );
            expect(harness.ocr.cancelOcr).toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('treats an expected no-pages outcome as a handled agent run', async () => {
        const harness = createPresenterHarness();
        harness.ocr.runOcr.mockImplementation(async () => {
            harness.ocr.lastRunReport.value = createRunReport({outcome: 'no-pages-to-process'});
        });

        try {
            await expect(harness.presenter.runOcrForAgent({open: false})).resolves.toMatchObject({
                ok: true,
                warning: 'ocr.noPagesToProcess',
                ocr: {
                    outcome: 'no-pages-to-process',
                    hasResults: false,
                    error: null,
                },
            });
        } finally {
            stopHarness(harness.scope);
        }
    });

    it.each([
        {languages: ['hebx'], error: 'Unsupported OCR language: hebx'},
        {languages: ['hebx', 'eng'], error: 'Unsupported OCR language: hebx'},
        {languages: ['eng', 'fra'], error: 'OCR recognition accepts at most 1 language per request'},
        {languages: ['eng', 'ara'], error: 'OCR recognition accepts at most 1 language per request'},
    ])('refuses agent languages $languages before any draft setting changes', async ({languages, error}) => {
        const harness = createPresenterHarness();
        const draft = createSettings();

        try {
            await expect(
                harness.presenter.runOcrForAgent(
                    cast<IAgentOcrRunOptions>({
                        pageRange: 'all',
                        qualityProfile: 'poor-scan',
                        pageSegmentationMode: 6,
                        languages,
                    }),
                ),
            ).resolves.toMatchObject({
                ok: false,
                error,
                ocr: {draftSettings: draft},
            });
            expect(harness.ocr.settings.value).toEqual(draft);
            expect(harness.ocr.loadLanguages).not.toHaveBeenCalled();
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('refuses replace-all inherited from the dialog unless the agent acknowledges it, before any draft setting changes', async () => {
        const ocr = createOcrMock();
        ocr.settings.value = {...createSettings(), supersessionPolicy: 'replace-all'};
        const harness = createPresenterHarness(ocr);
        const draft = {...ocr.settings.value};

        try {
            const refused: IAgentOcrRunOptions[] = [{open: false}, {pageRange: 'all', languages: ['rus'], replaceAllAcknowledged: false}];
            for (const options of refused) {
                await expect(harness.presenter.runOcrForAgent(options)).resolves.toMatchObject({
                    ok: false,
                    error: 'replace-all OCR requires replaceAllAcknowledged=true',
                    ocr: {draftSettings: draft},
                });
            }
            expect(harness.ocr.settings.value).toEqual(draft);
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();

            await expect(harness.presenter.runOcrForAgent({open: false, replaceAllAcknowledged: true})).resolves.toMatchObject({
                ok: false,
                error: 'errors.ocr.incomplete',
            });
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-all');
            expect(harness.ocr.runOcr).toHaveBeenCalledOnce();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it.each([
        {customRange: '0-999,1.5,-1,3', problem: 'customRange part "0-999" is outside the document\'s pages 1-2'},
        {customRange: '1.5', problem: 'customRange part "1.5" is not a page number or a span such as 2-5'},
        {customRange: '-1', problem: 'customRange part "-1" is not a page number or a span such as 2-5'},
        {customRange: '3', problem: 'customRange part "3" is outside the document\'s pages 1-2'},
        {customRange: '0', problem: 'customRange part "0" is outside the document\'s pages 1-2'},
        {customRange: '2-1', problem: 'customRange part "2-1" ends before it starts'},
        {customRange: '1,,2', problem: 'customRange part "" is not a page number or a span such as 2-5'},
        {customRange: ' , ', problem: 'customRange names no pages'},
    ])('refuses the custom range $customRange on a two-page PDF before any draft setting changes', async ({customRange, problem}) => {
        const harness = createPresenterHarness();
        harness.totalPages.value = 2;
        const draft = createSettings();

        try {
            await expect(harness.presenter.runOcrForAgent({pageRange: 'custom', customRange, languages: ['eng']})).resolves.toMatchObject({
                ok: false,
                error: problem,
                ocr: {draftSettings: draft},
            });
            expect(harness.ocr.settings.value).toEqual(draft);
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it.each([0, Number.NaN])(
        'refuses a custom range while the document page count is %s, before any draft setting changes',
        async (totalPages) => {
            const harness = createPresenterHarness();
            harness.totalPages.value = totalPages;
            const draft = createSettings();

            try {
                await expect(
                    harness.presenter.runOcrForAgent({pageRange: 'custom', customRange: '1', languages: ['eng']}),
                ).resolves.toMatchObject({
                    ok: false,
                    error: `customRange cannot be checked: the document's page count ${totalPages} is not a positive whole number`,
                    ocr: {draftSettings: draft},
                });
                expect(harness.ocr.settings.value).toEqual(draft);
                expect(harness.ocr.runOcr).not.toHaveBeenCalled();
            } finally {
                stopHarness(harness.scope);
            }
        },
    );

    it("refuses the dialog's own malformed custom range when the agent runs it, and runs a valid one", async () => {
        const ocr = createOcrMock();
        ocr.settings.value = {...createSettings(), pageRange: 'custom', customRange: '1-40'};
        const harness = createPresenterHarness(ocr);
        harness.totalPages.value = 2;

        try {
            await expect(harness.presenter.runOcrForAgent({languages: ['rus']})).resolves.toMatchObject({
                ok: false,
                error: 'customRange part "1-40" is outside the document\'s pages 1-2',
            });
            expect(harness.ocr.settings.value.selectedLanguages).toEqual(['eng']);
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();

            await harness.presenter.runOcrForAgent({customRange: ' 2, 1-2 '});
            expect(harness.ocr.settings.value).toMatchObject({pageRange: 'custom', customRange: '2, 1-2'});
            expect(harness.ocr.runOcr).toHaveBeenCalledWith(3, 2, '/tmp/source.pdf');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('refuses a registry language this platform does not offer before any draft setting changes', async () => {
        const harness = createPresenterHarness();
        const draft = createSettings();

        try {
            await expect(harness.presenter.runOcrForAgent({pageRange: 'all', languages: ['fra']})).resolves.toMatchObject({
                ok: false,
                error: 'errors.ocr.noLanguages',
            });
            expect(harness.ocr.settings.value).toEqual(draft);
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('projects model download counters and the retained run report into the assistant status', async () => {
        const harness = createPresenterHarness();

        try {
            expect(harness.presenter.getAgentOcrSnapshot()).toMatchObject({modelDownload: null, outcome: null, lastRun: null});
            const download = {
                languageCode: 'deu',
                receivedBytes: 1_000,
                totalBytes: 4_000,
                attempt: 2,
                maxAttempts: 3,
                retrying: false,
            } as const;
            harness.ocr.progress.value = {
                ...harness.ocr.progress.value,
                isRunning: true,
                phase: 'model-prep',
                modelDownload: {...download},
            };
            const downloading = harness.presenter.getAgentOcrSnapshot();
            expect(downloading.modelDownload).toEqual(download);
            harness.ocr.progress.value.modelDownload!.receivedBytes = 2_000;
            expect(downloading.modelDownload).toEqual(download);
            expect(harness.presenter.getAgentOcrSnapshot().modelDownload).toEqual({...download, receivedBytes: 2_000});

            const report = createRunReport({
                outcome: null,
                errorCode: 'OCR_INTERNAL_ERROR',
                processedCount: 3,
                totalPages: 4,
                errors: ['Page 2: engine failed'],
                diagnostics: [
                    {
                        code: 'OCR_NO_TEXT_RECOGNIZED',
                        severity: 'warning',
                        pageNumber: requirePageNumber(4),
                        message: 'No text was recognized on the page',
                    },
                ],
                omittedCount: 7,
            });
            harness.ocr.progress.value = createProgress();
            harness.ocr.lastRunReport.value = report;
            const finished = harness.presenter.getAgentOcrSnapshot();
            expect(finished).toMatchObject({modelDownload: null, outcome: null, lastRun: report});
            report.errors.push('mutated later');
            expect(finished.lastRun?.errors).toEqual(['Page 2: engine failed']);

            harness.ocr.lastRunReport.value = null;
            expect(harness.presenter.getAgentOcrSnapshot()).toMatchObject({outcome: null, lastRun: null});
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

    it.each([true, false])('waits for application acknowledgement and displays its outcome (%s)', async (applied) => {
        const harness = createPresenterHarness();

        try {
            harness.presenter.handleRunOcr();
            setSearchableResult(harness.ocr, 'req-applied', '/tmp/applied.pdf');
            await nextTick();
            expect(harness.presenter.viewState.value).toBe('applying');
            await harness.completeApply(applied);
            expect(harness.presenter.showSuccessState.value).toBe(applied);
            expect(harness.presenter.viewState.value).toBe(applied ? 'results' : 'configure');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('keeps diagnostics copy state coherent for success, failure, and no-error no-op', async () => {
        const harness = createPresenterHarness();

        try {
            await harness.presenter.handleCopyLogs();
            expect(getDebugLogsMock).not.toHaveBeenCalled();
            expect(copyClipboardTextMock).not.toHaveBeenCalled();
            expect(harness.presenter.copyLogsTooltip.value).toBe('ocr.copyLogs');

            harness.ocr.error.value = 'OCR failed';
            await harness.presenter.handleCopyLogs();

            expect(getDebugLogsMock).toHaveBeenCalledTimes(1);
            expect(copyClipboardTextMock).toHaveBeenCalledTimes(1);
            expect(copyClipboardTextMock.mock.calls[0]?.[0]).toContain('uiError=OCR failed');
            expect(copyClipboardTextMock.mock.calls[0]?.[0]).toContain('[ocr] trace line');
            expect(harness.presenter.copyLogsTooltip.value).toBe('ocr.logsCopied');

            copyClipboardTextMock.mockRejectedValueOnce(new Error('clipboard denied'));
            await harness.presenter.handleCopyLogs();

            expect(harness.presenter.copyLogsTooltip.value).toBe('ocr.logsCopyFailed');
            expect(browserLoggerWarnMock).toHaveBeenCalledWith('ocr', 'Failed to copy OCR debug logs', expect.any(Error));
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('keeps poor-scan quality and preprocessing settings synchronized outside active runs', async () => {
        const harness = createPresenterHarness();

        try {
            harness.presenter.qualityProfileModel.value = 'poor-scan';
            await nextTick();
            expect(harness.ocr.settings.value.preprocessingMode).toBe('clean');

            harness.presenter.qualityProfileModel.value = 'balanced';
            await nextTick();
            expect(harness.ocr.settings.value.preprocessingMode).toBe('off');

            harness.ocr.progress.value = {
                ...harness.ocr.progress.value,
                isRunning: true,
            };
            harness.presenter.qualityProfileModel.value = 'poor-scan';
            await nextTick();
            expect(harness.ocr.settings.value.preprocessingMode).toBe('off');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it.each(['balanced', 'poor-scan'] as const)('preserves explicit agent preprocessing from the %s profile', async (initialProfile) => {
        const harness = createPresenterHarness();

        try {
            harness.presenter.qualityProfileModel.value = initialProfile;
            await nextTick();
            expect(harness.ocr.settings.value.preprocessingMode).toBe(initialProfile === 'poor-scan' ? 'clean' : 'off');

            await harness.presenter.runOcrForAgent({
                open: false,
                qualityProfile: 'poor-scan',
                preprocessingMode: 'off',
            });
            await nextTick();
            expect(harness.ocr.settings.value.qualityProfile).toBe('poor-scan');
            expect(harness.ocr.settings.value.preprocessingMode).toBe('off');
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('switches existing-text policy from the dialog choices and accepts agent replace-all only with acknowledgement', async () => {
        const harness = createPresenterHarness();

        try {
            harness.presenter.supersessionChoiceModel.value = 'repeat';
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-all');
            expect(harness.presenter.replaceOnlyEvbModel.value).toBe(false);
            expect(harness.presenter.canRunOcr.value).toBe(true);

            harness.presenter.replaceOnlyEvbModel.value = true;
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-evb');
            expect(harness.presenter.supersessionChoiceModel.value).toBe('repeat');

            harness.presenter.replaceOnlyEvbModel.value = false;
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-all');

            harness.isOpen.value = true;
            await nextTick();
            harness.isOpen.value = false;
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('replace-all');
            expect(harness.presenter.canRunOcr.value).toBe(true);

            harness.presenter.supersessionChoiceModel.value = 'missing-only';
            await nextTick();
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('missing-only');

            await expect(harness.presenter.runOcrForAgent({supersessionPolicy: 'replace-all'})).resolves.toMatchObject({
                ok: false,
                error: 'replace-all OCR requires replaceAllAcknowledged=true',
            });
            expect(harness.ocr.settings.value.supersessionPolicy).toBe('missing-only');
            expect(
                applyAgentOcrOptionsToSettings(harness.ocr.settings.value, {
                    supersessionPolicy: 'replace-all',
                    replaceAllAcknowledged: true,
                }).supersessionPolicy,
            ).toBe('replace-all');
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('keeps the loaded language inventory visible while a reopen refreshes it', async () => {
        const ocr = createOcrMock();
        ocr.languageLoadState.value = 'idle';
        ocr.loadLanguages.mockImplementation(async () => {
            ocr.languageLoadState.value = 'loading';
        });
        const harness = createPresenterHarness(ocr);

        try {
            expect(harness.presenter.languageInventoryState.value).toBe('ready');

            harness.isOpen.value = true;
            await nextTick();
            expect(ocr.loadLanguages).toHaveBeenCalledTimes(1);
            expect(ocr.languageLoadState.value).toBe('loading');
            expect(harness.presenter.languageInventoryState.value).toBe('ready');

            ocr.availableLanguages.value = [];
            expect(harness.presenter.languageInventoryState.value).toBe('loading');

            ocr.languageLoadState.value = 'error';
            expect(harness.presenter.languageInventoryState.value).toBe('unavailable');
        } finally {
            harness.scope.stop();
        }
    });

    it('keeps what one view knows out of the document run', async () => {
        const harness = createPresenterHarness();

        try {
            const otherView = harness.presenter.createViewState({
                disabled: () => false,
                externalError: () => null,
                open: () => false,
                setOpen: () => undefined,
            });
            harness.disabled.value = true;
            harness.externalError.value = 'DOCX export failed';
            await nextTick();

            expect(harness.presenter.canRunOcr.value).toBe(false);
            expect(harness.presenter.effectiveError.value).toBe('DOCX export failed');
            expect(otherView.canRunOcr.value).toBe(true);
            expect(otherView.effectiveError.value).toBeNull();
            await expect(harness.presenter.runOcrForAgent({open: false})).resolves.not.toMatchObject({error: 'errors.ocr.disabled'});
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

    it('refuses an agent run while the document is busy and starts none', async () => {
        const harness = createPresenterHarness();

        try {
            harness.busy.value = true;
            await nextTick();

            expect(harness.presenter.canRunOcr.value).toBe(false);
            await expect(harness.presenter.runOcrForAgent({open: false})).resolves.toMatchObject({
                ok: false,
                error: 'errors.ocr.disabled',
            });
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('refuses an agent run when the document becomes busy while languages load', async () => {
        const harness = createPresenterHarness();
        const languagesLoaded = Promise.withResolvers<void>();
        harness.ocr.loadLanguages.mockImplementation(() => languagesLoaded.promise);

        try {
            const result = harness.presenter.runOcrForAgent({open: false});
            harness.busy.value = true;
            languagesLoaded.resolve();

            await expect(result).resolves.toMatchObject({
                ok: false,
                error: 'errors.ocr.disabled',
            });
            expect(harness.ocr.runOcr).not.toHaveBeenCalled();
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('updates page range, custom range, preprocessing, and language search through presenter setters without mutating settings in place', () => {
        const harness = createPresenterHarness();

        try {
            const initialSettings = harness.ocr.settings.value;

            harness.presenter.pageRangeModel.value = 'custom';
            const afterPageRange = harness.ocr.settings.value;
            expect(afterPageRange).not.toBe(initialSettings);
            expect(initialSettings.pageRange).toBe('current');
            expect(afterPageRange.pageRange).toBe('custom');
            expect(harness.presenter.showCustomRange.value).toBe(true);

            harness.presenter.customRangeModel.value = '1-3, 5';
            const afterCustomRange = harness.ocr.settings.value;
            expect(afterCustomRange).not.toBe(afterPageRange);
            expect(afterPageRange.customRange).toBe('');
            expect(afterCustomRange.customRange).toBe('1-3, 5');

            harness.presenter.preprocessingModeModel.value = 'clean';
            const afterPreprocessing = harness.ocr.settings.value;
            expect(afterPreprocessing).not.toBe(afterCustomRange);
            expect(afterCustomRange.preprocessingMode).toBe('off');
            expect(afterPreprocessing.preprocessingMode).toBe('clean');

            harness.presenter.languageSearchQueryModel.value = 'rus';
            expect(harness.presenter.languageSearchQueryModel.value).toBe('rus');
            expect(harness.presenter.languagePickerItems.value.map((item) => item.value)).toEqual(['rus']);
            expect('languageSearchQuery' in harness.presenter).toBe(false);
        } finally {
            stopHarness(harness.scope);
        }
    });

    it('limits the document-facing presenter to progress, view attachment, agent operations, and applyResult', () => {
        const harness = createPresenterHarness();

        try {
            expect(Object.keys(harness.documentPresenter).sort()).toEqual([
                'applyResult',
                'cancelOcrForAgent',
                'createViewState',
                'getAgentOcrSnapshot',
                'progress',
                'runOcrForAgent',
            ]);
            for (const removedKey of [
                'results',
                'error',
                'hasResults',
                'availableLanguages',
                'copyLogsState',
                'handleDialogOpened',
                'handleDialogClosed',
                'settings',
            ]) {
                expect(removedKey in harness.presenter).toBe(false);
            }
        } finally {
            stopHarness(harness.scope);
        }
    });
});
