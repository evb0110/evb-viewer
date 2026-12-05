import type * as TTypedI18nModule from '@app/composables/useTypedI18n';
import type * as TAsyncHelpersModule from '@app/utils/asyncHelpers';

import {afterEach, describe, expect, it, vi} from 'vitest';
import {effectScope, nextTick, ref, type EffectScope} from 'vue';
import type {IOcrCompleteResult, IOcrDiagnostic, IOcrProgress} from '@contracts/electronApiOcr';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {TRequestId} from '@contracts/shared';
import {requireEpochMs} from '@contracts/timestamps';
import {MAX_OCR_RUN_REPORT_ITEMS} from '@app/utils/ocr/ocrTypes';
import {cast} from '@tests/helpers/cast';

const ocr = vi.hoisted(() => {
    const progressListeners = new Set<(progress: IOcrProgress) => void>();
    const completeListeners = new Set<(result: IOcrCompleteResult) => void>();
    const started: {requestId: TRequestId | null} = {requestId: null};
    return {
        progressListeners,
        completeListeners,
        started,
        capability: {
            getLanguages: vi.fn(async () => []),
            createSearchablePdf: vi.fn(async (_path: string, _pages: unknown, requestId: TRequestId) => {
                started.requestId = requestId;
                return {started: true, jobId: 'job-1', installed: []};
            }),
            cancel: vi.fn(async () => ({canceled: true})),
            acknowledgeResultFile: vi.fn(async () => ({cleaned: true})),
            onProgress: (listener: (progress: IOcrProgress) => void) => {
                progressListeners.add(listener);
                return () => progressListeners.delete(listener);
            },
            onComplete: (listener: (result: IOcrCompleteResult) => void) => {
                completeListeners.add(listener);
                return () => completeListeners.delete(listener);
            },
        },
    };
});

vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => ({ocr: ocr.capability}),
    requestBrowserToolPanelPrewarm: vi.fn(),
}));
const browserLogger = vi.hoisted(() => ({debug: vi.fn(), info: vi.fn(), warn: vi.fn(), error: vi.fn()}));

vi.mock('@app/utils/browserLogger', () => ({BrowserLogger: browserLogger}));
vi.mock('@app/utils/asyncHelpers', async (importOriginal) => ({
    ...(await importOriginal<typeof TAsyncHelpersModule>()),
    waitForVisualFrames: async () => undefined,
}));
vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TTypedI18nModule>()),
    useTypedI18n: () => ({
        locale: ref('en'),
        t: (key: string, params?: Record<string, unknown>) => (params ? `${key}:${JSON.stringify(params)}` : key),
    }),
}));
vi.stubGlobal('useToast', () => ({add: vi.fn()}));

const {useOcr} = await import('@app/composables/useOcr');
const {useOcrPopupPresenter} = await import('@app/modules/ocr-panel/runtime/useOcrPopupPresenter');

const documentRef = requireDocumentRef('browser://documents/ocr/book.pdf');

function warning(pageNumber: number): IOcrDiagnostic {
    return {
        code: 'OCR_PREPROCESSING_FAILED',
        severity: 'warning',
        pageNumber: requirePageNumber(pageNumber),
        message: 'OCR preprocessing failed; using raw page render',
    };
}

/** Starts a ten-page run and returns its request id once the backend has it. */
async function startRun(state: ReturnType<typeof useOcr>) {
    state.settings.value = {...state.settings.value, pageRange: 'all'};
    ocr.started.requestId = null;
    const run = state.runOcr(1, 10, documentRef);
    await vi.waitFor(() => expect(ocr.started.requestId).not.toBeNull());
    return {run, requestId: ocr.started.requestId!};
}

function emitProgress(progress: IOcrProgress) {
    for (const listener of ocr.progressListeners) {
        listener(progress);
    }
}

function emitComplete(result: IOcrCompleteResult) {
    for (const listener of [...ocr.completeListeners]) {
        listener(result);
    }
}

