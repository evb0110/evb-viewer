import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { useWorkspaceMetadataHistory } from '@app/modules/workspace-shell/composables/useWorkspaceMetadataHistory';
import { useWorkspaceCommandLedger } from '@app/modules/workspace-shell/composables/useWorkspaceCommandLedger';
import type { IWorkspaceCommandRegistration } from '@app/types/workspaceCommand';
import { usePageLabelState } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePageLabelState';
import { requirePageIndex } from '@contracts/pageNumbers';

function createHistory() {
    const ledger = useWorkspaceCommandLedger();
    const registrations: IWorkspaceCommandRegistration[] = [];
    const commandSink = {
        register: (command: IWorkspaceCommandRegistration) => {
            registrations.push(command);
            ledger.registerCommand(command);
        },
        reset: ledger.resetSource,
        forget: ledger.forgetSourceEntries,
    };
    const bookmarkItems = ref<IPdfBookmarkEntry[]>([]);
    const bookmarksDirty = ref(false);
    const totalPages = ref(1);
    const pageLabelState = usePageLabelState({ pdfDocument: ref(null), totalPages, markDirty: vi.fn() });
    const { pageLabels, pageLabelRanges, pageLabelModel, pageLabelsDirty, restorePageLabelRanges } = pageLabelState;
    restorePageLabelRanges([{ startPage: 1, style: 'D', prefix: '', startNumber: 1 }]);

    return {
        bookmarkItems,
        bookmarksDirty,
        pageLabels,
        pageLabelModel,
        pageLabelRanges,
        pageLabelsDirty,
        totalPages,
        ledger,
        registrations,
        history: {
            ...useWorkspaceMetadataHistory({
                bookmarkItems,
                bookmarksDirty,
                restorePageLabelRanges,
                pageLabelRanges,
                pageLabelsDirty,
                commandSink,
            }),
            canUndoMetadata: ledger.canUndoTimeline,
            undoMetadata: ledger.undoTimeline,
            redoMetadata: ledger.redoTimeline,
        },
    };
}

