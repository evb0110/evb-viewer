import { tryOnScopeDispose } from '@vueuse/core';
import { useBrowserToolPanelPrewarm } from '@app/composables/useBrowserToolPanelPrewarm';
import type {
    IPdfOptimizeCandidateResult,
    IPdfOptimizeDraftSample,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizeProgress,
    IPdfOptimizeResult,
} from '@contracts/electronApiDocuments';
import { PDF_OPTIMIZE_PREVIEW_MAX_BYTES } from '@contracts/electronApiDocuments';
import { isStaleRevisionError } from '@contracts/documentMutationErrors';
import type { IPdfOptimizeDraft, TPdfOptimizeDraftOptions } from '@app/types/pdfOptimizeDraft';
import { createPdfOptimizeDraftEncoder } from './pdfOptimizeDraftEncoder';
import { createRequestId } from '@contracts/shared';
import type { TRequestId } from '@contracts/shared';
import { resolvePdfOptimizeSettings } from '@pdf-core/pdfOptimization';
import { getDocumentMenuCapability } from '@app/utils/platformDocuments';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getDocumentRefBaseName } from '@app/utils/documentRef';
import { createSavedFileActions, REVEAL_TOAST_DURATION_MS } from '@app/utils/revealSavedFileInFolder';
import { getErrorMessage } from '@app/utils/error';
import { formatBytes } from '@app/utils/formatters';
import type {
    IOptimizedPdfCandidateSession,
    useWorkspaceSaveService,
} from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';

type TOptimizeSaveService = Pick<
    ReturnType<typeof useWorkspaceSaveService>,
    | 'canSave'
    | 'optimizeDraftSource'
    | 'optimizeCandidateEditGeneration'
    | 'capturePdfOptimizeDraftSample'
    | 'isOptimizedPdfCandidateCurrent'
    | 'inspectPdfForOptimization'
    | 'prepareOptimizedPdfCandidate'
    | 'cancelPdfOptimize'
    | 'discardOptimizedPdfCandidate'
    | 'renderOptimizedPdfPreviewPair'
    | 'saveOptimizedPdfCandidate'
>;

/** Why Optimize refuses a document: rewriting it would end what makes it one. */
export type TPdfOptimizeIneligibleReason = 'signed' | 'encrypted' | 'xfa';

export interface IPdfOptimizeDialogInspection {
    status: 'idle' | 'loading' | 'ready' | 'ineligible' | 'error';
    data: IPdfOptimizeInspection | null;
    ineligibleReason: TPdfOptimizeIneligibleReason | null;
    pdfaLevel: string | null;
}

/** A one-click change to the settings that may get a smaller copy. */
export type TPdfOptimizeSuggestion = 'switchToHighQuality' | 'disableLinearize' | 'openCustom';

export interface IPdfOptimizeDialogNotice {
    kind: 'notSmaller' | 'invalid' | 'documentChanged' | 'failed';
    title: string;
    message: string;
    suggestion: TPdfOptimizeSuggestion | null;
    /** The settings the notice is about; null when it holds for any. */
    options: IPdfOptimizeOptions | null;
}

export interface IPdfOptimizeSizeSummary {
    original: string;
    optimized: string;
    /** The reduction with its percent sign: `70%`, or `<1%` for any smaller copy under one percent. */
    percent: string;
}

/** A lossy preset under this share of image bytes has little to work on. */
const MOSTLY_TEXT_IMAGE_SHARE = 0.4;
const IDLE_INSPECTION: IPdfOptimizeDialogInspection = {
    status: 'idle',
    data: null,
    ineligibleReason: null,
    pdfaLevel: null,
};

/**
 * The reduction from `originalBytes` to `optimizedBytes`, as the dialog shows
 * it. A copy that saves under one percent says `<1%` rather than rounding up
 * to a saving it did not make.
 */
