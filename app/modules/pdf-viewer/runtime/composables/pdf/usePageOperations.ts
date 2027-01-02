import { getErrorMessage } from '@app/utils/error';
import type { Ref } from 'vue';
import { clamp } from 'es-toolkit/math';
import type { ICropMargins } from '@app/types/crop';
import type { TDocumentOperationKind } from '@app/types/documentOperationKind';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo, TDocumentCommitReceipt } from '@contracts/documentRevision';
import { createRequestId, type TRequestId } from '@contracts/shared';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type {
    IPageIdentityDelta,
    IPageOpsMetadataSnapshot,
    IPageOpsCommittedResult,
    IPageOpsExtractResult,
    IPageOpsMutationOptions,
    IPageOpsResult,
    TPageOpsPageSelection,
} from '@contracts/electronApiPageOps';
import type { IPageMoveRangeSegment, TPageMoveOperation, TPageSelection } from '@pdf-core/pdfPageSelection';
import {
    createExplicitPageSelection,
    createPageMoveRanges,
    iteratePageSelectionRanges,
    materializePageSelection,
    pageMoveRangesSelectedPageCount,
    pageSelectionCount,
} from '@pdf-core/pdfPageSelection';
import { normalizeSelectedPageNumbers } from '@app/utils/pdfPageSelection';
import { collectPageIdentityDeltaInvalidatedPages } from '@app/modules/pdf-viewer/runtime/composables/pdf/collectPageIdentityDeltaInvalidatedPages';
import type { TTranslationKey } from '@i18n-app';
import { useFailureToast } from '@app/composables/useFailureToast';
import { BrowserLogger } from '@app/utils/browserLogger';
import { captureRendererFailure } from '@app/utils/failureReporter';
import { getDocumentOpenCapability, getPageOpsCapability } from '@app/utils/platformDocuments';
import { runWithoutDocumentOperationLease } from '@app/utils/runWithoutDocumentOperationLease';

type TPageOpsRotation = 90 | 180 | 270;
const MAX_PAGE_OP_SELECTION_RANGES = 100_000;
type TPageOpsAnyResult = IPageOpsResult | IPageOpsExtractResult;
type TPageOperationRunner<TResult extends TPageOpsAnyResult> = (path: TDocumentRef) => Promise<TResult>;
type TPageOperationSuccess<TResult extends TPageOpsAnyResult> = (result: TResult) => boolean;

interface IPageOperationBatchProgress {
    processed: number;
    total: number;
    percent: number;
    elapsedMs: number;
    estimatedRemainingMs: number | null;
}

type TPageOperationErrorKey = Extract<
    TTranslationKey,
    | 'errors.pageOps.delete'
    | 'errors.pageOps.extract'
    | 'errors.pageOps.rotate'
    | 'errors.pageOps.insert'
    | 'errors.pageOps.insertFile'
    | 'errors.pageOps.reorder'
    | 'errors.pageOps.crop'
    | 'errors.pageOps.removeCrop'
>;

type TPageOperationStalePhase = 'before-run' | 'history-baseline' | 'after-run' | 'reload' | 'after-success';

type TPageOperationBlockedReason = 'missing-working-copy' | 'operation-in-progress' | 'empty-selection' | 'delete-all' | 'preflight';

type TPageOperationOutcome<TResult extends TPageOpsAnyResult = TPageOpsAnyResult> =
    | {
          status: 'succeeded';
          result: TResult;
      }
    | {
          status: 'blocked';
          reason: TPageOperationBlockedReason;
      }
    | {
          status: 'canceled';
          result?: TResult;
      }
    | {
          status: 'stale';
          phase: TPageOperationStalePhase;
      }
    | {
          status: 'failed';
          error: string;
          result?: TResult;
      };

/**
 * `canceling`: the operation stops and the document stays as it was.
 * `finishing`: it was already writing its result, which lands normally.
 */
export type TPageOperationCancelState = 'idle' | 'canceling' | 'finishing';

