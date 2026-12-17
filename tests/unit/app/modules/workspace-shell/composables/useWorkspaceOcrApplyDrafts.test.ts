import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IPdfSourceJob } from '@app/modules/pdf-viewer/public/documentSession';
import type { TPdfDocumentAnnotations } from '@app/modules/pdf-viewer/public/annotations';
import type { IOcrSearchablePdfResult } from '@app/utils/ocr/ocrTypes';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { effectScope, ref } from 'vue';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type IDocumentRevisionInfo } from '@contracts/documentRevision';
import { requireRequestId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';
import { requirePageIndex } from '@contracts/pageNumbers';
import { useMetadataSession } from '@app/modules/workspace-shell/composables/useMetadataSession';
import { cast } from '@tests/helpers/cast';

const SOURCE = requireDocumentRef('/tmp/ocr-source.pdf');
const OCR_REVISION = requireDocumentRevisionToken('revision-ocr');

const mocks = vi.hoisted(() => ({
    applyResult: null as null | ((payload: unknown) => Promise<boolean>),
    acknowledgeResultFile: vi.fn(async () => ({ cleaned: true })),
    replaceWorkingCopyFromPath: vi.fn(async () => undefined),
    toastAdd: vi.fn(),
}));

vi.mock('@app/composables/useTypedI18n', () => ({ useTypedI18n: () => ({ t: (key: string) => key }) }));
vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({ presentNoticeToast: vi.fn(), presentFailureToast: vi.fn() }),
}));
vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentFilesCapability: () => ({
        getDocumentRevision: async (path: string): Promise<IDocumentRevisionInfo> => ({
            version: 1,
            token: OCR_REVISION,
            documentRef: requireDocumentRef(path),
            authority: 'electron-working-copy',
            contentRevision: 2,
            mintedAt: requireEpochMs(1),
        }),
        onDocumentRevisionChanged: () => () => undefined,
        replaceWorkingCopyFromPath: mocks.replaceWorkingCopyFromPath,
    }),
}));
vi.mock('@app/utils/getOcrCapability', () => ({ getOcrCapability: () => ({ acknowledgeResultFile: mocks.acknowledgeResultFile }) }));
vi.mock('@app/utils/getSearchCapability', () => ({ getSearchCapability: () => ({ warmIndex: async () => undefined }) }));
const dialogPresented = ref(false);

// The presenter hands the document's apply to the run; this test applies a result as it would.
vi.mock('@app/modules/ocr-panel/public/runtime', () => ({
    useOcrPopupPresenter: (options: { applyResult: (payload: unknown) => Promise<boolean> }) => {
        mocks.applyResult = options.applyResult;
        return { isDialogPresented: dialogPresented };
    },
}));
vi.stubGlobal('useToast', () => ({ add: mocks.toastAdd, remove: vi.fn() }));

const { useWorkspaceDocumentLifecycleEffects } =
    await import('@app/modules/workspace-shell/composables/useWorkspaceDocumentLifecycleEffects');

function createBookmark(title: string): IPdfBookmarkEntry {
    return { title, pageIndex: requirePageIndex(0), namedDest: null, bold: false, italic: false, color: null, items: [] };
}

afterEach(() => {
    vi.clearAllMocks();
    dialogPresented.value = false;
});