describe('useWorkspaceMetadataHistory', () => {
    it('keeps an unresolved bookmark read clean when page labels synchronize first', () => {
        const { bookmarkItems, bookmarksDirty, pageLabelRanges, pageLabelsDirty, history } = createHistory();
        bookmarkItems.value = [
            {
                title: 'Imported',
                pageIndex: requirePageIndex(0),
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ];
        history.resetToCurrentState();
        // A working-copy reload clears the outline before its independent read completes.
        bookmarkItems.value = [];
        pageLabelRanges.value = [
            {
                startPage: 1,
                style: 'D',
                prefix: 'New ',
                startNumber: 1,
            },
        ];
        history.markCurrentStateClean('pageLabelRanges');
        expect(bookmarksDirty.value).toBe(false);
        expect(pageLabelsDirty.value).toBe(false);
    });

    it('releases discarded inverse payloads without letting an old command undo a new edit', async () => {
        const { bookmarkItems, history, registrations } = createHistory();
        history.resetToCurrentState();
        const bookmark = (title: string): IPdfBookmarkEntry => ({
            title,
            pageIndex: requirePageIndex(0),
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: [],
        });
        bookmarkItems.value = [bookmark('Old edit')];
        history.recordCurrentState();
        const discarded = registrations[0]!;
        history.resetToCurrentState();
        bookmarkItems.value = [bookmark('New edit')];
        history.recordCurrentState();

        expect(await discarded.undo()).toBe(false);
        expect(await discarded.cmd()).toBe(false);
        expect(bookmarkItems.value[0]?.title).toBe('New edit');
        expect(await history.undoMetadata()).toBe(true);
        expect(bookmarkItems.value[0]?.title).toBe('Old edit');
    });

    it('tracks bookmark and page label snapshots with undo/redo', async () => {
        const { bookmarkItems, pageLabels, pageLabelRanges, bookmarksDirty, pageLabelsDirty, history } = createHistory();

        history.resetToCurrentState();

        bookmarkItems.value = [
            {
                title: 'Chapter 1',
                pageIndex: requirePageIndex(0),
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ];
        history.recordCurrentState();

        const importedRanges: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: 'D',
                prefix: 'Imported ',
                startNumber: 1,
            },
        ];
        pageLabelRanges.value = importedRanges;
        pageLabels.value = ['Imported 1'];
        history.markCurrentStateClean('pageLabelRanges');
        expect(bookmarksDirty.value).toBe(true);
        expect(await history.undoMetadata()).toBe(true);
        expect(bookmarkItems.value).toEqual([]);
        expect(pageLabelRanges.value).toEqual(importedRanges);
        expect(pageLabels.value).toEqual(['Imported 1']);
        expect(await history.redoMetadata()).toBe(true);
        expect(pageLabelRanges.value).toEqual(importedRanges);

        pageLabels.value = ['i'];
        pageLabelRanges.value = [
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
        ];
        history.recordCurrentState();

        expect(history.canUndoMetadata.value).toBe(true);
        expect(bookmarksDirty.value).toBe(true);
        expect(pageLabelsDirty.value).toBe(true);

        expect(await history.undoMetadata()).toBe(true);
        expect(pageLabelRanges.value).toEqual([
            {
                startPage: 1,
                style: 'D',
                prefix: 'Imported ',
                startNumber: 1,
            },
        ]);
        expect(pageLabels.value).toEqual(['Imported 1']);
        expect(bookmarkItems.value).toEqual([
            {
                title: 'Chapter 1',
                pageIndex: 0,
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ]);
        expect(bookmarksDirty.value).toBe(true);
        expect(pageLabelsDirty.value).toBe(false);

        expect(await history.undoMetadata()).toBe(true);
        expect(bookmarkItems.value).toEqual([]);
        expect(bookmarksDirty.value).toBe(false);

        expect(await history.redoMetadata()).toBe(true);
        expect(bookmarkItems.value).toEqual([
            {
                title: 'Chapter 1',
                pageIndex: 0,
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ]);
    });

    it('preserves undo history when the current metadata state is marked clean after save', async () => {
        const { bookmarkItems, bookmarksDirty, history } = createHistory();

        history.resetToCurrentState();

        bookmarkItems.value = [
            {
                title: 'Saved bookmark',
                pageIndex: requirePageIndex(0),
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ];
        history.recordCurrentState();
        expect(bookmarksDirty.value).toBe(true);

        history.markCurrentStateClean();

        expect(bookmarksDirty.value).toBe(false);
        expect(history.canUndoMetadata.value).toBe(true);

        expect(await history.undoMetadata()).toBe(true);
        expect(bookmarkItems.value).toEqual([]);
        expect(bookmarksDirty.value).toBe(true);

        expect(await history.redoMetadata()).toBe(true);
        expect(bookmarkItems.value).toEqual([
            {
                title: 'Saved bookmark',
                pageIndex: 0,
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ]);
        expect(bookmarksDirty.value).toBe(false);
    });

    it('records edits that return metadata to the clean snapshot as undoable', async () => {
        const { bookmarkItems, bookmarksDirty, history } = createHistory();

        history.resetToCurrentState();

        bookmarkItems.value = [
            {
                title: 'Transient bookmark',
                pageIndex: requirePageIndex(0),
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ];
        history.recordCurrentState();

        bookmarkItems.value = [];
        history.recordCurrentState();

        expect(bookmarksDirty.value).toBe(false);
        expect(history.canUndoMetadata.value).toBe(true);

        expect(await history.undoMetadata()).toBe(true);
        expect(bookmarkItems.value).toEqual([
            {
                title: 'Transient bookmark',
                pageIndex: 0,
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ]);
        expect(bookmarksDirty.value).toBe(true);
    });
});