export function formatPdfOptimizeReduction(originalBytes: number, optimizedBytes: number) {
    if (originalBytes <= 0 || optimizedBytes >= originalBytes) {
        return '0%';
    }
    const percent = (1 - optimizedBytes / originalBytes) * 100;
    return percent < 1 ? '<1%' : `${Math.min(99, Math.round(percent))}%`;
}

/** Reads which kind of document Optimize refused from the platform's refusal. */
export function readPdfOptimizeIneligibleReason(error: unknown): TPdfOptimizeIneligibleReason | null {
    const match = /Optimize PDF does not rewrite an? ([^:]+?) PDF:/u.exec(getErrorMessage(error));
    if (!match?.[1]) {
        return null;
    }
    const kind = match[1].toLowerCase();
    if (kind === 'signed') {
        return 'signed';
    }
    if (kind === 'encrypted') {
        return 'encrypted';
    }
    if (kind === 'xfa') {
        return 'xfa';
    }
    return null;
}

/** Reads the declared PDF/A level when Optimize refused a PDF/A archive without opt-in removal. */
export function readPdfOptimizePdfaRefusalLevel(error: unknown): string | null {
    const match = /Optimize PDF does not rewrite an? (PDF\/A[^:]*?) PDF:/iu.exec(getErrorMessage(error));
    return match?.[1] ?? null;
}

function imageByteShare(inspection: IPdfOptimizeInspection) {
    const { bytesBreakdown } = inspection;
    const images =
        bytesBreakdown.jpegImages + bytesBreakdown.flateOrRawImages + bytesBreakdown.monochromeImages + bytesBreakdown.otherImages;
    const total = images + bytesBreakdown.fonts + bytesBreakdown.contentStreams + bytesBreakdown.thumbnails + bytesBreakdown.other;
    return total > 0 ? images / total : 0;
}

type TDraftSource = NonNullable<TOptimizeSaveService['optimizeDraftSource']['value']>;
interface IDraftIntent {
    id: number;
    options: TPdfOptimizeDraftOptions;
}
interface IDraftWork {
    generation: number;
    source: TDraftSource;
    pageNumber: number;
    editGeneration: number;
    editState: string | null;
    controller: AbortController;
    sample: Promise<{
        original: IPdfOptimizeDraftSample;
        encode: ReturnType<typeof createPdfOptimizeDraftEncoder>;
    } | null>;
    pending: IDraftIntent | null;
    running: boolean;
}

