import type {IPdfDocument} from '@app/types/pdfDocument';
import {uniq} from 'es-toolkit/array';
import {isAbortError} from '@contracts/isAbortError';
import {createRequestId} from '@contracts/shared';
import type {IOcrLanguage, TRequestId} from '@contracts/shared';
import type {TDocumentRef} from '@contracts/documentRef';
import type {
    IOcrCancelResult,
    IOcrErrorEnvelope,
    IOcrSearchablePdfOptions,
    IOcrDiagnostic,
    TOcrSearchablePdfPages,
} from '@contracts/electronApiOcr';
import {DEFAULT_OCR_RECOGNITION_OPTIONS} from '@contracts/electronApiOcr';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {IOcrCapability} from '@contracts/ocrPlatformFeature';
import {createDocxFromTextChunks} from '@app/utils/docxStreaming';
import {OCR_TIMEOUT_MS} from '@app/constants/timeouts';
import {BrowserLogger} from '@app/utils/browserLogger';
import {waitForVisualFrames} from '@app/utils/asyncHelpers';
import {
    MAX_OCR_RUN_REPORT_ITEMS,
    type IOcrRunReport,
    type IOcrUiProgress,
    type IOcrResults,
    type IOcrSettings,
} from '@app/utils/ocr/ocrTypes';
import {parseOcrPageSelection, type TOcrPageSelectionScope} from '@app/utils/ocr/parsePageRange';
import {hasRtlOcrLanguage} from '@app/utils/ocr/hasRtlOcrLanguage';
import {resolveOcrExportLanguages} from '@app/utils/ocr/resolveOcrExportLanguages';
import {JobCanceledError, JobTimeoutError, runJob, type IJobRun} from '@app/utils/jobs/runJob';
import {useOcrErrorLocalizer} from '@app/composables/useOcrErrorLocalizer';
import {getOcrCapability} from '@app/utils/getOcrCapability';
import {getErrorMessage} from '@app/utils/error';
import {exportTextAsDocx} from '@app/utils/exportTextAsDocx';
import {getDocumentFilesCapability} from '@app/utils/platformDocuments';

class OcrJobStartError extends Error {
    readonly errorEnvelope: IOcrErrorEnvelope | undefined;

    constructor(message: string, errorEnvelope?: IOcrErrorEnvelope) {
        super(message);
        this.name = 'OcrJobStartError';
        this.errorEnvelope = errorEnvelope;
    }
}

type TOcrCompleteResult = Parameters<IOcrCapability['onComplete']>[0] extends (result: infer TResult) => void ? TResult : never;

