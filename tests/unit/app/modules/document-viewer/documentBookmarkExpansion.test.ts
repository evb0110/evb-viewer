import { describe, expect, it } from 'vitest';
import {
    getDocumentBookmarkVisibleRows,
    toggleDocumentBookmarkExpansion,
    type IDocumentBookmarkDisplayState,
    type IDocumentBookmarkTreeItem,
} from '@app/modules/document-viewer/bookmarks/documentBookmarks';

function bookmark(id: string, children: IDocumentBookmarkTreeItem[] = []): IDocumentBookmarkTreeItem {
    return {
        id,
        title: id,
        pageNumber: null,
        children,
    };
}

const items = [bookmark('a', [bookmark('a1', [bookmark('a1x')]), bookmark('a2')]), bookmark('b', [bookmark('b1')]), bookmark('c')];
const branchIds = ['a', 'a1', 'b'];

function visibleIds(display: IDocumentBookmarkDisplayState) {
    return getDocumentBookmarkVisibleRows(items, display).map((row) => row.item.id);
}

describe('toggleDocumentBookmarkExpansion', () => {
    it('collapses only the clicked branch after Expand all', () => {
        const display: IDocumentBookmarkDisplayState = {
            displayMode: 'all-expanded',
            expandedIds: new Set(),
            activePathIds: new Set(),
        };

        const next = toggleDocumentBookmarkExpansion('b', display, branchIds);

        expect(next.displayMode).toBe('top-level');
        expect(
            visibleIds({
                ...next,
                activePathIds: display.activePathIds,
            }),
        ).toEqual(['a', 'a1', 'a1x', 'a2', 'b', 'c']);
    });

    it('keeps the current path open when collapsing another expanded branch', () => {
        const display: IDocumentBookmarkDisplayState = {
            displayMode: 'current-expanded',
            expandedIds: new Set(['b']),
            activePathIds: new Set(['a', 'a1', 'a1x']),
        };

        const next = toggleDocumentBookmarkExpansion('b', display, branchIds);

        expect(
            visibleIds({
                ...next,
                activePathIds: display.activePathIds,
            }),
        ).toEqual(['a', 'a1', 'a1x', 'a2', 'b', 'c']);
    });

    it('expands a collapsed branch on top of the manual set', () => {
        const display: IDocumentBookmarkDisplayState = {
            displayMode: 'top-level',
            expandedIds: new Set(['a']),
            activePathIds: new Set(),
        };

        const next = toggleDocumentBookmarkExpansion('b', display, branchIds);

        expect(next.expandedIds).toEqual(new Set(['a', 'b']));
        expect(display.expandedIds).toEqual(new Set(['a']));
    });
});
