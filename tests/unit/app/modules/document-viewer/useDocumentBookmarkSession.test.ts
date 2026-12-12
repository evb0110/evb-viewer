import { effectScope, nextTick, ref, shallowRef, watch } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import type { IDocumentPageSource } from '@app/modules/document-viewer/source/documentPageSource';
import { useDocumentBookmarkSession } from '@app/modules/document-viewer/bookmarks/useDocumentBookmarkSession';
import { getDocumentBookmarkVisibleRows } from '@app/modules/document-viewer/bookmarks/documentBookmarks';
import { requireDocumentRef } from '@contracts/documentRef';

function createSource(getOutline: NonNullable<IDocumentPageSource['outlineProvider']>['getOutline']): IDocumentPageSource {
    return {
        kind: 'djvu',
        documentRef: requireDocumentRef('/test.djvu'),
        pageCount: 4,
        outlineProvider: { getOutline },
        getPageMetrics: vi.fn(),
        renderPage: vi.fn(),
        dispose: vi.fn(),
    };
}

async function flush() {
    await nextTick();
    await new Promise((resolve) => setTimeout(resolve, 0));
}

describe('useDocumentBookmarkSession', () => {
    it('loads an initially active provider and derives the current active path', async () => {
        const source = shallowRef<IDocumentPageSource | null>(
            createSource(
                vi.fn().mockResolvedValue([
                    {
                        title: 'Part',
                        pageNumber: 1,
                        children: [
                            {
                                title: 'Chapter',
                                pageNumber: 2,
                                children: [],
                            },
                        ],
                    },
                ]),
            ),
        );
        const scope = effectScope();
        const session = scope.run(() =>
            useDocumentBookmarkSession({
                source,
                currentPage: ref(2),
                isActive: ref(true),
            }),
        )!;

        await flush();

        expect(session.items.value[0]?.children[0]?.title).toBe('Chapter');
        expect(session.activeId.value).toBe('document-bookmark-0-0');
        expect(session.activePathIds.value).toEqual(new Set(['document-bookmark-0', 'document-bookmark-0-0']));
        for (const mode of ['current-expanded', 'all-expanded'] as const) {
            session.setDisplayMode(mode);
            session.toggleExpanded('document-bookmark-0');
            expect(
                getDocumentBookmarkVisibleRows(session.items.value, {
                    displayMode: session.displayMode.value,
                    expandedIds: session.expandedIds.value,
                    activePathIds: session.activePathIds.value,
                }).map((row) => row.item.title),
            ).toEqual(['Part']);
        }
        scope.stop();
    });

    it('represents a failed outline load as an error status carrying the reason', async () => {
        const scope = effectScope();
        const session = scope.run(() =>
            useDocumentBookmarkSession({
                source: shallowRef<IDocumentPageSource | null>(
                    createSource(vi.fn().mockRejectedValue(new Error('outline stream is corrupt'))),
                ),
                currentPage: ref(1),
                isActive: ref(true),
            }),
        )!;

        try {
            await flush();

            expect(session.status.value).toBe('error');
            expect(session.error.value).toBe('outline stream is corrupt');
            expect(session.items.value).toEqual([]);
        } finally {
            scope.stop();
        }
    });
    it('collapses only the clicked branch after Expand all', async () => {
        const outline = [
            {
                title: 'Part 1',
                pageNumber: 1,
                children: [{ title: 'Chapter 1', pageNumber: 1, children: [] }],
            },
            {
                title: 'Part 2',
                pageNumber: 3,
                children: [{ title: 'Chapter 2', pageNumber: 3, children: [] }],
            },
        ];
        const scope = effectScope();
        const session = scope.run(() =>
            useDocumentBookmarkSession({
                source: shallowRef<IDocumentPageSource | null>(createSource(vi.fn().mockResolvedValue(outline))),
                currentPage: ref(1),
                isActive: ref(true),
            }),
        )!;

        try {
            await flush();
            session.setDisplayMode('all-expanded');
            session.toggleExpanded('document-bookmark-1');

            expect(
                getDocumentBookmarkVisibleRows(session.items.value, {
                    displayMode: session.displayMode.value,
                    expandedIds: session.expandedIds.value,
                    activePathIds: session.activePathIds.value,
                }).map((row) => row.item.title),
            ).toEqual(['Part 1', 'Chapter 1', 'Part 2']);
        } finally {
            scope.stop();
        }
    });

    it('keeps a settled outline when the panel is reopened and reloads it for a new source', async () => {
        const outline = [{ title: 'Part', pageNumber: 1, children: [] }];
        const firstOutline = vi.fn().mockResolvedValue(outline);
        const source = shallowRef<IDocumentPageSource | null>(createSource(firstOutline));
        const isActive = ref(true);
        const scope = effectScope();
        const session = scope.run(() =>
            useDocumentBookmarkSession({
                source,
                currentPage: ref(1),
                isActive,
            }),
        )!;

        try {
            await flush();
            const settledItems = session.items.value;
            const statuses: string[] = [];
            const stopStatusWatch = watch(session.status, (status) => statuses.push(status), { flush: 'sync' });

            isActive.value = false;
            await flush();
            isActive.value = true;
            await flush();
            stopStatusWatch();

            expect(firstOutline).toHaveBeenCalledTimes(1);
            expect(statuses).toEqual([]);
            expect(session.items.value).toBe(settledItems);

            const nextOutline = vi.fn().mockResolvedValue([{ title: 'Other', pageNumber: 1, children: [] }]);
            source.value = createSource(nextOutline);
            await flush();

            expect(nextOutline).toHaveBeenCalledTimes(1);
            expect(session.items.value[0]?.title).toBe('Other');
        } finally {
            scope.stop();
        }
    });

    it('retries a failed outline load when the panel is reopened', async () => {
        const getOutline = vi
            .fn()
            .mockRejectedValueOnce(new Error('busy'))
            .mockResolvedValue([{ title: 'Part', pageNumber: 1, children: [] }]);
        const isActive = ref(true);
        const scope = effectScope();
        const session = scope.run(() =>
            useDocumentBookmarkSession({
                source: shallowRef<IDocumentPageSource | null>(createSource(getOutline)),
                currentPage: ref(1),
                isActive,
            }),
        )!;

        try {
            await flush();
            expect(session.status.value).toBe('error');

            isActive.value = false;
            await flush();
            isActive.value = true;
            await flush();

            expect(getOutline).toHaveBeenCalledTimes(2);
            expect(session.status.value).toBe('ready');
        } finally {
            scope.stop();
        }
    });
});
