import type { IPdfBookmarkAction, IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { requirePageIndex } from '@contracts/pageNumbers';
import { describe, expect, it } from 'vitest';
import { areBookmarkEntriesEqual } from '@app/modules/pdf-viewer/engine/pdf-outline-tree/areBookmarkEntriesEqual';
import { cast } from '@tests/helpers/cast';

function createEntry(title: string, overrides: Partial<IPdfBookmarkEntry> = {}): IPdfBookmarkEntry {
    return {
        title,
        pageIndex: requirePageIndex(3),
        pageYRatio: 0.5,
        namedDest: 'anchor',
        bold: false,
        italic: false,
        color: '#112233',
        items: [],
        ...overrides,
    };
}

function createTree(): IPdfBookmarkEntry[] {
    return [
        createEntry('Cover', {
            pageIndex: requirePageIndex(0),
            pageYRatio: null,
            namedDest: null,
            color: null,
        }),
        createEntry('Chapter', {
            items: [
                createEntry('Section one'),
                createEntry('Section two', {
                    pageIndex: requirePageIndex(4),
                    bold: true,
                }),
            ],
        }),
    ];
}

function expectSymmetricEquality(left: IPdfBookmarkEntry[], right: IPdfBookmarkEntry[], expected: boolean) {
    expect(areBookmarkEntriesEqual(left, right)).toBe(expected);
    expect(areBookmarkEntriesEqual(right, left)).toBe(expected);
}

describe('areBookmarkEntriesEqual', () => {
    it('distinguishes original destination kinds and null coordinates that change saved navigation', () => {
        const originalDestination = {
            kind: 'FitH' as const,
            sourceTarget: 0,
            coordinates: [null],
        };
        const left = [createEntry('Source', { originalDestination })];
        expectSymmetricEquality(left, [createEntry('Source', { originalDestination: { ...originalDestination } })], true);
        expectSymmetricEquality(
            left,
            [
                createEntry('Source', {
                    originalDestination: {
                        ...originalDestination,
                        coordinates: [0],
                    },
                }),
            ],
            false,
        );
        expectSymmetricEquality(left, [createEntry('Source')], false);
    });

    it('distinguishes original actions and original named destinations on equal-title bookmarks', () => {
        const uriAction = (url: string): IPdfBookmarkAction => ({
            dict: [
                ['S', { name: 'URI' }],
                ['URI', { literal: Array.from(new TextEncoder().encode(url)) }],
            ],
        });
        const first = createEntry('Link', {
            pageIndex: null,
            pageYRatio: null,
            namedDest: null,
            color: null,
            originalAction: uriAction('https://example.org/first'),
        });
        const second = createEntry('Link', {
            pageIndex: null,
            pageYRatio: null,
            namedDest: null,
            color: null,
            originalAction: uriAction('https://example.org/second'),
        });

        expectSymmetricEquality([first, second], [second, first], false);
        expectSymmetricEquality(
            [first],
            [
                cast<IPdfBookmarkEntry>({
                    originalAction: uriAction('https://example.org/first'),
                    title: 'Link',
                    pageIndex: null,
                    namedDest: null,
                    bold: false,
                    italic: false,
                    color: null,
                    items: [],
                    extra: 'ignored',
                }),
            ],
            true,
        );
        expectSymmetricEquality(
            [createEntry('Named', { originalNamedDest: { literal: [65] } })],
            [createEntry('Named', { originalNamedDest: { hex: [65] } })],
            false,
        );
        expectSymmetricEquality(
            [createEntry('Named', { originalNamedDest: { literal: [65] } })],
            [createEntry('Named', { originalNamedDest: { literal: [65] } })],
            true,
        );
    });

    it('ignores key order, untrimmed titles, and equivalent color spellings', () => {
        const rebuilt: IPdfBookmarkEntry[] = [
            {
                items: [],
                color: null,
                italic: false,
                bold: false,
                namedDest: null,
                pageIndex: requirePageIndex(0),
                title: 'Cover',
            },
            {
                title: '  Chapter  ',
                namedDest: 'anchor',
                pageIndex: requirePageIndex(3),
                pageYRatio: 0.5,
                bold: false,
                italic: false,
                color: '#112233',
                items: [
                    createEntry('Section one'),
                    {
                        title: 'Section two',
                        pageIndex: requirePageIndex(4),
                        pageYRatio: 0.5,
                        namedDest: 'anchor',
                        bold: true,
                        italic: false,
                        color: '#123',
                        items: [],
                    },
                ],
            },
        ];

        expectSymmetricEquality(createTree(), rebuilt, true);
    });

    it.each([
        ['title', { title: 'Renamed' }],
        ['pageIndex', { pageIndex: requirePageIndex(9) }],
    ])('detects a change to the persisted %s field', (_field, overrides) => {
        const changed = createTree();
        changed[1] = createEntry('Chapter', {
            items: changed[1]?.items ?? [],
            ...overrides,
        });

        expectSymmetricEquality(createTree(), changed, false);
    });

    it('detects meaningful sibling reordering at any depth', () => {
        const rootSwapped = createTree().toReversed();
        const childSwapped = createTree();
        const children = childSwapped[1]?.items ?? [];
        childSwapped[1] = createEntry('Chapter', { items: children.toReversed() });

        expectSymmetricEquality(createTree(), rootSwapped, false);
        expectSymmetricEquality(createTree(), childSwapped, false);
    });

    it('detects added and removed nodes', () => {
        const added = createTree();
        const addedChapter = added[1];
        if (addedChapter) {
            added[1] = {
                ...addedChapter,
                items: [...addedChapter.items, createEntry('Section three')],
            };
        }
        const removed = createTree();
        const removedChapter = removed[1];
        if (removedChapter) {
            removed[1] = {
                ...removedChapter,
                items: removedChapter.items.slice(0, -1),
            };
        }

        expectSymmetricEquality(createTree(), added, false);
        expectSymmetricEquality(createTree(), removed, false);
    });

    it('survives entries whose title never made it through a malformed payload', () => {
        const malformed = [
            cast<IPdfBookmarkEntry>({
                pageIndex: 3,
                pageYRatio: 0.5,
                namedDest: 'anchor',
                bold: false,
                italic: false,
                color: '#112233',
                items: [],
            }),
        ];

        expectSymmetricEquality([createEntry('')], malformed, true);
        expectSymmetricEquality([createEntry('Chapter')], malformed, false);
    });
});
