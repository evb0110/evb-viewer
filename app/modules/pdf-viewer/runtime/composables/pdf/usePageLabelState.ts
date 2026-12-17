import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { IPdfDocument } from '@app/types/pdfDocument';
import type { Ref } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';
import { isEqual } from 'es-toolkit/predicate';
import type { IWorkspaceMetadataRecovery } from '@contracts/workspaceCheckpoint';
import {
    createPageLabelModel,
    derivePageLabelRangesFromLabels,
    getPageLabelWindow,
    materializePageLabelsForCompatibility,
    normalizePageLabelRanges,
    PAGE_LABEL_DENSE_READ_MAX_PAGES,
    PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES,
} from '@app/modules/document-viewer/public/pageLabels';
import { BrowserLogger } from '@app/utils/browserLogger';
import { runGuardedTask } from '@app/utils/asyncGuard';
import { readPdfDocumentLoadedRevision } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { isRecord } from '@contracts/runtimeGuards';

export const usePageLabelState = (deps: {
    pdfDocument: Readonly<Ref<IPdfDocument | null>>;
    totalPages: Readonly<Ref<number>>;
    markDirty: () => void;
    workingCopyPath?: Ref<TDocumentRef | null>;
    documentRevisionToken?: Readonly<Ref<TDocumentRevisionToken | null>>;
    readPageLabelRanges?: () => Promise<IPdfPageLabelRange[]>;
    preservesSourceReload?: () => boolean;
    onPageLabelsSynchronized?: () => void;
    onPageLabelsDirty?: () => void;
    onPageLabelsSaved?: (written?: IPdfPageLabelRange[]) => void;
    /** Another document's bytes arrived, so what was read from the last ones is stale. */
    onDocumentBytesChanged?: () => void;
}) => {
    const {
        pdfDocument,
        totalPages,
        onPageLabelsSynchronized,
        onPageLabelsDirty,
        onPageLabelsSaved,
        onDocumentBytesChanged,
        workingCopyPath,
        documentRevisionToken,
        readPageLabelRanges,
    } = deps;

    const pageLabels = shallowRef<string[] | null>(null);
    // The accepted ranges with the page count they were accepted for; a
    // loading view's transient count never resizes them. The ranges are
    // replaced wholesale, never mutated in place, and posted to the
    // serialization worker: deep reactivity would hand out a Proxy that
    // structured clone refuses.
    const pageLabelRanges = shallowRef<IPdfPageLabelRange[]>([]);
    const acceptedPageCount = ref(Math.max(0, totalPages.value));
    const pageLabelModel = computed(() => createPageLabelModel(acceptedPageCount.value, pageLabelRanges.value));
    const pageLabelsDirty = ref(false);
    const pageLabelsResolved = ref(true);
    let pageLabelSyncGeneration = 0;
    let pageLabelRevision = 0;
    let disposed = false;
    let lastResolvedDocument: IPdfDocument | null = null;
    let lastResolvedPath: TDocumentRef | null = null;

    // Use the loaded revision as the label key when known, otherwise
    // key by the document itself.
    function loadedRevisionOf(doc: IPdfDocument) {
        const current = documentRevisionToken?.value ?? null;
        return readPdfDocumentLoadedRevision(doc) ?? (current === null ? null : String(current));
    }
    function documentBytesOf(doc: IPdfDocument | null) {
        const path = workingCopyPath?.value ?? null;
        const revision = doc ? loadedRevisionOf(doc) : null;
        return doc && path !== null && revision !== null ? `${path}\n${revision}` : doc;
    }
    // A Blob-backed view can still hold the bytes from before a save.
    function holdsOlderBytes(doc: IPdfDocument) {
        const current = documentRevisionToken?.value ?? null;
        return current !== null && loadedRevisionOf(doc) !== String(current);
    }
    // Reported bytes, and the bytes a read succeeded for: a failed read is
    // retried from whichever view offers the same bytes next.
    let noticedDocumentBytes: ReturnType<typeof documentBytesOf> | undefined;
    let resolvedDocumentBytes: ReturnType<typeof documentBytesOf> | undefined;
    function isWorkingCopyRevisionKnown() {
        return (workingCopyPath?.value ?? null) !== null && (documentRevisionToken?.value ?? null) !== null;
    }

    function updatePageLabelModel(totalPagesValue: number, ranges: readonly IPdfPageLabelRange[], labels: readonly string[] | null = null) {
        acceptPageLabelRanges(totalPagesValue, normalizePageLabelRanges(ranges, totalPagesValue), labels);
    }

    function acceptPageLabelRanges(totalPagesValue: number, ranges: IPdfPageLabelRange[], labels: readonly string[] | null = null) {
        pageLabelRanges.value = ranges;
        acceptedPageCount.value = totalPagesValue;
        pageLabels.value =
            totalPagesValue <= PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES
                ? materializePageLabelsForCompatibility(totalPagesValue, ranges, labels)
                : null;
    }

    async function syncPageLabelsFromDocument(doc: IPdfDocument | null) {
        const syncGeneration = ++pageLabelSyncGeneration;
        const sourcePath = workingCopyPath?.value ?? null;
        const sourceRevision = documentRevisionToken?.value ?? null;
        const sourceBytes = documentBytesOf(doc);
        const isCurrentSync = () =>
            !disposed &&
            pageLabelSyncGeneration === syncGeneration &&
            documentBytesOf(pdfDocument.value) === sourceBytes &&
            (workingCopyPath === undefined || workingCopyPath.value === sourcePath) &&
            (documentRevisionToken === undefined || documentRevisionToken.value === sourceRevision);

        if (!isCurrentSync() || (pageLabelsResolved.value && deps.preservesSourceReload?.())) {
            return;
        }

        if (!doc) {
            updatePageLabelModel(Math.max(0, totalPages.value), totalPages.value > 0 ? pageLabelRanges.value : []);
            pageLabelsDirty.value = false;
            pageLabelsResolved.value = true;
            resolvedDocumentBytes = sourceBytes;
            onPageLabelsSynchronized?.();
            return;
        }

        // A new revision of the same working copy with the same page count
        // (a rotation, for example) keeps showing its labels until the reread
        // lands; any other document change must not show the previous labels.
        const isSameShapeRevision =
            lastResolvedDocument !== null &&
            sourcePath !== null &&
            lastResolvedPath === sourcePath &&
            lastResolvedDocument.numPages === doc.numPages;
        if (lastResolvedDocument !== null && lastResolvedDocument !== doc && !isSameShapeRevision) {
            updatePageLabelModel(totalPages.value, []);
        }
        pageLabelsResolved.value = false;
        let resolvedThisSync = false;

        try {
            let labels: string[] | null = null;
            let compactRanges: IPdfPageLabelRange[] | null = null;
            if (readPageLabelRanges && sourcePath !== null) {
                // Bound /St expansion.
                compactRanges = await readPageLabelRanges();
            } else if (doc.getPageLabelRanges) {
                // Read compact ranges on the immutable open revision before any
                // dense expansion. Normalization intentionally fills an absent
                // or empty tree and any gap before a late first range with
                // workspace-standard decimal numbers (while explicit empty
                // literals stay blank), unlike the legacy dense path which
                // could emit blanks before a late first range.
                compactRanges = (await doc.getPageLabelRanges()) ?? [];
            } else if (doc.numPages <= PAGE_LABEL_DENSE_READ_MAX_PAGES) {
                labels = await doc.getPageLabels();
                if (labels && (labels.length !== doc.numPages || labels.some((label) => typeof label !== 'string'))) {
                    BrowserLogger.debug('page-labels', 'Received invalid page labels from PDF document', { pageCount: doc.numPages });
                    return;
                }
            } else {
                BrowserLogger.debug('page-labels', 'Skipped dense page-label read', { pageCount: doc.numPages });
                return;
            }

            if (!isCurrentSync()) {
                return;
            }
            const nextRanges = compactRanges ?? derivePageLabelRangesFromLabels(labels, doc.numPages);
            updatePageLabelModel(doc.numPages, nextRanges, labels);
            pageLabelsDirty.value = false;
            pageLabelRevision += 1;
            lastResolvedDocument = doc;
            lastResolvedPath = sourcePath;
            resolvedDocumentBytes = sourceBytes;
            resolvedThisSync = true;
        } catch (error) {
            if (!isCurrentSync()) {
                return;
            }
            const gone =
                isRecord(error) &&
                (error.name === 'NotFoundError' ||
                    error.code === 'ENOENT' ||
                    /FileReader.*could not be found/iu.test(String(error.message)));
            BrowserLogger[gone ? 'debug' : 'warn']('page-labels', 'Failed to read page labels', error);
        } finally {
            if (isCurrentSync() && resolvedThisSync) {
                pageLabelsResolved.value = true;
                onPageLabelsSynchronized?.();
            }
        }
    }

    // Saved as `written`: the ranges shown now are unsaved where they differ.
    function markPageLabelsSaved(written?: IPdfPageLabelRange[]) {
        pageLabelsDirty.value = written !== undefined && !isEqual(pageLabelRanges.value, written);
        onPageLabelsSaved?.(written);
    }

    function handlePageLabelRangesUpdate(ranges: IPdfPageLabelRange[]) {
        if (totalPages.value <= 0) {
            return;
        }

        const normalized = normalizePageLabelRanges(ranges, totalPages.value);
        const currentNormalized = normalizePageLabelRanges(pageLabelRanges.value, totalPages.value);
        const unchanged = isEqual(normalized, currentNormalized);
        if (unchanged) {
            const expectedLabels =
                totalPages.value <= PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES
                    ? materializePageLabelsForCompatibility(totalPages.value, normalized)
                    : null;
            if (!isEqual(pageLabels.value, expectedLabels)) {
                updatePageLabelModel(totalPages.value, normalized);
            }
            return;
        }
        applyAcceptedPageLabels(normalized);
    }

    function getPageLabelsRevision() {
        return pageLabelRevision;
    }

    /** `differsFromBytes`: the ranges differ from the working bytes even where they match the saved file. */
    function captureRecovery(differsFromBytes = false): IWorkspaceMetadataRecovery['pageLabels'] {
        return pageLabelsDirty.value || differsFromBytes
            ? {
                  revision: pageLabelRevision,
                  dirty: true,
                  ranges: pageLabelRanges.value,
              }
            : undefined;
    }

    function retainAcceptedRevision(revision = documentRevisionToken?.value) {
        const path = workingCopyPath?.value;
        noticedDocumentBytes = resolvedDocumentBytes = path && revision ? `${path}\n${revision}` : documentBytesOf(pdfDocument.value);
    }

    function applyAcceptedPageLabels(ranges: readonly IPdfPageLabelRange[], revision = pageLabelRevision + 1) {
        // An earlier catalog read cannot overwrite accepted ranges.
        pageLabelSyncGeneration += 1;
        retainAcceptedRevision();
        updatePageLabelModel(totalPages.value, ranges);
        pageLabelsResolved.value = true;
        pageLabelsDirty.value = true;
        pageLabelRevision = Math.max(pageLabelRevision + 1, revision);
        onPageLabelsDirty?.();
    }

    function labelAt(page: number) {
        return pageLabelModel.value.labelAt(page);
    }

    function readPageLabelWindow(startPage: number, endPageOrCount?: number) {
        return pageLabelModel.value.readWindow(startPage, endPageOrCount);
    }

    function getPageLabelWindowForState(startPage: number, endPageOrCount?: number) {
        return getPageLabelWindow(pageLabelModel.value.totalPages, pageLabelModel.value.ranges, startPage, endPageOrCount);
    }

    // The latest read a document change started; a page mutation waits for it
    // rather than refusing while the labels it must preserve are being read.
    let scheduledSync: Promise<void> = Promise.resolve();

    async function whenPageLabelsSettled() {
        let sync: Promise<void>;
        do {
            sync = scheduledSync;
            await sync;
        } while (sync !== scheduledSync);
    }

    function scheduleSyncPageLabelsFromDocument(doc: IPdfDocument | null) {
        const sync = syncPageLabelsFromDocument(doc);
        scheduledSync = sync.catch(() => undefined);
        runGuardedTask(() => sync, {
            category: 'background-diagnostic',
            scope: 'page-labels',
            message: 'Failed to synchronize page labels from PDF document',
        });
    }

    watch(
        () => [pdfDocument.value, documentRevisionToken?.value] as const,
        ([doc, revision]) => {
            // A view switch does not change the bytes: the labels read from
            // them, and any edit made since, stay. A view still presenting
            // the document, or a document of older bytes, shows the same
            // working copy.
            const bytes = documentBytesOf(doc);
            if (pageLabelsResolved.value && deps.preservesSourceReload?.()) {
                pageLabelSyncGeneration += 1;
                retainAcceptedRevision(revision);
                return;
            }
            if ((!doc && isWorkingCopyRevisionKnown()) || (doc && holdsOlderBytes(doc))) {
                return;
            }
            if (bytes !== noticedDocumentBytes) {
                noticedDocumentBytes = bytes;
                onDocumentBytesChanged?.();
            }
            if (doc && bytes === resolvedDocumentBytes) {
                return;
            }
            if (doc) {
                pageLabelsResolved.value = false;
            }
            scheduleSyncPageLabelsFromDocument(doc);
        },
        { immediate: true },
    );

    watch(totalPages, (nextTotalPages) => {
        // Without a loaded document the count only matters when there is no
        // working copy either; a loading view's count says nothing yet.
        if (pdfDocument.value || isWorkingCopyRevisionKnown()) {
            return;
        }
        if (nextTotalPages <= 0) {
            pageLabels.value = null;
            pageLabelRanges.value = [];
        }
        acceptedPageCount.value = Math.max(0, nextTotalPages);
    });

    tryOnScopeDispose(() => {
        disposed = true;
        pageLabelSyncGeneration += 1;
    });

    return {
        pageLabels,
        pageLabelModel,
        pageLabelRanges,
        pageLabelSegments: computed(() => pageLabelModel.value.segments),
        pageLabelsDirty,
        pageLabelsResolved,
        whenPageLabelsSettled,
        labelAt,
        readPageLabelWindow,
        getPageLabelWindow: getPageLabelWindowForState,
        syncPageLabelsFromDocument,
        markPageLabelsSaved,
        getPageLabelsRevision,
        handlePageLabelRangesUpdate,
        captureRecovery,
        restoreRecovery: (recovery: NonNullable<IWorkspaceMetadataRecovery['pageLabels']>) =>
            applyAcceptedPageLabels(recovery.ranges, recovery.revision),
        /** Undo and redo put back recorded ranges as they were, at the current page count. */
        restorePageLabelRanges: (ranges: IPdfPageLabelRange[]) => acceptPageLabelRanges(totalPages.value, ranges),
    };
};