describe('useOcr run state', () => {
    let scope: EffectScope | null = null;

    /** Runs `useOcr` in a scope of its own, which the test's end stops even when the test fails. */
    function mountOcr() {
        scope = effectScope();
        return scope.run(() => useOcr())!;
    }

    afterEach(() => {
        scope?.stop();
        scope = null;
        vi.clearAllMocks();
    });

    it('counts the pages the backend recognizes and keeps the finished run report with warnings beside page errors', async () => {
        const state = mountOcr();
        const {run, requestId} = await startRun(state);
        expect(state.progress.value.totalPages).toBe(10);

        // Six of the ten pages kept their own text: the backend recognizes four.
        emitProgress({requestId, phase: 'processing', status: 'running', currentPage: 3, processedCount: 2, totalPages: 4});
        expect(state.progress.value.totalPages).toBe(4);
        expect(state.progressPercent.value).toBe(50);

        emitProgress({requestId, phase: 'processing', status: 'running', currentPage: 9, processedCount: 4, totalPages: 4});
        emitComplete({
            requestId,
            success: true,
            pdfPath: requireDocumentRef('browser://documents/ocr/book.pdf#ocr-result=1'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('drt1:browser:doc:1'),
            resultSha256: 'a'.repeat(64),
            requiresCleanupAck: true,
            errors: ['Page 7: Tesseract did not finish within its time limit'],
            diagnostics: [warning(3)],
        });
        await run;

        expect(state.lastRunReport.value).toMatchObject({
            requestId,
            success: true,
            outcome: null,
            errorCode: null,
            processedCount: 4,
            totalPages: 4,
            errors: ['Page 7: Tesseract did not finish within its time limit'],
            diagnostics: [warning(3)],
            omittedCount: 0,
        });
        // The page error and the preprocessing warning both show, a line each.
        expect(state.error.value!.split('\n')).toEqual([
            'errors.ocr.createSearchablePdf: Page 7: Tesseract did not finish within its time limit',
            'ocr.diagnostic.preprocessingFailed:{"page":3}',
        ]);
    });

    it('keeps a bounded number of errors and diagnostics and counts the rest', async () => {
        const state = mountOcr();
        const {run, requestId} = await startRun(state);
        const errors = Array.from({length: MAX_OCR_RUN_REPORT_ITEMS + 70}, (_, index) => `Page ${index + 1}: failed`);
        const diagnostics = Array.from({length: MAX_OCR_RUN_REPORT_ITEMS + 20}, (_, index) => warning(index + 1));
        emitComplete({requestId, success: false, errors, diagnostics});
        await run;

        const report = state.lastRunReport.value!;
        expect(report.errors).toEqual(errors.slice(0, MAX_OCR_RUN_REPORT_ITEMS));
        expect(report.diagnostics).toHaveLength(MAX_OCR_RUN_REPORT_ITEMS);
        expect(report.omittedCount).toBe(90);

        // A new run starts without the last run's report.
        const next = await startRun(state);
        expect(state.lastRunReport.value).toBeNull();
        emitComplete({requestId: next.requestId, success: false, outcome: 'no-pages-to-process', errors: [], diagnostics: []});
        await next.run;
        expect(state.lastRunReport.value?.outcome).toBe('no-pages-to-process');
    });

    it('counts what the backend dropped past its own bound beside what the report leaves out', async () => {
        const state = mountOcr();
        const {run, requestId} = await startRun(state);
        // A 10,001-page run: the job kept its 10,000-item bound and dropped one diagnostic.
        const diagnostics = Array.from({length: 10_000}, (_, index) => warning(index + 1));
        emitComplete({requestId, success: false, errors: ['Page 4: failed'], diagnostics, omittedCount: 1});
        await run;

        const report = state.lastRunReport.value!;
        expect(report.diagnostics).toHaveLength(MAX_OCR_RUN_REPORT_ITEMS);
        expect(report.errors).toEqual(['Page 4: failed']);
        expect(report.omittedCount).toBe(10_001 - MAX_OCR_RUN_REPORT_ITEMS);
    });

    // The completion the desktop job manager sends when every page read without words.
    it('tells the user a page kept its text when OCR read no words on it, without reporting a failure', async () => {
        const state = mountOcr();
        const {run, requestId} = await startRun(state);
        emitComplete({
            requestId,
            success: false,
            errors: [],
            diagnostics: [
                {
                    code: 'OCR_NO_TEXT_RECOGNIZED',
                    severity: 'warning',
                    pageNumber: requirePageNumber(1),
                    message: 'No text was recognized on the page; it keeps its existing text layer',
                },
            ],
        });
        await run;

        expect(state.error.value).toBe('ocr.diagnostic.noTextRecognized:{"page":1}');
        expect(state.results.value.searchablePdfResult).toBeNull();
        expect(browserLogger.error).not.toHaveBeenCalled();
    });

    // Only a run that broke is reported as an error; an envelope that names an
    // expected outcome (a model the network did not deliver) is a warning.
    it.each([
        {name: 'a page failure', errors: ['engine failed on page 1'], envelope: undefined, level: 'error'},
        {name: 'an internal error', errors: [], envelope: 'OCR_INTERNAL_ERROR', level: 'error'},
        {name: 'a model download failure', errors: [], envelope: 'OCR_MODEL_DOWNLOAD_FAILED', level: 'warn'},
    ] as const)('logs $name at $level', async ({errors, envelope, level}) => {
        const state = mountOcr();
        const {run, requestId} = await startRun(state);
        emitComplete({
            requestId,
            success: false,
            errors: [...errors],
            ...(envelope === undefined
                ? {}
                : {errorEnvelope: {code: envelope, message: 'OCR stopped', retryable: true, details: {timestamp: requireEpochMs(1)}}}),
        });
        await run;

        const backendReports = (['error', 'warn'] as const).flatMap((logged) =>
            browserLogger[logged].mock.calls.filter((call) => String(call[1]).startsWith('OCR backend reported')).map(() => logged),
        );
        expect(backendReports).toEqual([level]);
    });
    it("gives the assistant's ocr.status the model download counters and the retained report of each run", async () => {
        ocr.capability.getLanguages.mockResolvedValue(cast([{code: 'eng', script: 'latin', direction: 'ltr', modelState: 'missing'}]));
        scope = effectScope();
        const applyResult = vi.fn(async () => true);
        const presenter = scope.run(() =>
            useOcrPopupPresenter({
                context: {
                    currentPage: ref(1),
                    totalPages: ref(10),
                    workingCopyPath: ref(documentRef),
                    busy: ref(false),
                },
                applyResult,
            }),
        )!;
        const startAgentRun = async () => {
            ocr.started.requestId = null;
            const run = presenter.runOcrForAgent({pageRange: 'all', languages: ['eng'], supersessionPolicy: 'replace-evb', open: false});
            await vi.waitFor(() => expect(ocr.started.requestId).not.toBeNull());
            return {run, requestId: ocr.started.requestId!};
        };

        // A partly failed run: the model downloads, one page fails, one warns.
        const first = await startAgentRun();
        const modelDownload = {
            languageCode: 'eng',
            receivedBytes: 5_000,
            totalBytes: 15_400_601,
            attempt: 1,
            maxAttempts: 3,
            retrying: false,
        } as const;
        emitProgress({
            requestId: first.requestId,
            phase: 'model-prep',
            status: 'running',
            currentPage: 0,
            processedCount: 0,
            totalPages: 10,
            modelDownload,
        });
        expect(presenter.getAgentOcrSnapshot()).toMatchObject({isRunning: true, phase: 'model-prep', modelDownload, lastRun: null});
        emitProgress({
            requestId: first.requestId,
            phase: 'processing',
            status: 'running',
            currentPage: 9,
            processedCount: 3,
            totalPages: 3,
        });
        expect(presenter.getAgentOcrSnapshot().modelDownload).toBeNull();
        const errors = Array.from({length: MAX_OCR_RUN_REPORT_ITEMS + 2}, (_, index) => `Page ${index + 1}: failed`);
        emitComplete({
            requestId: first.requestId,
            success: true,
            pdfPath: requireDocumentRef('browser://documents/ocr/book.pdf#ocr-result=1'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('drt1:browser:doc:1'),
            resultSha256: 'a'.repeat(64),
            requiresCleanupAck: true,
            errors,
            diagnostics: [warning(3)],
        });
        const firstResult = await first.run;
        expect(applyResult).toHaveBeenCalledOnce();
        expect(firstResult.ocr).toMatchObject({
            isRunning: false,
            modelDownload: null,
            outcome: null,
            lastRun: {
                requestId: first.requestId,
                success: true,
                outcome: null,
                processedCount: 3,
                totalPages: 3,
                errors: errors.slice(0, MAX_OCR_RUN_REPORT_ITEMS),
                diagnostics: [warning(3)],
                omittedCount: 2,
            },
        });

        // The next run starts without the last report and ends with its own: every page blank.
        const second = await startAgentRun();
        expect(presenter.getAgentOcrSnapshot()).toMatchObject({outcome: null, lastRun: null});
        emitComplete({requestId: second.requestId, success: false, outcome: 'no-pages-to-process', errors: [], diagnostics: []});
        await expect(second.run).resolves.toMatchObject({
            ok: true,
            warning: 'ocr.noPagesToProcess',
            ocr: {
                outcome: 'no-pages-to-process',
                lastRun: {
                    requestId: second.requestId,
                    success: false,
                    outcome: 'no-pages-to-process',
                    errors: [],
                    diagnostics: [],
                    omittedCount: 0,
                },
            },
        });
    });

    it('keeps the run report while its dialog closes and reopens, and drops it when another document takes the workspace', async () => {
        ocr.capability.getLanguages.mockResolvedValue(cast([{code: 'eng', script: 'latin', direction: 'ltr', modelState: 'installed'}]));
        scope = effectScope();
        const workingCopyPath = ref(documentRef);
        const dialogOpen = ref(true);
        const presenter = scope.run(() =>
            useOcrPopupPresenter({
                context: {currentPage: ref(1), totalPages: ref(10), workingCopyPath, busy: ref(false)},
                applyResult: vi.fn(async () => true),
            }),
        )!;
        scope.run(() =>
            presenter.createViewState({
                disabled: false,
                externalError: null,
                open: dialogOpen,
                setOpen: (open) => {
                    dialogOpen.value = open;
                },
            }),
        );
        ocr.started.requestId = null;
        const run = presenter.runOcrForAgent({pageRange: 'all', languages: ['eng'], supersessionPolicy: 'replace-evb', open: false});
        await vi.waitFor(() => expect(ocr.started.requestId).not.toBeNull());
        const requestId = ocr.started.requestId!;
        emitComplete({requestId, success: false, outcome: 'no-pages-to-process', errors: [], diagnostics: [warning(2)]});
        await run;
        const report = presenter.getAgentOcrSnapshot().lastRun;
        expect(report).toMatchObject({requestId, outcome: 'no-pages-to-process', diagnostics: [warning(2)]});

        dialogOpen.value = false;
        await nextTick();
        dialogOpen.value = true;
        await nextTick();
        expect(presenter.getAgentOcrSnapshot().lastRun).toEqual(report);

        workingCopyPath.value = requireDocumentRef('browser://documents/ocr/other.pdf');
        await nextTick();
        expect(presenter.getAgentOcrSnapshot()).toMatchObject({lastRun: null, outcome: null});
    });

    it('passes up to 4 selected languages in Primary-first order to createSearchablePdf and exposes no toggleLanguage helper', async () => {
        const state = mountOcr();
        expect('toggleLanguage' in state).toBe(false);

        state.settings.value = {
            ...state.settings.value,
            selectedLanguages: ['eng', 'ell', 'heb', 'rus'],
        };

        const {run, requestId} = await startRun(state);
        expect(ocr.capability.createSearchablePdf).toHaveBeenCalledWith(
            documentRef,
            expect.objectContaining({languages: ['eng', 'ell', 'heb', 'rus']}),
            requestId,
            expect.any(Object),
        );
        emitComplete({requestId, success: false, outcome: 'no-pages-to-process', errors: [], diagnostics: []});
        await run;
    });

    it.each([
        {languages: [], label: 'empty selection'},
        {languages: ['hebx'], label: 'unsupported code'},
        {languages: [' eng '], label: 'untrimmed code'},
        {languages: ['eng', 'eng'], label: 'duplicate codes'},
        {languages: ['eng', 'rus', 'ell', 'heb', 'ara'], label: 'more than 4 languages'},
    ])('rejects $label via validateOcrLanguageSelection before entering run progress', async ({languages}) => {
        const state = mountOcr();
        state.settings.value = {
            ...state.settings.value,
            pageRange: 'all',
            selectedLanguages: languages,
        };

        await state.runOcr(1, 10, documentRef);

        expect(state.progress.value.isRunning).toBe(false);
        expect(state.activeRunSettings.value).toBeNull();
        expect(state.error.value).toBeTruthy();
        expect(ocr.capability.createSearchablePdf).not.toHaveBeenCalled();
    });
});