function didPageOperationSucceed(outcome: TPageOperationOutcome, onCommitted?: TDocumentCommitReceipt) {
    if (outcome.status !== 'succeeded') {
        return false;
    }
    if ('documentRevision' in outcome.result) {
        onCommitted?.(outcome.result.documentRevision.token);
    }
    return true;
}

function buildPageMetadataSnapshot(source: {
    pageLabels?: readonly string[] | null | undefined;
    pageLabelRanges?: readonly IPdfPageLabelRange[] | undefined;
    pageLabelsResolved?: boolean | undefined;
    bookmarks?: readonly IPdfBookmarkEntry[] | undefined;
    bookmarksResolved?: boolean | undefined;
    untitledBookmarkLabel: string;
}): IPageOpsMetadataSnapshot | undefined {
    if (source.pageLabels === undefined && source.pageLabelRanges === undefined && source.bookmarks === undefined) {
        return undefined;
    }
    return {
        ...(source.pageLabelsResolved === false || source.pageLabels === undefined
            ? {}
            : { pageLabels: source.pageLabels ? [...source.pageLabels] : null }),
        ...(source.pageLabelsResolved === false || source.pageLabelRanges === undefined
            ? {}
            : { pageLabelRanges: structuredClone(source.pageLabelRanges) }),
        ...(source.bookmarksResolved === false || source.bookmarks === undefined ? {} : { bookmarks: structuredClone(source.bookmarks) }),
        untitledBookmarkLabel: source.untitledBookmarkLabel,
    };
}