describe('OCR apply and the edits made during the run', () => {
    function setup(commitDrafts = async () => {}) {
        const scope = effectScope();
        const workingCopyPath = ref<typeof SOURCE | null>(SOURCE);
        const metadata = useMetadataSession({
            pdfDocument: ref(null),
            totalPages: ref(1),
            workingCopyPath,
            markDirty: vi.fn(),
        });
        const leaseKinds: string[] = [];
        // The reload opens the searchable PDF, whose own outline and labels are the file's, not the reader's edits.
        const reloadWorkingCopyIntoHistory = vi.fn(async () => {
            metadata.bookmarkState.handleBookmarksChange({ bookmarks: [], dirty: false });
            await metadata.pageLabelState.syncPageLabelsFromDocument(null);
            return cast<IPdfSourceJob>({ finished: Promise.resolve({ status: 'presented' }) });
        });
        scope.run(() =>
            useWorkspaceDocumentLifecycleEffects({
                documentAnnotations: cast<TPdfDocumentAnnotations>({}),
                metadata,
                documentRevisionInfo: ref<IDocumentRevisionInfo | null>(null),
                documentRevisionToken: ref(requireDocumentRevisionToken('revision-before-ocr')),
                views: {
                    viewPorts: ref(new Map()),
                    prepareReload: () => ({ promise: Promise.resolve(undefined), cancel: () => undefined }),
                },
                pdfSrc: ref(null),
                totalPages: ref(1),
                workingCopyPath,
                pdfError: ref(null),
                clearViews: vi.fn(),
                annotationComments: ref([]),
                annotationActiveCommentStableKey: ref(null),
                annotationEditorState: ref({
                    isEditing: false,
                    isEmpty: true,
                    hasSomethingToUndo: false,
                    hasSomethingToRedo: false,
                    hasSelectedEditor: false,
                }),
                resetAnnotationTracking: vi.fn(),
                resetSearchCache: vi.fn(),
                closeSearch: vi.fn(),
                closeContextMenus: vi.fn(),
                closeAllAnnotationNotes: vi.fn(async () => true),
                ocrCurrentPage: () => 1,
                isBusy: ref(false),
                clearOcrCache: vi.fn(),
                ensureHistoryBaselineForMutation: vi.fn(async () => true),
                reloadWorkingCopyIntoHistory,
                runWithDocumentOperationLease: async (kind, operation) => {
                    leaseKinds.push(kind);
                    await commitDrafts();
                    return operation();
                },
            }),
        );

        const result: IOcrSearchablePdfResult = {
            requestId: requireRequestId('req-during-run'),
            pdfPath: requireDocumentRef('/tmp/ocr-result.pdf'),
            sourceDocumentRevisionToken: requireDocumentRevisionToken('revision-before-ocr'),
            requiresCleanupAck: true,
        };
        const apply = (hasWarnings = false) =>
            mocks.applyResult!({ ...result, hasWarnings, sourceWorkingCopyPath: SOURCE, sourcePageToRestore: 1 });
        return { scope, metadata, leaseKinds, reloadWorkingCopyIntoHistory, result, apply };
    }

    it.each([
        { open: true, warnings: false },
        { open: true, warnings: true },
        { open: false, warnings: false },
        { open: false, warnings: true },
    ])('shows one OCR completion notice across dialog open=$open and warnings=$warnings', async ({ open, warnings }) => {
        const { scope, apply } = setup();
        dialogPresented.value = open;
        try {
            await expect(apply(warnings)).resolves.toBe(true);
            if (open) {
                expect(mocks.toastAdd).not.toHaveBeenCalled();
            } else {
                expect(mocks.toastAdd).toHaveBeenCalledOnce();
                expect(mocks.toastAdd).toHaveBeenCalledWith(
                    expect.objectContaining({ title: warnings ? 'ocr.partialComplete' : 'ocr.complete' }),
                );
            }
        } finally {
            scope.stop();
        }
    });

    it.each(['draft write', 'stale revision'])('releases the staged OCR result once after a failed %s', async (failure) => {
        const { scope, result, apply } = setup(async () => {
            if (failure === 'draft write') {
                throw new Error('Document drafts could not be stored for the current revision');
            }
        });
        if (failure === 'stale revision') {
            mocks.replaceWorkingCopyFromPath.mockRejectedValueOnce(createStaleRevisionError({ documentRef: SOURCE }));
        }
        try {
            await expect(apply()).resolves.toBe(false);
            expect(mocks.acknowledgeResultFile).toHaveBeenCalledExactlyOnceWith(
                result.requestId,
                result.pdfPath,
                SOURCE,
                result.sourceDocumentRevisionToken,
            );
        } finally {
            scope.stop();
        }
    });

    it('keeps a bookmark and page-label edit made while OCR ran through applying the searchable PDF', async () => {
        const { scope, metadata, leaseKinds, reloadWorkingCopyIntoHistory, result, apply } = setup();
        try {
            // Edits the reader made while recognition ran: the lock leaves drafts open, only commits wait.
            const bookmark = createBookmark('Added during OCR');
            metadata.bookmarkState.handleBookmarksChange({ bookmarks: [bookmark], dirty: true });
            metadata.pageLabelState.handlePageLabelRangesUpdate([{ startPage: 1, style: 'r', prefix: '', startNumber: 1 }]);

            await expect(apply()).resolves.toBe(true);
            expect(mocks.acknowledgeResultFile).toHaveBeenCalledOnce();
            expect(leaseKinds).toEqual(['ocr-apply']);
            expect(mocks.replaceWorkingCopyFromPath).toHaveBeenCalledWith(SOURCE, result.pdfPath, {
                expectedDocumentRevisionToken: result.sourceDocumentRevisionToken,
            });
            expect(reloadWorkingCopyIntoHistory).toHaveBeenCalledOnce();
            expect(metadata.bookmarkState.bookmarkItems.value).toEqual([bookmark]);
            expect(metadata.bookmarkState.bookmarksDirty.value).toBe(true);
            expect(metadata.pageLabelState.labelAt(1)).toBe('i');
            expect(metadata.pageLabelState.pageLabelsDirty.value).toBe(true);
        } finally {
            scope.stop();
        }
    });
});