export const useDocumentWorkspaceOptimizeDialog = (saveService: TOptimizeSaveService, readEditState: () => string | null) => {
    const { t, locale } = useTypedI18n();
    const toast = useToast();
    const optimizeDialogOpen = ref(false);
    const presentedDialogCount = ref(0);
    const isDialogPresented = computed(() => presentedDialogCount.value > 0);
    const optimizeInspection = shallowRef<IPdfOptimizeDialogInspection>(IDLE_INSPECTION);
    const optimizeCandidate = shallowRef<IOptimizedPdfCandidateSession | null>(null);
    const optimizeProgress = shallowRef<IPdfOptimizeProgress | null>(null);
    const optimizeRequestId = ref<TRequestId | null>(null);
    const isOptimizeDialogCancelling = ref(false);
    const isOptimizeDialogSaving = ref(false);
    const optimizeNotice = shallowRef<IPdfOptimizeDialogNotice | null>(null);
    const isOptimizeDialogRunning = computed(() => optimizeRequestId.value !== null);
    useBrowserToolPanelPrewarm('optimize', () => optimizeDialogOpen.value || isOptimizeDialogRunning.value);
    // Each session is a generation; work an earlier one started lands nowhere.
    // Hiding the dialog keeps the session, so a reveal shows the same run and
    // the dialog keeps its own form state.
    const optimizeSession = ref(0);
    const optimizeDraft = shallowRef<IPdfOptimizeDraft | null>(null);
    let inspectedDraftSource: TDraftSource | null = null;
    let draftIntent = 0;
    let draftWork: IDraftWork | null = null;

    function sizesOf(originalBytes: number | null, optimizedBytes: number | null): IPdfOptimizeSizeSummary | null {
        if (originalBytes === null || optimizedBytes === null) {
            return null;
        }
        return {
            original: formatBytes(originalBytes, {
                t,
                locale: locale.value,
            }),
            optimized: formatBytes(optimizedBytes, {
                t,
                locale: locale.value,
            }),
            percent: formatPdfOptimizeReduction(originalBytes, optimizedBytes),
        };
    }

    const optimizeReadySizes = computed(() => {
        const candidate = optimizeCandidate.value?.candidate;
        return candidate ? sizesOf(candidate.originalBytes, candidate.optimizedBytes) : null;
    });

    function dropCandidate() {
        const session = optimizeCandidate.value;
        optimizeCandidate.value = null;
        if (session) {
            saveService.discardOptimizedPdfCandidate(session.candidate.candidateId);
        }
    }

    function documentChangedNotice(): IPdfOptimizeDialogNotice {
        return {
            kind: 'documentChanged',
            title: t('optimizePdf.notice.documentChangedTitle'),
            message: t('optimizePdf.notice.documentChanged'),
            suggestion: null,
            options: null,
        };
    }

    function clearDraft() {
        draftIntent += 1;
        const work = draftWork;
        draftWork = null;
        if (work) {
            work.pending = null;
            work.controller.abort();
        }
        optimizeDraft.value = null;
    }

    function draftSourceCurrent(work: IDraftWork) {
        return (
            saveService.optimizeDraftSource.value === work.source &&
            saveService.optimizeCandidateEditGeneration.value === work.editGeneration &&
            readEditState() === work.editState
        );
    }

    function canPublishDraft(work: IDraftWork, intent: IDraftIntent) {
        return (
            optimizeSession.value === work.generation &&
            draftIntent === intent.id &&
            !work.controller.signal.aborted &&
            draftSourceCurrent(work)
        );
    }

    function publishDraftFailure(work: IDraftWork, intent: IDraftIntent, error: unknown) {
        if (!canPublishDraft(work, intent)) {
            return;
        }
        if (isStaleRevisionError(error)) {
            inspectedDraftSource = null;
            clearDraft();
            optimizeNotice.value = documentChangedNotice();
            return;
        }
        BrowserLogger.warn('workspace', 'Could not render an Optimize PDF draft', { error });
        optimizeDraft.value = { pageNumber: work.pageNumber, status: 'unavailable', frame: null };
    }

    async function runDraft(work: IDraftWork) {
        work.running = true;
        try {
            const sample = await work.sample;
            while (work.pending && !work.controller.signal.aborted) {
                const intent = work.pending;
                work.pending = null;
                try {
                    const jpeg = await sample?.encode(intent.options);
                    if (!canPublishDraft(work, intent)) {
                        continue;
                    }
                    const frame =
                        sample && jpeg && sample.original.png.byteLength + jpeg.byteLength <= PDF_OPTIMIZE_PREVIEW_MAX_BYTES
                            ? { sample: sample.original, jpeg }
                            : null;
                    optimizeDraft.value = { pageNumber: work.pageNumber, status: frame ? 'ready' : 'unavailable', frame };
                } catch (error) {
                    publishDraftFailure(work, intent, error);
                }
            }
        } catch (error) {
            // All pending qualities share this source capture, including a capture refusal.
            if (work.pending) {
                publishDraftFailure(work, work.pending, error);
                work.pending = null;
            }
        } finally {
            work.running = false;
        }
    }

    function handleOptimizeDraftOptions(options: TPdfOptimizeDraftOptions | null) {
        if (!options) {
            clearDraft();
            return;
        }
        const inspection = optimizeInspection.value.data;
        const source = saveService.optimizeDraftSource.value;
        if (
            !optimizeDialogOpen.value ||
            !source ||
            source !== inspectedDraftSource ||
            optimizeInspection.value.status !== 'ready' ||
            !inspection?.pageCount ||
            optimizeCandidate.value ||
            isOptimizeDialogRunning.value ||
            isOptimizeDialogSaving.value
        ) {
            return;
        }
        const samplePage = inspection.samplePageNumber;
        const pageNumber = samplePage && samplePage >= 1 && samplePage <= inspection.pageCount ? samplePage : 1;
        if (!draftWork) {
            const controller = new AbortController();
            const { signal } = controller;
            draftWork = {
                generation: optimizeSession.value,
                source,
                pageNumber,
                editGeneration: saveService.optimizeCandidateEditGeneration.value,
                editState: readEditState(),
                controller,
                sample: saveService
                    .capturePdfOptimizeDraftSample(source, pageNumber, signal)
                    .then((original) =>
                        original && !signal.aborted ? { original, encode: createPdfOptimizeDraftEncoder(original, signal) } : null,
                    ),
                pending: null,
                running: false,
            };
        }
        draftWork.pending = { id: ++draftIntent, options };
        // The last frame of this page stays under the loading indicator until the new quality replaces it.
        const shown = optimizeDraft.value;
        optimizeDraft.value = { pageNumber, status: 'loading', frame: shown?.pageNumber === pageNumber ? shown.frame : null };
        if (optimizeNotice.value?.kind === 'documentChanged') {
            optimizeNotice.value = null;
        }
        if (!draftWork.running) {
            void runDraft(draftWork);
        }
    }

    watch(
        () => optimizeDraft.value !== null && draftWork !== null && !draftSourceCurrent(draftWork),
        (stale) => {
            if (stale) {
                clearDraft();
                optimizeNotice.value = documentChangedNotice();
            }
        },
        { flush: 'sync' },
    );

    async function loadInspection(generation: number) {
        optimizeInspection.value = {
            status: 'loading',
            data: null,
            ineligibleReason: null,
            pdfaLevel: null,
        };
        const source = saveService.optimizeDraftSource.value;
        try {
            const data = await saveService.inspectPdfForOptimization();
            if (generation !== optimizeSession.value) {
                return;
            }
            inspectedDraftSource = data && source === saveService.optimizeDraftSource.value ? source : null;
            optimizeInspection.value = data
                ? {
                      status: 'ready',
                      data,
                      ineligibleReason: null,
                      pdfaLevel: data.pdfaLevel ?? null,
                  }
                : {
                      status: 'error',
                      data: null,
                      ineligibleReason: null,
                      pdfaLevel: null,
                  };
        } catch (error) {
            if (generation !== optimizeSession.value) {
                return;
            }
            const ineligibleReason = readPdfOptimizeIneligibleReason(error);
            const pdfaLevel = ineligibleReason ? null : readPdfOptimizePdfaRefusalLevel(error);
            if (!ineligibleReason && !pdfaLevel) {
                BrowserLogger.warn('workspace', 'Optimize PDF could not inspect the document', { error });
            }
            optimizeInspection.value = {
                status: ineligibleReason ? 'ineligible' : 'error',
                data: null,
                ineligibleReason,
                pdfaLevel,
            };
        }
    }

    function resetDialogState() {
        optimizeSession.value += 1;
        inspectedDraftSource = null;
        clearDraft();
        // A run the closed dialog started ends there; its late result lands nowhere.
        if (optimizeRequestId.value !== null) {
            saveService.cancelPdfOptimize(optimizeRequestId.value);
            optimizeRequestId.value = null;
            isOptimizeDialogCancelling.value = false;
        }
        dropCandidate();
        optimizeProgress.value = null;
        optimizeNotice.value = null;
        optimizeInspection.value = IDLE_INSPECTION;
    }

    /**
     * A run, its candidate or its outcome outlives a hidden dialog; reopening
     * shows it. Nothing else holds state across a close.
     */
    function hasLiveSession() {
        return optimizeRequestId.value !== null || optimizeCandidate.value !== null || optimizeNotice.value !== null;
    }

    /**
     * The one way to show the dialog. A live session is revealed as it is; only
     * an idle one starts over with a fresh inspection.
     */
    function openOptimizeDialog() {
        if (optimizeDialogOpen.value || hasLiveSession()) {
            optimizeDialogOpen.value = true;
            return true;
        }
        resetDialogState();
        optimizeDialogOpen.value = true;
        void loadInspection(optimizeSession.value);
        return true;
    }

    function adjustDialogPresentedCount(delta: 1 | -1) {
        presentedDialogCount.value = Math.max(0, presentedDialogCount.value + delta);
    }

    /** Hiding keeps any running or just-settled session intact for Details. */
    function handleHideOptimizeDialog() {
        if (isOptimizeDialogSaving.value) {
            return;
        }
        optimizeDialogOpen.value = false;
    }

    function handleOptimizeDialogOpenChange(value: boolean) {
        if (value === optimizeDialogOpen.value) {
            return;
        }
        if (value) {
            openOptimizeDialog();
            return;
        }
        // The copy is being written; desktop's own Save dialog is still open.
        // The dialog offers no way to close meanwhile.
        if (isOptimizeDialogSaving.value) {
            return;
        }
        optimizeDialogOpen.value = false;
        // A hidden run keeps going in the pane's activity row; only its Cancel ends it.
        if (!isOptimizeDialogRunning.value) {
            resetDialogState();
        }
    }

    /** Why a run made no candidate, and what to try instead. */
    function describeDeclined(result: Exclude<IPdfOptimizeCandidateResult, { outcome: 'ready' }>, options: IPdfOptimizeOptions) {
        if (result.outcome === 'invalid') {
            return {
                kind: 'invalid',
                title: t('optimizePdf.notice.invalidTitle'),
                message: t('optimizePdf.notice.invalid'),
                suggestion: null,
                options,
            } satisfies IPdfOptimizeDialogNotice;
        }
        const settings = resolvePdfOptimizeSettings(options);
        const inspection = optimizeInspection.value.data;
        const sizes = sizesOf(result.originalBytes, result.optimizedBytes);
        const notice = (message: string, suggestion: TPdfOptimizeSuggestion | null): IPdfOptimizeDialogNotice => ({
            kind: 'notSmaller',
            title: t('optimizePdf.notice.notSmallerTitle'),
            message,
            suggestion,
            options,
        });
        if (settings.linearize) {
            return notice(t('optimizePdf.notice.linearize'), 'disableLinearize');
        }
        if (settings.mode === 'lossless') {
            return inspection === null || inspection.imageSummary.imageCount > 0
                ? notice(t('optimizePdf.notice.losslessNothing'), 'switchToHighQuality')
                : notice(t('optimizePdf.notice.alreadyCompact'), null);
        }
        if (inspection && imageByteShare(inspection) < MOSTLY_TEXT_IMAGE_SHARE) {
            return notice(t('optimizePdf.notice.mostlyText'), null);
        }
        const maxImageDpi = inspection?.imageSummary.maxDpi ?? null;
        if (maxImageDpi !== null && settings.maxDpi !== null && maxImageDpi <= settings.maxDpi) {
            return notice(t('optimizePdf.notice.imagesAlreadyLow', { dpi: settings.maxDpi }), 'openCustom');
        }
        // With no page re-encoded, the candidate is a structural rewrite of the
        // same content; its size says nothing useful.
        return notice(
            result.optimizedPages && sizes ? t('optimizePdf.notice.notSmallerSizes', sizes) : t('optimizePdf.notice.alreadyCompact'),
            'openCustom',
        );
    }

    async function handleOptimizeDialogSubmit(options: IPdfOptimizeOptions) {
        if (isOptimizeDialogRunning.value || isOptimizeDialogSaving.value || optimizeInspection.value.status === 'ineligible') {
            return;
        }
        clearDraft();
        dropCandidate();
        const generation = optimizeSession.value;
        const requestId = createRequestId('pdf-optimize');
        optimizeRequestId.value = requestId;
        isOptimizeDialogCancelling.value = false;
        optimizeNotice.value = null;
        optimizeProgress.value = {
            requestId,
            preset: options.preset,
            phase: 'preparing',
            processed: 0,
            total: 1,
            percent: 0,
        };
        try {
            const outcome = await saveService.prepareOptimizedPdfCandidate(options, requestId);
            if (generation !== optimizeSession.value) {
                if (outcome.status === 'ready') {
                    saveService.discardOptimizedPdfCandidate(outcome.session.candidate.candidateId);
                }
                return;
            }
            switch (outcome.status) {
                case 'ready':
                    optimizeCandidate.value = outcome.session;
                    break;
                case 'declined':
                    optimizeNotice.value = describeDeclined(outcome.result, options);
                    break;
                case 'stale':
                    optimizeNotice.value = documentChangedNotice();
                    break;
                case 'unavailable':
                    optimizeNotice.value = {
                        kind: 'failed',
                        title: t('optimizePdf.notice.failedTitle'),
                        message: t('optimizePdf.notice.unavailable'),
                        suggestion: null,
                        options: null,
                    };
                    break;
                case 'cancelled':
                    break;
            }
        } catch (error) {
            if (generation !== optimizeSession.value) {
                return;
            }
            const ineligibleReason = readPdfOptimizeIneligibleReason(error);
            if (ineligibleReason) {
                optimizeInspection.value = {
                    status: 'ineligible',
                    data: optimizeInspection.value.data,
                    ineligibleReason,
                    pdfaLevel: null,
                };
                return;
            }
            const pdfaLevel = readPdfOptimizePdfaRefusalLevel(error);
            if (pdfaLevel) {
                optimizeInspection.value = {
                    ...optimizeInspection.value,
                    pdfaLevel,
                };
                return;
            }
            BrowserLogger.warn('workspace', 'Optimize PDF could not prepare an optimized copy', { error });
            optimizeNotice.value = {
                kind: 'failed',
                title: t('optimizePdf.notice.failedTitle'),
                message: t('optimizePdf.notice.failed'),
                suggestion: null,
                options,
            };
        } finally {
            if (optimizeRequestId.value === requestId) {
                optimizeRequestId.value = null;
                optimizeProgress.value = null;
                isOptimizeDialogCancelling.value = false;
            }
        }
    }

    function handleCancelOptimize() {
        const requestId = optimizeRequestId.value;
        if (requestId === null || isOptimizeDialogCancelling.value) {
            return;
        }
        isOptimizeDialogCancelling.value = true;
        saveService.cancelPdfOptimize(requestId);
    }

    /** Back to the settings; the candidate is dropped. */
    function handleAdjustOptimizeSettings() {
        if (isOptimizeDialogSaving.value) {
            return;
        }
        optimizeNotice.value = null;
        dropCandidate();
    }

    function loadOptimizePreview(pageNumber: number) {
        const session = optimizeCandidate.value;
        return session ? saveService.renderOptimizedPdfPreviewPair(session, pageNumber) : Promise.resolve(null);
    }

    function announceSaved(result: IPdfOptimizeResult, adoptionFailed: boolean) {
        const sizes = sizesOf(result.originalBytes, result.optimizedBytes);
        const actions = createSavedFileActions(result.path, {
            t,
            toast,
            logScope: 'workspace',
            logMessage: 'Optimized-PDF reveal failed',
        });
        if (adoptionFailed) {
            toast.add({
                color: 'warning',
                title: t('optimizePdf.adoptionFailedTitle'),
                description: t('optimizePdf.adoptionFailedDescription', { name: getDocumentRefBaseName(result.path) ?? '' }),
                ...(actions ? { duration: REVEAL_TOAST_DURATION_MS, actions } : {}),
            });
            return;
        }
        toast.add({
            color: 'success',
            title: t('optimizePdf.successTitle'),
            ...(sizes ? { description: t('optimizePdf.savedSizes', sizes) } : {}),
            ...(actions ? { duration: REVEAL_TOAST_DURATION_MS, actions } : {}),
        });
    }

    /**
     * Saves the ready candidate. Runs synchronously up to the platform call so
     * the browser's picker opens inside the Save Copy click.
     */
    function handleSaveOptimizedCopy() {
        const session = optimizeCandidate.value;
        if (!session || isOptimizeDialogSaving.value) {
            return;
        }
        const generation = optimizeSession.value;
        optimizeNotice.value = null;
        isOptimizeDialogSaving.value = true;
        const saving = saveService.saveOptimizedPdfCandidate(session);
        void (async () => {
            try {
                const outcome = await saving;
                if (generation !== optimizeSession.value) {
                    return;
                }
                switch (outcome.outcome) {
                    case 'saved':
                        // The platform removed the saved candidate.
                        optimizeCandidate.value = null;
                        optimizeDialogOpen.value = false;
                        resetDialogState();
                        announceSaved(outcome.result, outcome.adoptionFailed);
                        break;
                    case 'stale':
                        dropCandidate();
                        optimizeNotice.value = documentChangedNotice();
                        break;
                    case 'failed':
                        if (!saveService.isOptimizedPdfCandidateCurrent(session)) {
                            dropCandidate();
                        }
                        break;
                    case 'cancelled':
                    case 'busy':
                        break;
                }
            } catch (error) {
                BrowserLogger.warn('workspace', 'Saving the optimized PDF copy failed', { error });
                if (generation === optimizeSession.value) {
                    optimizeNotice.value = {
                        kind: 'failed',
                        title: t('optimizePdf.notice.failedTitle'),
                        message: t('optimizePdf.notice.failed'),
                        suggestion: null,
                        options: null,
                    };
                }
            } finally {
                // The dialog cannot close while saving, so this save is still its own.
                isOptimizeDialogSaving.value = false;
            }
        })();
    }

    // An edit, a save or another document makes the candidate describe bytes
    // the reader no longer has; it goes, and the dialog says why.
    watch(
        () => {
            const session = optimizeCandidate.value;
            return session !== null && !isOptimizeDialogSaving.value && !saveService.isOptimizedPdfCandidateCurrent(session);
        },
        (stale) => {
            if (stale) {
                dropCandidate();
                optimizeNotice.value = documentChangedNotice();
            }
        },
    );

    const unsubscribeProgress =
        typeof window !== 'undefined'
            ? getDocumentMenuCapability().onPdfOptimizeProgress((progress) => {
                  if (progress.requestId === optimizeRequestId.value) {
                      optimizeProgress.value = progress;
                  }
              })
            : null;
    tryOnScopeDispose(() => {
        unsubscribeProgress?.();
        resetDialogState();
    });

    return {
        adjustDialogPresentedCount,
        handleAdjustOptimizeSettings,
        handleCancelOptimize,
        handleHideOptimizeDialog,
        handleOptimizeDialogOpenChange,
        handleOptimizeDialogSubmit,
        handleOptimizeDraftOptions,
        handleSaveOptimizedCopy,
        hasUnsavedChanges: saveService.canSave,
        isDialogPresented,
        isOptimizeDialogCancelling,
        isOptimizeDialogRunning,
        isOptimizeDialogSaving,
        loadOptimizePreview,
        openOptimizeDialog,
        optimizeCandidate,
        optimizeDialogOpen,
        optimizeDraft,
        optimizeInspection,
        optimizeNotice,
        optimizeProgress,
        optimizeReadySizes,
        optimizeSession,
    };
};