export const usePageOperations = (deps: {
    workingCopyPath: Ref<TDocumentRef | null>;
    /** The document's revision; a committed operation adopts the revision it wrote. */
    documentRevisionInfo?: Ref<IDocumentRevisionInfo | null>;
    pageLabels?: Ref<string[] | null>;
    pageLabelRanges?: Ref<IPdfPageLabelRange[]>;
    pageLabelsResolved?: Ref<boolean>;
    whenPageLabelsSettled?: () => Promise<void>;
    bookmarkItems?: Ref<IPdfBookmarkEntry[]>;
    bookmarksResolved?: Ref<boolean>;
    ensureHistoryBaselineForMutation: () => Promise<boolean>;
    saveAnnotationsForPageMutation?: () => Promise<boolean>;
    reloadWorkingCopyIntoHistory: (opts?: { pageIdentityDelta?: IPageIdentityDelta }) => Promise<boolean>;
    resetSearchCache: () => void;
    ensureWorkingCopyFreshForRead?: () => Promise<boolean>;
    confirmUnencryptedExtract?: () => Promise<boolean>;
    runWithDocumentOperationLease?: <T>(kind: TDocumentOperationKind, operation: () => Promise<T>) => Promise<T>;
    preparePageMutationRevisionSwap?: (input: { result: IPageOpsCommittedResult; invalidatedPages: number[] }) => void | Promise<void>;
}) => {
    const { t } = useTypedI18n();
    const { reportRuntimeError } = useRuntimeErrorReports();
    const { presentNoticeToast } = useFailureToast();
    const {
        workingCopyPath,
        documentRevisionInfo,
        pageLabels,
        pageLabelRanges,
        pageLabelsResolved,
        whenPageLabelsSettled,
        bookmarkItems,
        bookmarksResolved,
        ensureHistoryBaselineForMutation,
        saveAnnotationsForPageMutation,
        reloadWorkingCopyIntoHistory,
        resetSearchCache,
        ensureWorkingCopyFreshForRead,
        runWithDocumentOperationLease = runWithoutDocumentOperationLease,
        preparePageMutationRevisionSwap,
    } = deps;

    const isOperationInProgress = ref(false);
    const error = ref<string | null>(null);
    const batchProgress = shallowRef<IPageOperationBatchProgress | null>(null);
    const lastOutcome = shallowRef<TPageOperationOutcome | null>(null);
    const cancelState = ref<TPageOperationCancelState>('idle');
    const activeOperationPath = shallowRef<TDocumentRef | null>(null);
    let cancelRequested = false;
    let runDispatched = false;
    const canCancelOperation = computed(
        () => activeOperationPath.value !== null && typeof getPageOpsCapability().cancelActive === 'function',
    );

    async function cancelActiveOperation() {
        const path = activeOperationPath.value;
        const cancelActive = getPageOpsCapability().cancelActive;
        if (!path || !cancelActive || cancelState.value !== 'idle') {
            return;
        }
        // Checked again before the operation is sent, so a cancel during the
        // preparation steps stops it without asking the main process.
        cancelRequested = true;
        cancelState.value = 'canceling';
        try {
            const result = await cancelActive(path);
            if (activeOperationPath.value !== path || result.canceled > 0) {
                return;
            }
            if (result.committing > 0 || runDispatched) {
                cancelState.value = 'finishing';
            }
        } catch (cancelError) {
            BrowserLogger.warn('page-ops', 'Failed to cancel the page operation', { error: cancelError });
            if (activeOperationPath.value === path && runDispatched) {
                cancelState.value = 'finishing';
            }
        }
    }

    function recordOutcome<TResult extends TPageOpsAnyResult>(outcome: TPageOperationOutcome<TResult>) {
        lastOutcome.value = outcome;
        return outcome;
    }

    function isCanceledResult(result: TPageOpsAnyResult) {
        return 'canceled' in result && result.canceled === true;
    }

    function capturePageMutationOptions(): IPageOpsMutationOptions | undefined {
        const token = documentRevisionInfo?.value?.token;
        const metadataSnapshot = buildPageMetadataSnapshot({
            pageLabels: pageLabels?.value,
            pageLabelRanges: pageLabelRanges?.value,
            pageLabelsResolved: pageLabelsResolved?.value,
            bookmarks: bookmarkItems?.value,
            bookmarksResolved: bookmarksResolved?.value,
            untitledBookmarkLabel: t('bookmarks.untitled', undefined),
        });
        if (!token && !metadataSnapshot) {
            return undefined;
        }
        return {
            ...(token ? { expectedDocumentRevisionToken: token } : {}),
            ...(metadataSnapshot ? { metadataSnapshot } : {}),
        };
    }

    async function ensurePageLabelsResolvedForMutation() {
        await whenPageLabelsSettled?.();
        if (pageLabelsResolved?.value === false) {
            throw new Error(t('errors.pageOps.prepare', undefined));
        }
        return true;
    }

    async function ensurePageLabelsAndWorkingCopyFresh() {
        return (await ensurePageLabelsResolvedForMutation()) && ((await ensureWorkingCopyFreshForRead?.()) ?? true);
    }

    function runDeletePageOp(
        path: TDocumentRef,
        pages: TPageOpsPageSelection,
        totalPages: number,
        mutationOptions?: IPageOpsMutationOptions,
    ) {
        return getPageOpsCapability().delete(path, pages, totalPages, mutationOptions);
    }

    function runDeletePageRangesOp(
        path: TDocumentRef,
        ranges: IPageMoveRangeSegment[],
        totalPages: number,
        mutationOptions?: IPageOpsMutationOptions,
    ) {
        return getPageOpsCapability().deleteRanges(path, ranges, totalPages, mutationOptions);
    }

    function runRotatePageOp(
        path: TDocumentRef,
        pages: TPageOpsPageSelection,
        totalPages: number,
        angle: TPageOpsRotation,
        mutationOptions?: IPageOpsMutationOptions,
    ) {
        return getPageOpsCapability().rotate(path, pages, totalPages, angle, mutationOptions);
    }

    function runInsertPageOp(path: TDocumentRef, totalPages: number, afterPage: number, mutationOptions?: IPageOpsMutationOptions) {
        return mutationOptions
            ? getPageOpsCapability().insert(path, totalPages, afterPage, mutationOptions)
            : getPageOpsCapability().insert(path, totalPages, afterPage);
    }

    function runInsertFilePageOp(
        path: TDocumentRef,
        totalPages: number,
        afterPage: number,
        sourcePaths: TDocumentRef[],
        requestId: TRequestId | undefined,
        mutationOptions?: IPageOpsMutationOptions,
    ) {
        return mutationOptions
            ? getPageOpsCapability().insertFile(path, totalPages, afterPage, sourcePaths, requestId, mutationOptions)
            : getPageOpsCapability().insertFile(path, totalPages, afterPage, sourcePaths, requestId);
    }

    function runReorderPageOp(path: TDocumentRef, newOrder: number[], mutationOptions?: IPageOpsMutationOptions) {
        return mutationOptions
            ? getPageOpsCapability().reorder(path, newOrder, mutationOptions)
            : getPageOpsCapability().reorder(path, newOrder);
    }

    function runMovePageOp(path: TDocumentRef, move: TPageMoveOperation, mutationOptions?: IPageOpsMutationOptions) {
        if ('ranges' in move) {
            return mutationOptions
                ? getPageOpsCapability().moveRanges(path, move.ranges, move.insertAt, move.pageCount, mutationOptions)
                : getPageOpsCapability().moveRanges(path, move.ranges, move.insertAt, move.pageCount);
        }
        return mutationOptions
            ? getPageOpsCapability().move(path, move.startPage, move.endPage, move.insertAt, move.pageCount, mutationOptions)
            : getPageOpsCapability().move(path, move.startPage, move.endPage, move.insertAt, move.pageCount);
    }

    function runCropPageOp(
        path: TDocumentRef,
        pages: TPageOpsPageSelection,
        totalPages: number,
        margins: ICropMargins,
        mutationOptions?: IPageOpsMutationOptions,
    ) {
        return mutationOptions
            ? getPageOpsCapability().crop(path, pages, totalPages, margins, mutationOptions)
            : getPageOpsCapability().crop(path, pages, totalPages, margins);
    }

    function runRemoveCropPageOp(
        path: TDocumentRef,
        pages: TPageOpsPageSelection,
        totalPages: number,
        mutationOptions?: IPageOpsMutationOptions,
    ) {
        return mutationOptions
            ? getPageOpsCapability().removeCrop(path, pages, totalPages, mutationOptions)
            : getPageOpsCapability().removeCrop(path, pages, totalPages);
    }

    function toPageOpsSelection(pages: number[] | TPageSelection): TPageOpsPageSelection {
        if (Array.isArray(pages)) {
            return [...pages];
        }
        const ranges: IPageMoveRangeSegment[] = [];
        for (const range of iteratePageSelectionRanges(pages)) {
            if (ranges.length >= MAX_PAGE_OP_SELECTION_RANGES) {
                throw new Error(`Page operation selections support at most ${MAX_PAGE_OP_SELECTION_RANGES} ranges`);
            }
            ranges.push(range);
        }
        return {
            pageCount: pages.pageCount,
            ranges,
        };
    }

    function getFallbackAffectedPages(pages: number[] | TPageSelection) {
        return Array.isArray(pages) ? [...pages] : materializePageSelection(pages);
    }

    function getFirstAffectedPage(pages: number[] | TPageSelection) {
        if (Array.isArray(pages)) {
            return pages.reduce((first, page) => Math.min(first, page), Number.MAX_SAFE_INTEGER);
        }
        for (const range of iteratePageSelectionRanges(pages)) {
            return range.startPage;
        }
        return 1;
    }

    function getPageRange(firstPage: number, lastPage: number, totalPages: number) {
        const start = Math.max(1, Math.min(totalPages, Math.trunc(firstPage)));
        const end = Math.max(start, Math.min(totalPages, Math.trunc(lastPage)));
        return Array.from({ length: Math.max(0, end - start + 1) }, (_, index) => start + index);
    }

    function getPageTail(firstPage: number, totalPages: number) {
        return getPageRange(firstPage, totalPages, totalPages);
    }

    function getMoveFallbackAffectedPages(move: TPageMoveOperation) {
        const ranges: readonly IPageMoveRangeSegment[] =
            'ranges' in move
                ? move.ranges
                : [
                      {
                          startPage: move.startPage,
                          endPage: move.endPage,
                      },
                  ];
        const firstSourcePage = ranges.reduce((first, range) => Math.min(first, range.startPage), Number.MAX_SAFE_INTEGER);
        const lastSourcePage = ranges.reduce((last, range) => Math.max(last, range.endPage), 1);
        return getPageRange(Math.min(firstSourcePage, move.insertAt + 1), Math.max(lastSourcePage, move.insertAt), move.pageCount);
    }

    async function runOperationDetailed<TResult extends TPageOpsAnyResult>(options: {
        operationName: string;
        errorKey: TPageOperationErrorKey;
        run: TPageOperationRunner<TResult>;
        beforeRun?: () => boolean | Promise<boolean>;
        shouldReload?: boolean;
        fallbackAffectedPages?: readonly number[] | ((result: TResult) => readonly number[]);
        isSuccessful?: TPageOperationSuccess<TResult>;
        onSuccess?: (result: TResult) => Promise<void> | void;
    }) {
        const path = workingCopyPath.value;
        if (!path) {
            return recordOutcome<TResult>({
                status: 'blocked',
                reason: 'missing-working-copy',
            });
        }
        if (isOperationInProgress.value) {
            BrowserLogger.warn('page-ops', 'Skipped overlapping page operation request', { operationName: options.operationName });
            return recordOutcome<TResult>({
                status: 'blocked',
                reason: 'operation-in-progress',
            });
        }

        isOperationInProgress.value = true;
        error.value = null;
        activeOperationPath.value = path;
        cancelRequested = false;
        runDispatched = false;
        cancelState.value = 'idle';

        try {
            return await runWithDocumentOperationLease('page-operation', async () => {
                if (workingCopyPath.value !== path || cancelRequested) {
                    return recordOutcome<TResult>(
                        cancelRequested
                            ? { status: 'canceled' }
                            : {
                                  status: 'stale',
                                  phase: 'before-run',
                              },
                    );
                }
                // Refuse unknown metadata before annotation preparation writes.
                for (const [phase, prepare] of [
                    ['before-run', options.beforeRun],
                    ['before-run', options.shouldReload ? saveAnnotationsForPageMutation : undefined],
                    ['history-baseline', options.shouldReload ? ensureHistoryBaselineForMutation : undefined],
                ] as const) {
                    if (!prepare) {
                        continue;
                    }
                    const didPrepare = await prepare();
                    if (workingCopyPath.value !== path) {
                        return recordOutcome<TResult>({
                            status: 'stale',
                            phase,
                        });
                    }
                    if (cancelRequested) {
                        return recordOutcome<TResult>({ status: 'canceled' });
                    }
                    if (!didPrepare) {
                        if (phase === 'history-baseline') {
                            throw new Error(t('errors.pageOps.prepare', undefined));
                        }
                        // Annotation preparation owns its failure report and
                        // can also defer an edit that is still being saved.
                        return recordOutcome<TResult>({
                            status: 'blocked',
                            reason: 'preflight',
                        });
                    }
                }
                runDispatched = true;
                const result = await options.run(path);
                const isSuccessful = options.isSuccessful ?? ((apiResult) => apiResult.success);
                if (!isSuccessful(result)) {
                    if (isCanceledResult(result)) {
                        return recordOutcome({
                            status: 'canceled',
                            result,
                        });
                    }
                    return recordOutcome({
                        status: 'failed',
                        error: t(options.errorKey, undefined),
                        result,
                    });
                }

                if (workingCopyPath.value !== path) {
                    return recordOutcome<TResult>({
                        status: 'stale',
                        phase: 'after-run',
                    });
                }

                // A successful mutation names the revision it committed.
                const committed: TPageOpsAnyResult = result;
                if (options.shouldReload && 'documentRevision' in committed) {
                    const fallbackAffectedPages =
                        typeof options.fallbackAffectedPages === 'function'
                            ? options.fallbackAffectedPages(result)
                            : options.fallbackAffectedPages;
                    const invalidatedPages = collectPageIdentityDeltaInvalidatedPages(committed.pageIdentityDelta, fallbackAffectedPages);
                    try {
                        await preparePageMutationRevisionSwap?.({
                            result: committed,
                            invalidatedPages,
                        });
                    } catch (prepareError) {
                        BrowserLogger.warn('page-ops', 'Could not preserve the viewer surface for a page mutation reload', {
                            error: prepareError,
                            operationName: options.operationName,
                        });
                    }
                    if (documentRevisionInfo) {
                        documentRevisionInfo.value = committed.documentRevision;
                    }
                    resetSearchCache();
                    const didReload = await reloadWorkingCopyIntoHistory({
                        ...(committed.pageIdentityDelta ? { pageIdentityDelta: committed.pageIdentityDelta } : {}),
                    });
                    if (!didReload || workingCopyPath.value !== path) {
                        return recordOutcome<TResult>({
                            status: 'stale',
                            phase: 'reload',
                        });
                    }
                }

                if (workingCopyPath.value !== path) {
                    return recordOutcome<TResult>({
                        status: 'stale',
                        phase: 'after-success',
                    });
                }
                await options.onSuccess?.(result);
                if ('losses' in committed && committed.losses?.length) {
                    const extract = options.operationName === 'extractPages';
                    const [title = '', ...rest] = committed.losses.map((k) =>
                        t(extract && k === 'pageOps.signatureRemoved' ? 'pageOps.rewrittenSignatures' : k),
                    );
                    presentNoticeToast({ tone: 'warning', title, ...(rest.length ? { description: rest.join(' ') } : {}) });
                }

                return recordOutcome({
                    status: 'succeeded',
                    result,
                });
            });
        } catch (e) {
            const errorMessage = t(options.errorKey, undefined);
            const message = 'PDF page operation failed';
            const data = { operationName: options.operationName, error: e };
            const receipt = captureRendererFailure({
                code: 'RENDERER_PDF_PAGE_OPERATION_FAILED',
                local: { source: 'page-ops', message, cause: e, data },
            });
            const failure = BrowserLogger.error('page-ops', message, data, receipt);
            reportRuntimeError({
                failure,
                title: errorMessage,
                ...(!runDispatched ? { description: t('errors.pageOps.prepare', undefined) } : {}),
                technicalDetails: getErrorMessage(e),
            });
            error.value = errorMessage;
            return recordOutcome<TResult>({
                status: 'failed',
                error: errorMessage,
            });
        } finally {
            isOperationInProgress.value = false;
            activeOperationPath.value = null;
            cancelRequested = false;
            runDispatched = false;
            cancelState.value = 'idle';
        }
    }

    function blockOperation(reason: 'empty-selection' | 'delete-all') {
        recordOutcome({
            status: 'blocked',
            reason,
        });
        return false;
    }

    function normalizeSelectionForTotalPages(pages: number[] | TPageSelection, totalPages: number): TPageSelection | null {
        if (!Array.isArray(pages)) {
            return pageSelectionCount(pages) > 0 ? pages : null;
        }
        const normalized = normalizeSelectedPageNumbers(pages, totalPages);
        return normalized.length > 0 ? createExplicitPageSelection(totalPages, normalized) : null;
    }

    function toNormalizedPageOpsSelection(pages: number[] | TPageSelection, selection: TPageSelection): TPageOpsPageSelection {
        return Array.isArray(pages) ? materializePageSelection(selection) : toPageOpsSelection(selection);
    }

    async function deletePages(pages: number[] | TPageSelection, totalPages: number, onCommitted?: TDocumentCommitReceipt) {
        const selection = normalizeSelectionForTotalPages(pages, totalPages);
        if (!selection) {
            return blockOperation('empty-selection');
        }
        if (pageSelectionCount(selection) >= totalPages) {
            error.value = t('errors.pageOps.deleteAll');
            return blockOperation('delete-all');
        }

        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'deletePages',
                errorKey: 'errors.pageOps.delete',
                shouldReload: true,
                fallbackAffectedPages: getPageTail(getFirstAffectedPage(selection), totalPages),
                beforeRun: ensurePageLabelsResolvedForMutation,
                run: (path) =>
                    runDeletePageOp(path, toNormalizedPageOpsSelection(pages, selection), totalPages, capturePageMutationOptions()),
            }),
            onCommitted,
        );
    }

    async function deletePageRanges(ranges: IPageMoveRangeSegment[], totalPages: number, onCommitted?: TDocumentCommitReceipt) {
        const clampedRanges = ranges.flatMap((range): IPageMoveRangeSegment[] => {
            if (!Number.isFinite(range.startPage) || !Number.isFinite(range.endPage)) {
                return [];
            }
            const startPage = Math.max(1, Math.trunc(range.startPage));
            const endPage = Math.min(totalPages, Math.trunc(range.endPage));
            return startPage <= endPage ? [{ startPage, endPage }] : [];
        });
        if (clampedRanges.length === 0 || totalPages <= 0) {
            return blockOperation('empty-selection');
        }
        const normalized = createPageMoveRanges(totalPages, clampedRanges, 0);
        if (pageMoveRangesSelectedPageCount(normalized) >= totalPages) {
            error.value = t('errors.pageOps.deleteAll');
            return blockOperation('delete-all');
        }

        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'deletePageRanges',
                errorKey: 'errors.pageOps.delete',
                shouldReload: true,
                fallbackAffectedPages: getPageTail(normalized.ranges[0]?.startPage ?? 1, totalPages),
                beforeRun: ensurePageLabelsResolvedForMutation,
                run: (path) => runDeletePageRangesOp(path, [...normalized.ranges], totalPages, capturePageMutationOptions()),
            }),
            onCommitted,
        );
    }

    /** `onExtracted` receives the new document, for the view that asked to open it. */
    async function extractPages(pages: number[] | TPageSelection, onExtracted?: (path: TDocumentRef) => Promise<void> | void) {
        const normalizedPages = Array.isArray(pages) ? normalizeSelectedPageNumbers(pages, Number.MAX_SAFE_INTEGER) : pages;
        const selectedPageCount = Array.isArray(normalizedPages) ? normalizedPages.length : pageSelectionCount(normalizedPages);
        if (selectedPageCount === 0) {
            return blockOperation('empty-selection');
        }

        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'extractPages',
                errorKey: 'errors.pageOps.extract',
                beforeRun: async () => ((await deps.confirmUnencryptedExtract?.()) ?? true) && ensurePageLabelsAndWorkingCopyFresh(),
                run: (path) => getPageOpsCapability().extract(path, toPageOpsSelection(normalizedPages)),
                isSuccessful: (result) => result.success && !result.canceled,
                onSuccess: async (result) => {
                    if (result.destPath) {
                        await onExtracted?.(result.destPath);
                    }
                },
            }),
        );
    }

    async function rotatePages(
        pages: number[] | TPageSelection,
        totalPages: number,
        angle: TPageOpsRotation,
        onCommitted?: TDocumentCommitReceipt,
    ) {
        const selection = normalizeSelectionForTotalPages(pages, totalPages);
        if (!selection) {
            return blockOperation('empty-selection');
        }

        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'rotatePages',
                errorKey: 'errors.pageOps.rotate',
                shouldReload: true,
                fallbackAffectedPages: getFallbackAffectedPages(selection),
                run: (path) =>
                    runRotatePageOp(path, toNormalizedPageOpsSelection(pages, selection), totalPages, angle, capturePageMutationOptions()),
            }),
            onCommitted,
        );
    }

    async function insertPages(totalPages: number, afterPage: number, onCommitted?: TDocumentCommitReceipt) {
        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'insertPages',
                errorKey: 'errors.pageOps.insert',
                shouldReload: true,
                beforeRun: ensurePageLabelsResolvedForMutation,
                run: (path) => runInsertPageOp(path, totalPages, afterPage, capturePageMutationOptions()),
            }),
            onCommitted,
        );
    }

    async function insertFile(totalPages: number, afterPage: number, sourcePaths: TDocumentRef[]) {
        const requestId = sourcePaths.length > 1 ? createRequestId('browser-page-op-insert') : undefined;
        const stopProgress = requestId
            ? getDocumentOpenCapability().onOpenDocumentDirectBatchProgress((progress) => {
                  if (progress.operation !== 'page-insert' || progress.requestId !== requestId) {
                      return;
                  }

                  batchProgress.value = {
                      processed: Math.max(0, progress.processed),
                      total: Math.max(0, progress.total),
                      percent: clamp(progress.percent, 0, 100),
                      elapsedMs: Math.max(0, progress.elapsedMs),
                      estimatedRemainingMs:
                          typeof progress.estimatedRemainingMs === 'number' ? Math.max(0, progress.estimatedRemainingMs) : null,
                  };
              })
            : null;

        if (requestId) {
            batchProgress.value = {
                processed: 0,
                total: sourcePaths.length,
                percent: 0,
                elapsedMs: 0,
                estimatedRemainingMs: null,
            };
        }

        try {
            return didPageOperationSucceed(
                await runOperationDetailed({
                    operationName: 'insertFile',
                    errorKey: 'errors.pageOps.insertFile',
                    shouldReload: true,
                    beforeRun: ensurePageLabelsResolvedForMutation,
                    run: (path) => runInsertFilePageOp(path, totalPages, afterPage, sourcePaths, requestId, capturePageMutationOptions()),
                }),
            );
        } finally {
            stopProgress?.();
            batchProgress.value = null;
        }
    }

    async function reorderPages(newOrder: number[]) {
        if (newOrder.length === 0) {
            return blockOperation('empty-selection');
        }

        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'reorderPages',
                errorKey: 'errors.pageOps.reorder',
                shouldReload: true,
                fallbackAffectedPages: newOrder.flatMap((sourcePageNumber, index) => (sourcePageNumber === index + 1 ? [] : [index + 1])),
                beforeRun: ensurePageLabelsResolvedForMutation,
                run: (path) => runReorderPageOp(path, [...newOrder], capturePageMutationOptions()),
            }),
        );
    }

    async function movePages(move: TPageMoveOperation) {
        if (move.pageCount <= 0) {
            return blockOperation('empty-selection');
        }

        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'movePages',
                errorKey: 'errors.pageOps.reorder',
                shouldReload: true,
                fallbackAffectedPages: getMoveFallbackAffectedPages(move),
                beforeRun: ensurePageLabelsResolvedForMutation,
                run: (path) => runMovePageOp(path, move, capturePageMutationOptions()),
            }),
        );
    }

    async function cropPages(
        pages: number[] | TPageSelection,
        totalPages: number,
        margins: ICropMargins,
        onCommitted?: TDocumentCommitReceipt,
    ) {
        const selection = normalizeSelectionForTotalPages(pages, totalPages);
        if (!selection) {
            return blockOperation('empty-selection');
        }
        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'cropPages',
                errorKey: 'errors.pageOps.crop',
                shouldReload: true,
                fallbackAffectedPages: getFallbackAffectedPages(selection),
                run: (path) =>
                    runCropPageOp(path, toNormalizedPageOpsSelection(pages, selection), totalPages, margins, capturePageMutationOptions()),
            }),
            onCommitted,
        );
    }

    async function removeCrop(pages: number[] | TPageSelection, totalPages: number, onCommitted?: TDocumentCommitReceipt) {
        const selection = normalizeSelectionForTotalPages(pages, totalPages);
        if (!selection) {
            return blockOperation('empty-selection');
        }
        return didPageOperationSucceed(
            await runOperationDetailed({
                operationName: 'removeCrop',
                errorKey: 'errors.pageOps.removeCrop',
                shouldReload: true,
                fallbackAffectedPages: getFallbackAffectedPages(selection),
                run: (path) =>
                    runRemoveCropPageOp(path, toNormalizedPageOpsSelection(pages, selection), totalPages, capturePageMutationOptions()),
            }),
            onCommitted,
        );
    }

    return {
        isOperationInProgress,
        error,
        batchProgress,
        lastOutcome,
        cancelState,
        canCancelOperation,
        cancelActiveOperation,
        deletePages,
        deletePageRanges,
        extractPages,
        rotatePages,
        insertPages,
        insertFile,
        reorderPages,
        movePages,
        cropPages,
        removeCrop,
    };
};
