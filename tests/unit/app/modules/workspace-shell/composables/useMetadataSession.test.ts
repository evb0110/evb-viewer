import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IPdfDocument } from '@app/types/pdfDocument';
import { describe, expect, it, vi } from 'vitest';
import { ref, shallowRef } from 'vue';
import { useMetadataSession } from '@app/modules/workspace-shell/composables/useMetadataSession';
import { requirePageIndex } from '@contracts/pageNumbers';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import { getDocumentFilesCapability } from '@app/utils/platformDocuments';
import { cast } from '@tests/helpers/cast';
function createBookmark(title: string): IPdfBookmarkEntry {
    return {
        title,
        pageIndex: requirePageIndex(0),
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
    };
}

function createSession(pdfDocument = shallowRef<IPdfDocument | null>(null), preservesSavedSource = () => false) {
    return useMetadataSession({
        pdfDocument,
        preservesSavedSource,
        totalPages: ref(1),
        workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
        markDirty: vi.fn(),
    });
}

describe('useMetadataSession', () => {
    it('keeps unresolved bookmarks clean when page labels settle during a page reload', async () => {
        const session = createSession();
        session.bookmarkState.handleBookmarksChange({
            bookmarks: [createBookmark('Imported')],
            dirty: false,
        });
        await session.runWithPreservedMetadataReload(async () => {
            // The outline is cleared while its independent catalog read is pending.
            session.bookmarkState.bookmarkItems.value = [];
            session.bookmarkState.bookmarksResolved.value = false;
            await session.pageLabelState.syncPageLabelsFromDocument(null);
            expect(session.bookmarkState.bookmarksDirty.value).toBe(false);
        });
    });

    it('keeps authored bookmarks across a saved path revision and preserves later edits', async () => {
        let adopting = false;
        const session = createSession(undefined, () => adopting);
        const bookmark = { ...createBookmark('Accepted'), pageYRatio: 0 };
        const state = session.bookmarkState;
        state.handleBookmarksChange({ bookmarks: [bookmark], dirty: true });
        const written = state.bookmarkItems.value;
        adopting = true;
        const reread = () =>
            state.handleBookmarksChange({
                bookmarks: [
                    {
                        ...bookmark,
                        originalDestination: { kind: 'XYZ', sourceTarget: 0, coordinates: [null, 792, null] },
                    },
                ],
                dirty: false,
            });
        reread();
        state.markBookmarksSaved(written);
        expect(state.bookmarksDirty.value).toBe(false);
        expect(session.captureRecovery().bookmarks).toBeUndefined();
        const later = createBookmark('Added during save');
        state.handleBookmarksChange({ bookmarks: [bookmark, later], dirty: true });
        reread();
        state.markBookmarksSaved(written);
        expect(state.bookmarkItems.value).toEqual([bookmark, later]);
        expect(state.bookmarksDirty.value).toBe(true);
        adopting = false;
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(state.bookmarksDirty.value).toBe(false);
        expect(state.bookmarkItems.value).toEqual(written);
    });

    it('keeps accepted metadata and its inverse commands across an OCR revision and its file history', async () => {
        const session = createSession();
        const bookmark = createBookmark('Accepted');
        session.bookmarkState.handleBookmarksChange({
            bookmarks: [bookmark],
            dirty: true,
        });
        session.pageLabelState.handlePageLabelRangesUpdate([
            {
                startPage: 1,
                style: 'D',
                prefix: 'Accepted-',
                startNumber: 1,
            },
        ]);
        const loadOriginalMetadata = async () => {
            session.bookmarkState.handleBookmarksChange({
                bookmarks: [],
                dirty: false,
            });
            await session.pageLabelState.syncPageLabelsFromDocument(null);
            return true;
        };
        await session.runWithPreservedMetadataReload(
            async () => {
                await loadOriginalMetadata();
                session.workspaceCommandSink.register({
                    source: 'file',
                    undo: loadOriginalMetadata,
                    cmd: loadOriginalMetadata,
                });
            },
            () => ({
                promise: Promise.resolve(),
                cancel: () => {},
            }),
        );
        expect(session.bookmarkState.bookmarkItems.value).toEqual([bookmark]);
        expect(session.pageLabelState.labelAt(1)).toBe('Accepted-1');
        expect(session.bookmarkState.bookmarksDirty.value).toBe(true);
        expect(session.pageLabelState.pageLabelsDirty.value).toBe(true);
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(session.bookmarkState.bookmarkItems.value).toEqual([bookmark]);
        expect(session.pageLabelState.labelAt(1)).toBe('Accepted-1');
        expect(await session.workspaceUndoTimeline.redoTimeline()).toBe(true);
        expect(session.bookmarkState.bookmarkItems.value).toEqual([bookmark]);
        expect(session.pageLabelState.labelAt(1)).toBe('Accepted-1');
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(session.pageLabelState.labelAt(1)).toBe('1');
        expect(session.bookmarkState.bookmarkItems.value).toEqual([bookmark]);
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(session.bookmarkState.bookmarkItems.value).toEqual([]);
    });

    it('persists accepted metadata after Save restores an older OCR file checkpoint', async () => {
        const session = createSession();
        session.bookmarkState.handleBookmarksChange({
            bookmarks: [createBookmark('Accepted')],
            dirty: true,
        });
        session.pageLabelState.handlePageLabelRangesUpdate([
            {
                startPage: 1,
                style: 'D',
                prefix: 'Accepted-',
                startNumber: 1,
            },
        ]);
        await session.runWithPreservedMetadataReload(
            async () => {
                session.workspaceCommandSink.register({
                    source: 'file',
                    undo: () => true,
                    cmd: () => true,
                });
            },
            () => ({
                promise: Promise.resolve(),
                cancel: () => {},
            }),
        );
        session.bookmarkState.markBookmarksSaved();
        session.pageLabelState.markPageLabelsSaved();
        expect(session.bookmarkState.bookmarksDirty.value).toBe(false);
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(session.bookmarkState.bookmarkItems.value[0]?.title).toBe('Accepted');
        expect(session.pageLabelState.labelAt(1)).toBe('Accepted-1');
        expect(session.bookmarkState.bookmarksDirty.value).toBe(true);
        expect(session.pageLabelState.pageLabelsDirty.value).toBe(true);
        expect(await session.workspaceUndoTimeline.redoTimeline()).toBe(true);
        expect(session.bookmarkState.bookmarksDirty.value).toBe(false);
        expect(session.pageLabelState.pageLabelsDirty.value).toBe(false);
    });

    it.each([false, true])(
        'recovers metadata against the admitted saved baseline without manufacturing undo history (recovered labels: %s)',
        async (recoverLabels) => {
            const source = createSession();
            source.bookmarkState.handleBookmarksChange({
                bookmarks: [createBookmark('Base')],
                dirty: false,
            });
            source.bookmarkState.handleBookmarksChange({
                bookmarks: [createBookmark('Recovered')],
                dirty: true,
            });
            if (recoverLabels) {
                source.pageLabelState.handlePageLabelRangesUpdate([
                    {
                        startPage: 1,
                        style: 'r',
                        prefix: 'Recovered ',
                        startNumber: 1,
                    },
                ]);
            }
            const recovery = source.captureRecovery();
            const labels = Promise.withResolvers<IPdfPageLabelRange[]>();
            vi.spyOn(getDocumentFilesCapability(), 'readPdfPageLabelRanges').mockReturnValue(labels.promise);
            const pdfDocument = shallowRef<IPdfDocument | null>(cast<IPdfDocument>({ numPages: 1 }));
            const restored = createSession(pdfDocument);
            restored.bookmarkState.handleBookmarksChange({
                bookmarks: [createBookmark('Base')],
                dirty: false,
            });
            const labelRead = restored.pageLabelState.syncPageLabelsFromDocument(pdfDocument.value);
            restored.restoreRecovery(recovery);
            labels.resolve([
                {
                    startPage: 1,
                    style: 'D',
                    prefix: 'File ',
                    startNumber: 1,
                },
            ]);
            await labelRead;
            expect(restored.bookmarkState.bookmarkItems.value).toEqual([createBookmark('Recovered')]);
            expect(restored.pageLabelState.labelAt(1)).toBe(recoverLabels ? 'Recovered i' : 'File 1');
            expect(restored.bookmarkState.bookmarksDirty.value).toBe(true);
            expect(restored.pageLabelState.pageLabelsDirty.value).toBe(recoverLabels);
            expect(restored.captureRecovery().bookmarks?.items).toEqual([createBookmark('Recovered')]);
            expect(await restored.workspaceUndoTimeline.undoTimeline()).toBe(false);
            restored.bookmarkState.handleBookmarksChange({
                bookmarks: [createBookmark('Later')],
                dirty: true,
            });
            expect(await restored.workspaceUndoTimeline.undoTimeline()).toBe(true);
            expect(restored.bookmarkState.bookmarkItems.value).toEqual([createBookmark('Recovered')]);
            expect(restored.bookmarkState.bookmarksDirty.value).toBe(true);
        },
    );

    it('keeps bookmark edits undoable after the current state is marked saved', async () => {
        const session = createSession();
        const bookmark = createBookmark('Saved bookmark');

        session.bookmarkState.handleBookmarksChange({
            bookmarks: [bookmark],
            dirty: true,
            history: 'record',
        });
        session.bookmarkState.markBookmarksSaved();

        expect(session.bookmarkState.bookmarksDirty.value).toBe(false);
        expect(session.workspaceUndoTimeline.canUndoTimeline.value).toBe(true);

        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(session.bookmarkState.bookmarkItems.value).toEqual([]);
        expect(session.bookmarkState.bookmarksDirty.value).toBe(true);
    });

    it('records null as the written opening-page baseline even after a newer concurrent edit', async () => {
        const session = useMetadataSession({
            pdfDocument: shallowRef<IPdfDocument | null>(null),
            preservesSavedSource: () => false,
            totalPages: ref(5),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            markDirty: vi.fn(),
        });

        session.openingPageState.handleOpeningPageUpdate(2);
        session.openingPageState.markOpeningPageSaved(2);
        session.openingPageState.handleOpeningPageUpdate(null);
        // A newer edit lands while the save of `null` is still finishing.
        session.openingPageState.handleOpeningPageUpdate(5);
        session.openingPageState.markOpeningPageSaved(null);

        expect(session.openingPageState.openingPageDirty.value).toBe(true);
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);
        expect(session.openingPageState.openingPage.value).toBeNull();
        expect(session.openingPageState.openingPageDirty.value).toBe(false);
        expect(session.captureRecovery().openingPage).toBeUndefined();
    });
});
