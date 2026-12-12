import { describe, expect, it } from 'vitest';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { requirePageIndex } from '@contracts/pageNumbers';
import { createAgentPageLabelPlan, createAgentPageLabelSnapshot } from '@app/modules/workspace-shell/agent/createDocumentAgentPageLabels';
import { createAgentBookmarkPlan, createAgentBookmarkSnapshot } from '@app/modules/workspace-shell/agent/createDocumentAgentBookmarks';

const DEFAULT_RANGES = [
    {
        startPage: 1,
        style: 'D' as const,
        prefix: '',
        startNumber: 1,
    },
];

function bookmark(overrides: Partial<IPdfBookmarkEntry>): IPdfBookmarkEntry {
    return {
        title: 'Bookmark',
        pageIndex: requirePageIndex(0),
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
        ...overrides,
    };
}

describe('agentMetadataPlans', () => {
    it('previews page numbering from inclusive segments with samples and diffs', () => {
        const plan = createAgentPageLabelPlan({
            input: {
                base: 'default',
                segments: [
                    {
                        startPage: 1,
                        endPage: 3,
                        style: 'roman-lower',
                        startNumber: 1,
                    },
                    {
                        startPage: 4,
                        endPage: 8,
                        style: 'decimal',
                        startNumber: 4,
                    },
                ],
            },
            totalPages: 8,
            currentRanges: DEFAULT_RANGES,
            currentLabels: null,
            dirty: false,
            actionId: 'page_labels.preview',
        });

        expect(plan.inputMode).toBe('segments');
        expect(plan.ranges).toEqual([
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 4,
                style: 'D',
                prefix: '',
                startNumber: 4,
            },
        ]);
        expect(plan.diff).toMatchObject({
            wouldChange: true,
            changedPageCount: 3,
            firstChangedPage: 1,
            lastChangedPage: 3,
        });
        expect(plan.proposed.segments).toEqual([
            expect.objectContaining({
                startPage: 1,
                endPage: 3,
                startLabel: 'i',
                endLabel: 'iii',
            }),
            expect.objectContaining({
                startPage: 4,
                endPage: 8,
                startLabel: '4',
                endLabel: '8',
            }),
        ]);
        expect(plan.proposed.samples).toContainEqual({
            page: 3,
            label: 'iii',
        });
    });

    it('previews nested bookmarks from flat outline entries', () => {
        const plan = createAgentBookmarkPlan({
            input: {
                entries: [
                    {
                        level: 1,
                        title: 'Introduction',
                        page: 1,
                    },
                    {
                        level: 2,
                        title: 'Scope',
                        page: 2,
                    },
                    {
                        level: 1,
                        title: 'Chapter 1',
                        page: 5,
                        bold: true,
                    },
                ],
            },
            currentBookmarks: [],
            totalPages: 8,
            dirty: false,
            untitledTitle: 'Untitled',
            actionId: 'bookmarks.preview_tree',
        });

        expect(plan.inputMode).toBe('flat');
        expect(plan.bookmarks).toEqual([
            expect.objectContaining({
                title: 'Introduction',
                pageIndex: requirePageIndex(0),
                items: [
                    expect.objectContaining({
                        title: 'Scope',
                        pageIndex: 1,
                    }),
                ],
            }),
            expect.objectContaining({
                title: 'Chapter 1',
                pageIndex: 4,
                bold: true,
            }),
        ]);
        expect(plan.diff).toMatchObject({
            wouldChange: true,
            addedCount: 3,
            removedCount: 0,
            updatedCount: 0,
        });
        expect(plan.proposed.flat).toEqual([
            expect.objectContaining({
                path: [0],
                depth: 0,
                title: 'Introduction',
            }),
            expect.objectContaining({
                path: [0, 0],
                depth: 1,
                title: 'Scope',
            }),
            expect.objectContaining({
                path: [1],
                depth: 0,
                title: 'Chapter 1',
            }),
        ]);
    });

    it('flags child bookmark clusters that reuse the exact parent destination', () => {
        const plan = createAgentBookmarkPlan({
            input: {
                bookmarks: [
                    {
                        title: 'Lesson 5',
                        page: 10,
                        children: [
                            {
                                title: '10 Paragraph',
                                page: 10,
                            },
                            {
                                title: '11 Paragraph',
                                page: 10,
                            },
                        ],
                    },
                ],
            },
            currentBookmarks: [],
            totalPages: 20,
            dirty: false,
            untitledTitle: 'Untitled',
            actionId: 'bookmarks.preview_tree',
        });

        expect(plan.issues).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    severity: 'error',
                    code: 'bookmark_children_share_parent_destination',
                    path: [0],
                }),
            ]),
        );
    });

    it('allows same-page children when their pageYRatio anchors differ from the parent', () => {
        const plan = createAgentBookmarkPlan({
            input: {
                bookmarks: [
                    {
                        title: 'Lesson 5',
                        page: 10,
                        children: [
                            {
                                title: '10 Paragraph',
                                page: 10,
                                pageYRatio: 0.2,
                            },
                            {
                                title: '11 Paragraph',
                                page: 10,
                                pageYRatio: 0.6,
                            },
                        ],
                    },
                ],
            },
            currentBookmarks: [],
            totalPages: 20,
            dirty: false,
            untitledTitle: 'Untitled',
            actionId: 'bookmarks.preview_tree',
        });

        expect(plan.issues).not.toEqual(
            expect.arrayContaining([expect.objectContaining({ code: 'bookmark_children_share_parent_destination' })]),
        );
    });

    it('reports bookmark validation hints for awkward assistant plans', () => {
        const plan = createAgentBookmarkPlan({
            input: {
                entries: [
                    {
                        depth: 2,
                        title: 'Orphaned deep heading',
                        page: 2,
                    },
                    {
                        depth: 0,
                        title: 'No destination',
                    },
                ],
            },
            currentBookmarks: [
                bookmark({
                    title: 'Old',
                    pageIndex: requirePageIndex(0),
                }),
            ],
            totalPages: 4,
            dirty: false,
            untitledTitle: 'Untitled',
            actionId: 'bookmarks.preview_tree',
        });

        expect(plan.issues).toEqual(
            expect.arrayContaining([
                expect.objectContaining({ code: 'flat_bookmark_missing_parent' }),
                expect.objectContaining({ code: 'bookmark_without_destination' }),
            ]),
        );

        const snapshot = createAgentBookmarkSnapshot(plan.bookmarks, { dirty: false });
        expect(snapshot.summary).toMatchObject({
            rootCount: 2,
            totalCount: 2,
            destinationlessCount: 1,
        });
    });
});

describe('page-label duplicate analysis completeness', () => {
    it('does not claim a partial literal count is a complete mixed-range result', () => {
        const snapshot = createAgentPageLabelSnapshot({
            totalPages: 201,
            dirty: false,
            pageLabelRanges: [
                {
                    startPage: 1,
                    style: null,
                    prefix: 'A1',
                    startNumber: 1,
                },
                {
                    startPage: 101,
                    style: 'D',
                    prefix: 'A',
                    startNumber: 1,
                },
            ],
        });
        expect(snapshot.summary).toMatchObject({
            duplicateLabelCount: null,
            duplicateLabelAnalysisComplete: false,
        });
        expect(snapshot.issues).toContainEqual(
            expect.objectContaining({
                code: 'duplicate_page_label',
                message: expect.stringContaining('at least 100 pages'),
            }),
        );
    });
});
