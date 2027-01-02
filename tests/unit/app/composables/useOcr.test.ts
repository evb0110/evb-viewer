import type * as TTypedI18nModule from '@app/composables/useTypedI18n';
import type * as TAsyncHelpersModule from '@app/utils/asyncHelpers';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { effectScope, ref, type EffectScope } from 'vue';
import type { IOcrCompleteResult, IOcrDiagnostic, IOcrProgress } from '@contracts/electronApiOcr';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TRequestId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';
import { MAX_OCR_RUN_REPORT_ITEMS } from '@app/utils/ocr/ocrTypes';
import { cast } from '@tests/helpers/cast';

const ocr = vi.hoisted(() => {
    const progressListeners = new Set<(progress: IOcrProgress) => void>();
    const completeListeners = new Set<(result: IOcrCompleteResult) => void>();
    const started: { requestId: TRequestId | null } = { requestId: null };
    return {
        progressListeners,
        completeListeners,
        started,
        capability: {
            getLanguages: vi.fn(async () => []),
            createSearchablePdf: vi.fn(async (_path: string, _pages: unknown, requestId: TRequestId) => {
                started.requestId = requestId;
                return { started: true, jobId: 'job-1', installed: [] };
            }),
            cancel: vi.fn(async () => ({ canceled: true })),
            acknowledgeResultFile: vi.fn(async () => ({ cleaned: true })),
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
    getPlatformAPI: () => ({ ocr: ocr.capability }),
}));
const browserLogger = vi.hoisted(() => ({ debug: vi.fn(), info: vi.fn(), warn: vi.fn(), error: vi.fn() }));

vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: browserLogger }));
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
const toastAdd = vi.hoisted(() => vi.fn());
vi.stubGlobal('useToast', () => ({ add: toastAdd }));

const { useOcr } = await import('@app/composables/useOcr');

const documentRef = requireDocumentRef('browser://documents/ocr/book.pdf');

function warning(pageNumber: number): IOcrDiagnostic {
    return {
        code: 'OCR_PREPROCESSING_FAILED',
        severity: 'warning',
        pageNumber: requirePageNumber(pageNumber),
        message: 'OCR preprocessing failed; using raw page render',
    };
}

function existingTextSkipped(pageNumber: number): IOcrDiagnostic {
    return {
        code: 'OCR_EXISTING_TEXT_SKIPPED',
        severity: 'info',
        pageNumber: requirePageNumber(pageNumber),
        message: `Skipped page ${pageNumber}: classified native-text under replace-all policy`,
    };
}