export const useOcr = () => {
    const {t} = useTypedI18n();
    const toast = useToast();
    const {localizeOcrError} = useOcrErrorLocalizer();

    const availableLanguages = ref<IOcrLanguage[]>([]);
    const languageLoadState = ref<'idle' | 'loading' | 'ready' | 'error'>('idle');
    const settings = ref<IOcrSettings>({
        pageRange: 'all',
        customRange: '',
        selectedLanguages: ['eng'],
        ...DEFAULT_OCR_RECOGNITION_OPTIONS,
        pageSegmentationMode: null,
        supersessionPolicy: 'replace-all',
    });
    const progress = ref<IOcrUiProgress>({
        isRunning: false,
        status: 'idle',
        phase: 'preparing',
        currentPage: 0,
        totalPages: 0,
        processedCount: 0,
        phaseProgress: null,
    });
    const results = ref<IOcrResults>({
        pages: new Map(),
        languages: [],
        completedAt: null,
        searchablePdfResult: null,
    });
    const error = ref<string | null>(null);
    const lastRunReport = ref<IOcrRunReport | null>(null);
    const isExporting = ref(false);

    const activeRunSettings = ref<IOcrSettings | null>(null);
    const lastCompletedRunSettings = ref<IOcrSettings | null>(null);

    let activeRun: IJobRun<TOcrCompleteResult, IOcrCancelResult> | null = null;
    let pendingRunToken: symbol | null = null;
    let cancelRequest: Promise<IOcrCancelResult> | null = null;
    let disposed = false;
    let activeDocxAbortController: AbortController | null = null;

    function cancelDocxExport() {
        activeDocxAbortController?.abort(new DOMException('DOCX export was canceled.', 'AbortError'));
    }

    function resetRunProgress(status: 'idle' | 'cancelled' = 'idle') {
        progress.value.isRunning = false;
        progress.value.status = status;
        activeRunSettings.value = null;
    }

    function releaseLateResult(result: TOcrCompleteResult) {
        BrowserLogger.debug('ocr', 'Terminal OCR result arrived after cancellation', {
            requestId: result.requestId,
            requiresCleanupAck: result.requiresCleanupAck === true,
        });
        if (result.requiresCleanupAck === true && result.pdfPath) {
            void getOcrCapability()
                .acknowledgeResultFile(result.requestId, result.pdfPath)
                .catch((ackError) => {
                    BrowserLogger.debug('ocr', 'Late canceled OCR cleanup acknowledgement failed', {
                        requestId: result.requestId,
                        error: getErrorMessage(ackError),
                    });
                });
        }
    }

    async function loadLanguages(surfaceError = true) {
        languageLoadState.value = 'loading';
        try {
            const languages = await getOcrCapability().getLanguages();
            if (!disposed) {
                availableLanguages.value = languages;
                languageLoadState.value = 'ready';
            }
        } catch (e) {
            if (!disposed) {
                languageLoadState.value = 'error';
            }
            if (!disposed && surfaceError) {
                error.value = localizeOcrError(e, 'errors.ocr.loadLanguages');
            }
        }
    }

    function cloneOcrSettings(source: IOcrSettings): IOcrSettings {
        return {
            pageRange: source.pageRange,
            customRange: source.customRange,
            selectedLanguages: [...source.selectedLanguages],
            qualityProfile: source.qualityProfile,
            preprocessingMode: source.preprocessingMode,
            pageSegmentationMode: source.pageSegmentationMode,
            supersessionPolicy: source.supersessionPolicy,
        };
    }

    function createRunSettingsSnapshot(source: IOcrSettings): IOcrSettings {
        return {
            pageRange: source.pageRange,
            customRange: source.customRange,
            selectedLanguages: uniq(source.selectedLanguages.map((language) => language.trim()).filter(Boolean)),
            qualityProfile: source.qualityProfile,
            preprocessingMode: source.preprocessingMode,
            pageSegmentationMode: source.pageSegmentationMode,
            supersessionPolicy: source.supersessionPolicy,
        };
    }

    function getDocxExportLanguages() {
        return resolveOcrExportLanguages(lastCompletedRunSettings.value, activeRunSettings.value, settings.value);
    }

    function getPageSelectionCount(selection: TOcrPageSelectionScope) {
        if (Array.isArray(selection)) {
            return selection.length;
        }
        if (selection.kind === 'all') {
            return selection.pageCount;
        }
        if (selection.kind === 'range') {
            return selection.lastPage - selection.firstPage + 1;
        }
        return selection.ranges.reduce((count, pageRange) => count + pageRange.lastPage - pageRange.firstPage + 1, 0);
    }

    function buildPageSelection(selection: TOcrPageSelectionScope, runSettings: IOcrSettings): TOcrSearchablePdfPages {
        const languages = [...runSettings.selectedLanguages];
        if (Array.isArray(selection)) {
            return selection.map((pageNumber) => ({
                pageNumber: requirePageNumber(pageNumber),
                languages,
            }));
        }
        if (selection.kind === 'all') {
            return {
                kind: 'all',
                pageCount: selection.pageCount,
                languages,
            };
        }
        if (selection.kind === 'range') {
            return {
                kind: 'range',
                firstPage: selection.firstPage,
                lastPage: selection.lastPage,
                languages,
            };
        }
        return {
            kind: 'ranges',
            ranges: selection.ranges.map((pageRange) => ({...pageRange})),
            languages,
        };
    }

    function getFirstSelectedPage(selection: TOcrPageSelectionScope) {
        if (Array.isArray(selection)) {
            return selection[0] ?? 1;
        }
        if (selection.kind === 'all') {
            return 1;
        }
        if (selection.kind === 'range') {
            return selection.firstPage;
        }
        return selection.ranges[0]?.firstPage ?? 1;
    }

    function getLastSelectedPage(selection: TOcrPageSelectionScope) {
        if (Array.isArray(selection)) {
            return selection.at(-1) ?? 0;
        }
        if (selection.kind === 'all') {
            return selection.pageCount;
        }
        if (selection.kind === 'range') {
            return selection.lastPage;
        }
        return selection.ranges.at(-1)?.lastPage ?? 0;
    }

    function beginRunProgress(selection: TOcrPageSelectionScope, runSettings: IOcrSettings) {
        activeRunSettings.value = cloneOcrSettings(runSettings);
        progress.value = {
            isRunning: true,
            status: 'running',
            phase: 'preparing',
            currentPage: getFirstSelectedPage(selection),
            totalPages: getPageSelectionCount(selection),
            processedCount: 0,
            phaseProgress: null,
        };
    }

    function applyProgress(p: Parameters<Parameters<IOcrCapability['onProgress']>[0]>[0]) {
        progress.value.phase = p.phase ?? 'processing';
        progress.value.modelDownload = p.modelDownload;
        progress.value.currentPage = p.currentPage;
        // The browser OCR job counts only the pages it recognizes, not the pages
        // whose own text it keeps; desktop progress counts every requested page.
        progress.value.totalPages = p.totalPages;
        progress.value.processedCount = p.processedCount;
        progress.value.phaseProgress = typeof p.phaseProgress === 'number' ? p.phaseProgress : null;
    }

    function buildSearchablePdfOptions(runSettings: IOcrSettings): IOcrSearchablePdfOptions {
        const options: IOcrSearchablePdfOptions = {
            qualityProfile: runSettings.qualityProfile,
            preprocessingMode: runSettings.preprocessingMode,
            supersessionPolicy: runSettings.supersessionPolicy,
            // Choosing replace-all in the popup is the user's acknowledgement.
            ...(runSettings.supersessionPolicy === 'replace-all' ? {replaceAllAcknowledged: true} : {}),
        };
        if (runSettings.pageSegmentationMode !== null) {
            options.pageSegmentationMode = runSettings.pageSegmentationMode;
        }
        return options;
    }

    function applyOcrResponseErrors(response: TOcrCompleteResult, requestId: TRequestId) {
        if (response.outcome === 'no-pages-to-process') {
            const descriptions = uniq(
                (response.diagnostics ?? [])
                    .filter((diagnostic) => diagnostic.severity === 'info')
                    .map(localizeOcrDiagnostic)
                    .filter((message): message is string => Boolean(message)),
            );
            BrowserLogger.info('ocr', 'OCR skipped; existing text was preserved', {
                requestId,
                outcome: response.outcome,
            });
            toast.add({
                color: 'info',
                title: t('ocr.noPagesToProcess'),
                ...(descriptions.length > 0 ? {description: descriptions.join('; ')} : {}),
            });
            return;
        }

        // A page whose own text the run kept is not a recognized one; say how many there were.
        const keptPages =
            response.diagnostics?.filter((diagnostic) => diagnostic.code === 'OCR_EXISTING_TEXT_SKIPPED' && diagnostic.severity === 'info')
                .length ?? 0;
        if (response.success && keptPages > 0) {
            toast.add({
                color: 'info',
                title: t('ocr.existingTextKept', {count: keptPages}),
            });
        }

        const diagnosticWarnings = response.diagnostics?.filter((diagnostic) => diagnostic.severity === 'warning') ?? [];
        if (response.errors.length === 0 && response.errorEnvelope === undefined && diagnosticWarnings.length === 0) {
            return;
        }

        const details = {
            requestId,
            success: response.success,
            errors: response.errors,
            errorCode: response.errorEnvelope?.code,
        };
        // Warnings alone, such as pages read without words, are an expected outcome.
        if (response.errorEnvelope?.code === 'OCR_INTERNAL_ERROR' || (response.errorEnvelope === undefined && response.errors.length > 0)) {
            BrowserLogger.error('ocr', 'OCR backend reported page failures', details, {code: 'RENDERER_OCR_BACKEND_FAILED'});
        } else {
            BrowserLogger.warn('ocr', 'OCR backend reported an expected outcome', details);
        }
        if (response.errorEnvelope !== undefined) {
            error.value = localizeOcrError(response.errorEnvelope, 'errors.ocr.createSearchablePdf');
            return;
        }

        // Page errors and warnings show together; neither hides the other.
        const localizedErrors = response.errors.map((err) => localizeOcrError(err, 'errors.ocr.createSearchablePdf'));
        const localizedWarnings = diagnosticWarnings.map((diagnostic) => localizeOcrDiagnostic(diagnostic) ?? diagnostic.message);
        error.value = uniq([...localizedErrors, ...localizedWarnings]).join('; ');
    }

    function recordRunReport(requestId: TRequestId, response: TOcrCompleteResult) {
        const errors = uniq(response.errors);
        const diagnostics = response.diagnostics ?? [];
        // What the backend dropped past its own bound, plus what this report leaves out.
        const omittedCount =
            (response.omittedCount ?? 0) +
            Math.max(0, errors.length - MAX_OCR_RUN_REPORT_ITEMS) +
            Math.max(0, diagnostics.length - MAX_OCR_RUN_REPORT_ITEMS);
        lastRunReport.value = {
            requestId,
            success: response.success,
            outcome: response.outcome ?? null,
            errorCode: response.errorEnvelope?.code ?? null,
            processedCount: progress.value.processedCount,
            totalPages: progress.value.totalPages,
            errors: errors.slice(0, MAX_OCR_RUN_REPORT_ITEMS),
            diagnostics: diagnostics.slice(0, MAX_OCR_RUN_REPORT_ITEMS),
            omittedCount,
        };
    }

    function localizeOcrDiagnostic(diagnostic: IOcrDiagnostic) {
        const params = {page: diagnostic.pageNumber ?? 0};
        switch (diagnostic.code) {
            case 'OCR_PREPROCESSING_UNAVAILABLE':
                return t('ocr.diagnostic.preprocessingUnavailable', params);
            case 'OCR_PREPROCESSING_FAILED':
                return t('ocr.diagnostic.preprocessingFailed', params);
            case 'OCR_PREPROCESSING_GEOMETRY_CHANGED':
                return t('ocr.diagnostic.preprocessingGeometryChanged', params);
            case 'OCR_SOURCE_DPI_LIMITED':
                return t('ocr.diagnostic.sourceDpiLimited', params);
            case 'OCR_EXISTING_TEXT_SKIPPED':
                return t('ocr.diagnostic.existingTextSkipped', params);
            case 'OCR_EARLY_PRINT_UNAVAILABLE':
                return t('ocr.diagnostic.earlyPrintUnavailable', params);
            case 'OCR_NO_TEXT_RECOGNIZED':
                return t('ocr.diagnostic.noTextRecognized', params);
        }
    }

    function storeOcrPdfResult(requestId: TRequestId, response: TOcrCompleteResult, runSettings: IOcrSettings) {
        if (!response.pdfPath) {
            throw new Error(t('errors.ocr.noPdfData'));
        }
        if (!response.sourceDocumentRevisionToken) {
            throw new Error(t('errors.ocr.noPdfData'));
        }

        BrowserLogger.debug('ocr', 'Storing OCR PDF result path', {
            requestId,
            path: response.pdfPath,
            sourceDocumentRevisionToken: response.sourceDocumentRevisionToken,
            requiresCleanupAck: response.requiresCleanupAck === true,
        });

        lastCompletedRunSettings.value = cloneOcrSettings(runSettings);
        results.value = {
            pages: new Map(),
            languages: [...runSettings.selectedLanguages],
            completedAt: Date.now(),
            searchablePdfResult: {
                requestId,
                pdfPath: response.pdfPath,
                sourceDocumentRevisionToken: response.sourceDocumentRevisionToken,
                requiresCleanupAck: response.requiresCleanupAck === true,
            },
        };
    }

    function logOcrRunFailure(requestId: TRequestId, caughtError: unknown) {
        const details = {
            requestId,
            error: getErrorMessage(caughtError),
        };
        if (caughtError instanceof OcrJobStartError && caughtError.errorEnvelope?.code !== 'OCR_INTERNAL_ERROR') {
            BrowserLogger.warn('ocr', 'OCR run was not started', details);
            return;
        }
        BrowserLogger.error('ocr', 'OCR run failed', details, {code: 'RENDERER_OCR_RUN_FAILED'});
    }

    function validateOcrRunRequest(
        selection: TOcrPageSelectionScope,
        workingCopyPath: TDocumentRef | null,
        runSettings: IOcrSettings,
    ): workingCopyPath is TDocumentRef {
        if (runSettings.selectedLanguages.length === 0) {
            error.value = t('errors.ocr.noLanguages');
            return false;
        }
        if (getPageSelectionCount(selection) === 0) {
            error.value = t('errors.ocr.noValidPages');
            return false;
        }
        if (!workingCopyPath) {
            error.value = t('errors.file.invalid');
            return false;
        }
        return true;
    }

    function getSelectedOcrPages(currentPage: number, totalPages: number, runSettings: IOcrSettings): TOcrPageSelectionScope {
        const selection = parseOcrPageSelection(runSettings.pageRange, runSettings.customRange, currentPage, totalPages);

        BrowserLogger.debug('ocr', 'Pages selected', {
            kind: Array.isArray(selection) ? 'pages' : selection.kind,
            count: getPageSelectionCount(selection),
            firstPage: getFirstSelectedPage(selection),
            lastPage: getLastSelectedPage(selection),
        });
        return selection;
    }

    function createOcrRequestId(selection: TOcrPageSelectionScope) {
        const requestId = createRequestId('ocr');
        BrowserLogger.info('ocr', 'Request created', {
            requestId,
            pages: getPageSelectionCount(selection),
        });
        return requestId;
    }

    function handleOcrResponse(requestId: TRequestId, response: TOcrCompleteResult, runSettings: IOcrSettings) {
        recordRunReport(requestId, response);
        applyOcrResponseErrors(response, requestId);

        if (response.outcome === 'no-pages-to-process') {
            return;
        }

        if (response.pdfPath) {
            storeOcrPdfResult(requestId, response, runSettings);
        } else if (response.success) {
            throw new Error(t('errors.ocr.noPdfData'));
        } else {
            if (error.value === null || error.value.length === 0) {
                error.value = t('errors.ocr.createSearchablePdf');
            }
        }
    }

    function startOcrJob(
        requestId: TRequestId,
        selection: TOcrPageSelectionScope,
        workingCopyPath: TDocumentRef,
        runSettings: IOcrSettings,
    ) {
        const ocr = getOcrCapability();
        return runJob(ocr, {
            requestId,
            inactivityTimeoutMs: OCR_TIMEOUT_MS,
            onProgress: applyProgress,
            releaseLateResult,
            start: async () => {
                const startResult = await ocr.createSearchablePdf(
                    workingCopyPath,
                    buildPageSelection(selection, runSettings),
                    requestId,
                    buildSearchablePdfOptions(runSettings),
                );
                BrowserLogger.debug('ocr', 'Job started', {
                    requestId,
                    ...startResult,
                });
                if (!startResult.started) {
                    throw new OcrJobStartError(
                        localizeOcrError(startResult.errorEnvelope ?? startResult.error, 'errors.ocr.start'),
                        startResult.errorEnvelope,
                    );
                }
            },
        });
    }

    async function runOcr(currentPage: number, totalPages: number, workingCopyPath: TDocumentRef | null = null) {
        BrowserLogger.debug('ocr', 'runOcr called', {
            currentPage,
            totalPages,
            workingCopyPath,
        });

        if (progress.value.isRunning || cancelRequest !== null) {
            BrowserLogger.debug('ocr', 'runOcr ignored; already running');
            return;
        }

        error.value = null;
        lastRunReport.value = null;
        const runSettings = createRunSettingsSnapshot(settings.value);
        const selection = getSelectedOcrPages(currentPage, totalPages, runSettings);
        clearResults();

        if (!validateOcrRunRequest(selection, workingCopyPath, runSettings)) {
            return;
        }

        const runToken = Symbol('ocr-run');
        pendingRunToken = runToken;
        beginRunProgress(selection, runSettings);
        await nextTick();
        await waitForVisualFrames({frames: 2});
        if (pendingRunToken !== runToken) {
            return;
        }
        pendingRunToken = null;

        const requestId = createOcrRequestId(selection);
        const run = startOcrJob(requestId, selection, workingCopyPath, runSettings);
        activeRun = run;
        try {
            const response = await run.result;
            BrowserLogger.debug('ocr', 'Backend response', {
                requestId,
                success: response.success,
                errors: response.errors,
            });
            handleOcrResponse(requestId, response, runSettings);
        } catch (e) {
            if (disposed || e instanceof JobCanceledError) {
                return;
            }
            logOcrRunFailure(requestId, e);
            if (e instanceof OcrJobStartError) {
                error.value = e.message;
                return;
            }
            error.value = e instanceof JobTimeoutError ? t('errors.ocr.timeout') : localizeOcrError(e, 'errors.ocr.createSearchablePdf');
        } finally {
            if (activeRun === run) {
                activeRun = null;
                resetRunProgress();
            }
            await loadLanguages(false);
        }
    }

    function cancelOcr(): Promise<IOcrCancelResult> {
        if (cancelRequest !== null) {
            return cancelRequest;
        }
        const run = activeRun;
        activeRun = null;
        pendingRunToken = null;
        if (!run) {
            resetRunProgress();
            return Promise.resolve({
                canceled: false,
                reason: 'not-found',
            });
        }

        BrowserLogger.info('ocr', 'Cancelling OCR');
        progress.value.status = 'cancel-requested';
        const request = run
            .cancel()
            .then(
                (cancelResult): IOcrCancelResult =>
                    cancelResult ?? {
                        canceled: false,
                        reason: 'not-found',
                    },
                (cancelError: unknown): IOcrCancelResult => ({
                    canceled: false,
                    reason: 'failed',
                    error: getErrorMessage(cancelError),
                }),
            )
            .then((cancelResult) => {
                error.value =
                    !cancelResult.canceled && cancelResult.reason === 'failed' ? (cancelResult.error ?? t('errors.ocr.cancel')) : null;
                resetRunProgress('cancelled');
                return cancelResult;
            })
            .finally(() => {
                cancelRequest = null;
            });
        cancelRequest = request;
        return request;
    }

    onScopeDispose(() => {
        disposed = true;
        cancelDocxExport();
        void cancelOcr();
    });

    function clearResults() {
        results.value = {
            pages: new Map(),
            languages: [],
            completedAt: null,
            searchablePdfResult: null,
        };
    }

    /** The finished run's report belongs to its document; another document starts without one. */
    function clearLastRunReport() {
        lastRunReport.value = null;
    }

    function clearRunSettingsHistory() {
        activeRunSettings.value = null;
        lastCompletedRunSettings.value = null;
    }

    function toggleLanguage(code: string, selected: boolean) {
        const selectedLanguages = selected ? [code] : settings.value.selectedLanguages.filter((languageCode) => languageCode !== code);

        settings.value = {
            ...settings.value,
            selectedLanguages,
        };
    }

    const hasResults = computed(() => results.value.searchablePdfResult !== null);

    const progressPercent = computed(() => {
        const download = progress.value.modelDownload;
        if (progress.value.phase === 'model-prep' && download) {
            return download.retrying ? null : Math.min(100, (100 * download.receivedBytes) / download.totalBytes);
        }
        if (progress.value.phase !== 'processing') {
            return progress.value.phaseProgress;
        }
        if (progress.value.totalPages === 0) {
            return 0;
        }
        return Math.round((progress.value.processedCount / progress.value.totalPages) * 100);
    });

    async function exportDocx(workingCopyPath: TDocumentRef | null, pdfDocument: IPdfDocument | null = null) {
        if (isExporting.value) {
            return false;
        }

        isExporting.value = true;
        error.value = null;
        const abortController = new AbortController();
        activeDocxAbortController = abortController;

        try {
            const selectedLanguages = getDocxExportLanguages();
            const documentRevisionToken = workingCopyPath
                ? ((
                      await getDocumentFilesCapability()
                          .getDocumentRevision(workingCopyPath)
                          .catch(() => null)
                  )?.token ?? null)
                : null;
            abortController.signal.throwIfAborted();
            return await exportTextAsDocx({
                workingCopyPath,
                documentRevisionToken,
                pdfDocument,
                signal: abortController.signal,
                hasRtl: hasRtlOcrLanguage(selectedLanguages),
                buildDocxChunks: createDocxFromTextChunks,
                t,
                toast,
                setError: (message) => {
                    if (!disposed) {
                        error.value = message;
                    }
                },
                localizeError: (e) => localizeOcrError(e, 'errors.ocr.exportDocx'),
            });
        } catch (e) {
            if (abortController.signal.aborted || isAbortError(e)) {
                return false;
            }
            throw e;
        } finally {
            if (activeDocxAbortController === abortController) {
                activeDocxAbortController = null;
                isExporting.value = false;
            }
        }
    }

    return {
        availableLanguages,
        languageLoadState,
        settings,
        activeRunSettings,
        lastCompletedRunSettings,
        progress,
        results,
        error,
        lastRunReport,
        isExporting,
        hasResults,
        progressPercent,
        loadLanguages,
        runOcr,
        cancelOcr,
        clearResults,
        clearLastRunReport,
        clearRunSettingsHistory,
        toggleLanguage,
        exportDocx,
        cancelDocxExport,
    };
};
