import type { IPdfDocument } from '@app/types/pdfDocument';
import type { Ref } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';
import type { IWorkspaceMetadataRecovery } from '@contracts/workspaceCheckpoint';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { isRecord } from '@contracts/runtimeGuards';
import { BrowserLogger } from '@app/utils/browserLogger';
import { runGuardedTask } from '@app/utils/asyncGuard';
import { readPdfDocumentLoadedRevision } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';

/**
 * Normalizes a requested opening page for a document of `totalPages` pages.
 * `null` or `1` represents the PDF default (page 1, no `/OpenAction`).
 * Returns `undefined` when `page` is outside `1..totalPages` or not an integer.
 */
export function normalizePdfOpeningPage(page: number | null, totalPages: number): number | null | undefined {
    if (page === null) {
        return null;
    }
    if (!Number.isSafeInteger(page) || page < 1 || (totalPages > 0 && page > totalPages)) {
        return undefined;
    }
    return page === 1 ? null : page;
}

export const useOpeningPageState = (deps: {
    pdfDocument: Readonly<Ref<IPdfDocument | null>>;
    totalPages: Readonly<Ref<number>>;
    markDirty: () => void;
    workingCopyPath?: Ref<TDocumentRef | null>;
    documentRevisionToken?: Readonly<Ref<TDocumentRevisionToken | null>>;
    readOpeningPage?: () => Promise<number | null>;
    preservesSourceReload?: () => boolean;
    onOpeningPageSynchronized?: () => void;
    onOpeningPageDirty?: () => void;
    onOpeningPageSaved?: (written?: number | null) => void;
}) => {
    const {
        pdfDocument,
        totalPages,
        onOpeningPageSynchronized,
        onOpeningPageDirty,
        onOpeningPageSaved,
        workingCopyPath,
        documentRevisionToken,
        readOpeningPage,
    } = deps;

    /** Explicit non-default 1-based opening page (`2..totalPages`), or `null` for default page 1. */
    const openingPage = ref<number | null>(null);
    const openingPageDirty = ref(false);
    const openingPageResolved = ref(true);
    let openingPageSyncGeneration = 0;
    let openingPageRevision = 0;
    let disposed = false;
    let lastResolvedDocument: IPdfDocument | null = null;
    let lastResolvedPath: TDocumentRef | null = null;

    function loadedRevisionOf(doc: IPdfDocument) {
        const current = documentRevisionToken?.value ?? null;
        return readPdfDocumentLoadedRevision(doc) ?? (current === null ? null : String(current));
    }

    function documentBytesOf(doc: IPdfDocument | null) {
        const path = workingCopyPath?.value ?? null;
        const revision = doc ? loadedRevisionOf(doc) : null;
        return doc && path !== null && revision !== null ? `${path}\n${revision}` : doc;
    }

    function holdsOlderBytes(doc: IPdfDocument) {
        const current = documentRevisionToken?.value ?? null;
        return current !== null && loadedRevisionOf(doc) !== String(current);
    }

    let resolvedDocumentBytes: ReturnType<typeof documentBytesOf> | undefined;

    function isWorkingCopyRevisionKnown() {
        return (workingCopyPath?.value ?? null) !== null && (documentRevisionToken?.value ?? null) !== null;
    }

    function acceptOpeningPage(page: number | null, totalPagesValue: number) {
        const normalized = normalizePdfOpeningPage(page, totalPagesValue);
        openingPage.value = normalized === undefined ? null : normalized;
    }

    async function syncOpeningPageFromDocument(doc: IPdfDocument | null) {
        const syncGeneration = ++openingPageSyncGeneration;
        const sourcePath = workingCopyPath?.value ?? null;
        const sourceRevision = documentRevisionToken?.value ?? null;
        const sourceBytes = documentBytesOf(doc);
        const isCurrentSync = () =>
            !disposed &&
            openingPageSyncGeneration === syncGeneration &&
            documentBytesOf(pdfDocument.value) === sourceBytes &&
            (workingCopyPath === undefined || workingCopyPath.value === sourcePath) &&
            (documentRevisionToken === undefined || documentRevisionToken.value === sourceRevision);

        if (!isCurrentSync() || (openingPageResolved.value && deps.preservesSourceReload?.())) {
            return;
        }

        if (!doc) {
            if (totalPages.value <= 0) {
                openingPage.value = null;
            }
            openingPageDirty.value = false;
            openingPageResolved.value = true;
            resolvedDocumentBytes = sourceBytes;
            onOpeningPageSynchronized?.();
            return;
        }

        const isSameShapeRevision =
            lastResolvedDocument !== null &&
            sourcePath !== null &&
            lastResolvedPath === sourcePath &&
            lastResolvedDocument.numPages === doc.numPages;
        if (lastResolvedDocument !== null && lastResolvedDocument !== doc && !isSameShapeRevision) {
            openingPage.value = null;
        }
        openingPageResolved.value = false;
        let resolvedThisSync = false;

        try {
            const readPage = readOpeningPage && sourcePath !== null ? await readOpeningPage() : null;
            if (!isCurrentSync()) {
                return;
            }
            acceptOpeningPage(readPage, doc.numPages);
            openingPageDirty.value = false;
            openingPageRevision += 1;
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
            BrowserLogger[gone ? 'debug' : 'warn']('opening-page', 'Failed to read PDF opening page', error);
        } finally {
            if (isCurrentSync() && resolvedThisSync) {
                openingPageResolved.value = true;
                onOpeningPageSynchronized?.();
            }
        }
    }

    function markOpeningPageSaved(written?: number | null) {
        openingPageDirty.value = written !== undefined && openingPage.value !== written;
        onOpeningPageSaved?.(written);
    }

    function retainAcceptedRevision(revision = documentRevisionToken?.value) {
        const path = workingCopyPath?.value;
        resolvedDocumentBytes = path && revision ? `${path}\n${revision}` : documentBytesOf(pdfDocument.value);
    }

    function applyAcceptedOpeningPage(page: number | null, revision = openingPageRevision + 1) {
        openingPageSyncGeneration += 1;
        retainAcceptedRevision();
        acceptOpeningPage(page, totalPages.value);
        openingPageResolved.value = true;
        openingPageDirty.value = true;
        openingPageRevision = Math.max(openingPageRevision + 1, revision);
        onOpeningPageDirty?.();
    }

    function handleOpeningPageUpdate(page: number | null) {
        if (totalPages.value <= 0) {
            return false;
        }
        const normalized = normalizePdfOpeningPage(page, totalPages.value);
        if (normalized === undefined) {
            return false;
        }
        if (normalized === openingPage.value) {
            return false;
        }
        applyAcceptedOpeningPage(normalized);
        return true;
    }

    function getOpeningPageRevision() {
        return openingPageRevision;
    }

    function captureRecovery(differsFromBytes = false): IWorkspaceMetadataRecovery['openingPage'] {
        return openingPageDirty.value || differsFromBytes
            ? {
                  revision: openingPageRevision,
                  dirty: true,
                  page: openingPage.value,
              }
            : undefined;
    }

    let scheduledSync: Promise<void> = Promise.resolve();

    async function whenOpeningPageSettled() {
        let sync: Promise<void>;
        do {
            sync = scheduledSync;
            await sync;
        } while (sync !== scheduledSync);
    }

    function scheduleSyncOpeningPageFromDocument(doc: IPdfDocument | null) {
        const sync = syncOpeningPageFromDocument(doc);
        scheduledSync = sync.catch(() => undefined);
        runGuardedTask(() => sync, {
            category: 'background-diagnostic',
            scope: 'opening-page',
            message: 'Failed to synchronize opening page from PDF document',
        });
    }

    watch(
        () => [pdfDocument.value, documentRevisionToken?.value] as const,
        ([doc, revision]) => {
            const bytes = documentBytesOf(doc);
            if (openingPageResolved.value && deps.preservesSourceReload?.()) {
                openingPageSyncGeneration += 1;
                retainAcceptedRevision(revision);
                return;
            }
            if ((!doc && isWorkingCopyRevisionKnown()) || (doc && holdsOlderBytes(doc))) {
                return;
            }
            if (doc && bytes === resolvedDocumentBytes) {
                return;
            }
            if (doc) {
                openingPageResolved.value = false;
            }
            scheduleSyncOpeningPageFromDocument(doc);
        },
        { immediate: true },
    );

    watch(totalPages, (nextTotalPages) => {
        if (pdfDocument.value || isWorkingCopyRevisionKnown()) {
            return;
        }
        if (nextTotalPages <= 0) {
            openingPage.value = null;
        }
    });

    tryOnScopeDispose(() => {
        disposed = true;
        openingPageSyncGeneration += 1;
    });

    return {
        openingPage,
        openingPageDirty,
        openingPageResolved,
        whenOpeningPageSettled,
        syncOpeningPageFromDocument,
        markOpeningPageSaved,
        getOpeningPageRevision,
        handleOpeningPageUpdate,
        captureRecovery,
        restoreRecovery: (recovery: NonNullable<IWorkspaceMetadataRecovery['openingPage']>) =>
            applyAcceptedOpeningPage(recovery.page, recovery.revision),
        restoreOpeningPage: (page: number | null) => acceptOpeningPage(page, totalPages.value),
    };
};