/** Starts a ten-page run and returns its request id once the backend has it. */
async function startRun(state: ReturnType<typeof useOcr>) {
    state.settings.value = { ...state.settings.value, pageRange: 'all' };
    ocr.started.requestId = null;
    const run = state.runOcr(1, 10, documentRef);
    await vi.waitFor(() => expect(ocr.started.requestId).not.toBeNull());
    return { run, requestId: ocr.started.requestId! };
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
        const { run, requestId } = await startRun(state);
        expect(state.progress.value.totalPages).toBe(10);

        // Six of the ten pages kept their own text: the backend recognizes four.
        emitProgress({ requestId, phase: 'processing', status: 'running', currentPage: 3, processedCount: 2, totalPages: 4 });
        expect(state.progress.value.totalPages).toBe(4);
        expect(state.progressPercent.value).toBe(50);

        emitProgress({ requestId, phase: 'processing', status: 'running', currentPage: 9, processedCount: 4, totalPages: 4 });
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
        // The page error and the preprocessing warning both show, a line each,
        // and neither claims the searchable PDF the run created failed.
        expect(state.error.value!.split('\n')).toEqual([
            'Page 7: Tesseract did not finish within its time limit',
            'ocr.diagnostic.preprocessingFailed:{"page":3}',
        ]);
    });

    it('settles the last backend stage when a run that created its PDF ends', async () => {
        const state = mountOcr();
        const { run, requestId } = await startRun(state);
        emitProgress({
            requestId,
            phase: 'indexing',
            status: 'running',
            currentPage: 10,
            processedCount: 10,
            totalPages: 10,
            phaseProgress: 100,
        });
        expect(state.progress.value.phase).toBe('indexing');

        emitComplete({
            requestId,
            success: true,
            pdfPath: requireDocumentRef('browser://documents/ocr/book.pdf#ocr-result=1'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('drt1:browser:doc:1'),
            resultSha256: 'a'.repeat(64),
            requiresCleanupAck: true,
            errors: ['Scheduled pages 1-10: existing-text probe was unavailable under replace-all policy'],
            diagnostics: [],
        });
        await run;

        expect(state.progress.value).toMatchObject({ isRunning: false, status: 'idle', phase: null });
        expect(state.error.value).toBe('Scheduled pages 1-10: existing-text probe was unavailable under replace-all policy');
    });

    it('says creating the searchable PDF failed only for a run that did not create it', async () => {
        const state = mountOcr();
        const failed = await startRun(state);
        emitComplete({ requestId: failed.requestId, success: false, errors: ['Page 2: failed'], diagnostics: [] });
        await failed.run;
        expect(state.error.value).toBe('errors.ocr.createSearchablePdf: Page 2: failed');
        expect(state.progress.value.phase).toBeNull();

        const rejected = await startRun(state);
        emitComplete({
            requestId: rejected.requestId,
            success: false,
            errors: [],
            errorEnvelope: {
                code: 'OCR_WORKER_UNAVAILABLE',
                message: 'Worker exited',
                retryable: true,
                details: { timestamp: requireEpochMs(1234) },
            },
            diagnostics: [],
        });
        await rejected.run;
        expect(state.error.value).toBe('errors.ocr.errorCode.workerUnavailable: Worker exited');
    });

    it('keeps a bounded number of errors and diagnostics and counts the rest', async () => {
        const state = mountOcr();
        const { run, requestId } = await startRun(state);
        const errors = Array.from({ length: MAX_OCR_RUN_REPORT_ITEMS + 70 }, (_, index) => `Page ${index + 1}: failed`);
        const diagnostics = Array.from({ length: MAX_OCR_RUN_REPORT_ITEMS + 20 }, (_, index) => warning(index + 1));
        emitComplete({ requestId, success: false, errors, diagnostics });
        await run;

        const report = state.lastRunReport.value!;
        expect(report.errors).toEqual(errors.slice(0, MAX_OCR_RUN_REPORT_ITEMS));
        expect(report.diagnostics).toHaveLength(MAX_OCR_RUN_REPORT_ITEMS);
        expect(report.omittedCount).toBe(90);

        // A new run starts without the last run's report.
        const next = await startRun(state);
        expect(state.lastRunReport.value).toBeNull();
        emitComplete({ requestId: next.requestId, success: false, outcome: 'no-pages-to-process', errors: [], diagnostics: [] });
        await next.run;
        expect(state.lastRunReport.value?.outcome).toBe('no-pages-to-process');
    });

    // The completion the desktop job manager sends when every page read without words.
    // The engine calls a truly empty page information, and a page with marks a warning.
    it.each(['info', 'warning'] as const)('tells the user a page kept its text when OCR read no words on it (%s)', async (severity) => {
        const state = mountOcr();
        const { run, requestId } = await startRun(state);
        emitComplete({
            requestId,
            success: false,
            errors: [],
            diagnostics: [
                {
                    code: 'OCR_NO_TEXT_RECOGNIZED',
                    severity,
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

    it('does not warn about blank pages in a run that recognized text on other pages', async () => {
        const state = mountOcr();
        const { run, requestId } = await startRun(state);
        emitComplete({
            requestId,
            success: true,
            pdfPath: requireDocumentRef('browser://documents/ocr/book.pdf#ocr-result=1'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('drt1:browser:doc:1'),
            resultSha256: 'a'.repeat(64),
            requiresCleanupAck: true,
            errors: [],
            diagnostics: [2, 26].map((page) => ({
                code: 'OCR_NO_TEXT_RECOGNIZED' as const,
                severity: 'warning' as const,
                pageNumber: requirePageNumber(page),
                message: 'No text was recognized on the page; it keeps its existing text layer',
            })),
        });
        await run;

        expect(state.error.value).toBeNull();
        expect(browserLogger.warn).not.toHaveBeenCalled();
        expect(state.lastRunReport.value?.diagnostics).toHaveLength(2);
    });

    it('summarizes multi-page no-pages-to-process runs as a count and keeps a single-page notice specific', async () => {
        const state = mountOcr();

        const multi = await startRun(state);
        emitComplete({
            requestId: multi.requestId,
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: Array.from({ length: 198 }, (_, index) => existingTextSkipped(index + 1)),
        });
        await multi.run;
        expect(toastAdd).toHaveBeenLastCalledWith({
            color: 'info',
            title: 'ocr.noPagesToProcess',
            description: 'ocr.existingTextKept:{"count":198}',
        });

        const capped = await startRun(state);
        emitComplete({
            requestId: capped.requestId,
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: [existingTextSkipped(1), existingTextSkipped(2)],
            omittedCount: 15,
        });
        await capped.run;
        expect(toastAdd).toHaveBeenLastCalledWith({
            color: 'info',
            title: 'ocr.noPagesToProcess',
            description: 'ocr.existingTextKept:{"count":17}',
        });

        const single = await startRun(state);
        emitComplete({
            requestId: single.requestId,
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: [existingTextSkipped(6)],
        });
        await single.run;
        expect(toastAdd).toHaveBeenLastCalledWith({
            color: 'info',
            title: 'ocr.noPagesToProcess',
            description: 'ocr.diagnostic.existingTextSkipped:{"page":6}',
        });

        const empty = await startRun(state);
        emitComplete({
            requestId: empty.requestId,
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: [],
        });
        await empty.run;
        expect(toastAdd).toHaveBeenLastCalledWith({
            color: 'info',
            title: 'ocr.noPagesToProcess',
        });
    });

    it('tracks model download counters and retains the bounded report of each run', async () => {
        ocr.capability.getLanguages.mockResolvedValue(cast([{ code: 'eng', script: 'latin', direction: 'ltr', modelState: 'missing' }]));
        const state = mountOcr();
        state.settings.value = {
            ...state.settings.value,
            pageRange: 'all',
            selectedLanguages: ['eng'],
            supersessionPolicy: 'replace-evb',
        };
        const startRun = async () => {
            ocr.started.requestId = null;
            const run = state.runOcr(1, 10, documentRef);
            await vi.waitFor(() => expect(ocr.started.requestId).not.toBeNull());
            return { run, requestId: ocr.started.requestId! };
        };

        // A partly failed run: the model downloads, one page fails, one warns.
        const first = await startRun();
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
        expect(state.progress.value).toMatchObject({ isRunning: true, phase: 'model-prep', modelDownload });
        expect(state.lastRunReport.value).toBeNull();
        emitProgress({
            requestId: first.requestId,
            phase: 'processing',
            status: 'running',
            currentPage: 9,
            processedCount: 3,
            totalPages: 3,
        });
        expect(state.progress.value.modelDownload).toBeUndefined();
        const errors = Array.from({ length: MAX_OCR_RUN_REPORT_ITEMS + 2 }, (_, index) => `Page ${index + 1}: failed`);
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
        await first.run;
        expect(state.progress.value).toMatchObject({ isRunning: false, modelDownload: undefined });
        expect(state.lastRunReport.value).toMatchObject({
            requestId: first.requestId,
            success: true,
            outcome: null,
            processedCount: 3,
            totalPages: 3,
            errors: errors.slice(0, MAX_OCR_RUN_REPORT_ITEMS),
            diagnostics: [warning(3)],
            omittedCount: 2,
        });

        // The next run starts without the last report and ends with its own: every page blank.
        const second = await startRun();
        expect(state.lastRunReport.value).toBeNull();
        emitComplete({ requestId: second.requestId, success: false, outcome: 'no-pages-to-process', errors: [], diagnostics: [] });
        await second.run;
        expect(state.lastRunReport.value).toMatchObject({
            requestId: second.requestId,
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: [],
            omittedCount: 0,
        });
    });

    it('passes up to 4 selected languages in Primary-first order to createSearchablePdf and exposes no toggleLanguage helper', async () => {
        const state = mountOcr();
        expect('toggleLanguage' in state).toBe(false);

        state.settings.value = {
            ...state.settings.value,
            selectedLanguages: ['eng', 'ell', 'heb', 'rus'],
        };

        const { run, requestId } = await startRun(state);
        expect(ocr.capability.createSearchablePdf).toHaveBeenCalledWith(
            documentRef,
            expect.objectContaining({ languages: ['eng', 'ell', 'heb', 'rus'] }),
            requestId,
            expect.any(Object),
        );
        emitComplete({ requestId, success: false, outcome: 'no-pages-to-process', errors: [], diagnostics: [] });
        await run;
    });

    it.each([
        { languages: [], label: 'empty selection' },
        { languages: ['hebx'], label: 'unsupported code' },
        { languages: [' eng '], label: 'untrimmed code' },
        { languages: ['eng', 'eng'], label: 'duplicate codes' },
        { languages: ['eng', 'rus', 'ell', 'heb', 'ara'], label: 'more than 4 languages' },
    ])('rejects $label via validateOcrLanguageSelection before entering run progress', async ({ languages }) => {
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

    it('keeps waiting for a partial result when cancel reports stopping and announces the stopped page count', async () => {
        ocr.capability.cancel.mockResolvedValueOnce({ canceled: true, stopping: true } as { canceled: boolean });
        const state = mountOcr();
        const { run, requestId } = await startRun(state);

        const cancelResult = await state.cancelOcr();
        expect(cancelResult).toEqual({ canceled: true, stopping: true });
        expect(state.progress.value.isRunning).toBe(true);
        expect(state.progress.value.status).toBe('cancel-requested');

        emitProgress({ requestId, phase: 'stopping', status: 'running', currentPage: 0, processedCount: 1, totalPages: 3 });
        expect(state.progress.value.phase).toBe('stopping');

        emitComplete({
            requestId,
            success: true,
            pdfPath: requireDocumentRef('browser://documents/ocr/book.pdf#ocr-result=stopped'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('drt1:browser:doc:1'),
            resultSha256: 'e'.repeat(64),
            requiresCleanupAck: true,
            errors: [],
            stopped: { done: 1, total: 3 },
        });
        await run;

        expect(state.results.value.searchablePdfResult?.pdfPath).toBe('browser://documents/ocr/book.pdf#ocr-result=stopped');
        expect(toastAdd).toHaveBeenCalledWith({
            color: 'info',
            title: 'ocr.stopped:{"done":1,"total":3}',
        });
        expect(state.progress.value.isRunning).toBe(false);
    });
});
