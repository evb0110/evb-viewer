import { describe, expect, it } from 'vitest';
import { PAGE_OPS_PLATFORM_FEATURE } from '@contracts/pageOpsPlatformFeature';
import { invertPageIdentityDelta, mapPageNumberThroughPageIdentityDelta, type IPageIdentityDelta } from '@contracts/electronApiPageOps';
import { requirePageNumber } from '@contracts/pageNumbers';

describe('page identity history round trips', () => {
    const cases: Array<{
        name: string;
        delta: IPageIdentityDelta;
        forward: Array<number | null>;
    }> = [
        {
            name: 'legacy deletion and insertion',
            delta: {
                previousPageCount: 3,
                pages: [{ fromPageNumber: 2 }, { insertedId: 'new' }, { fromPageNumber: 3 }],
            },
            forward: [null, 1, 3],
        },
        {
            name: 'compact deletion',
            delta: {
                previousPageCount: 3,
                nextPageCount: 2,
                ranges: [
                    {
                        kind: 'delete',
                        fromPageNumber: 1,
                        count: 1,
                    },
                    {
                        kind: 'retain',
                        fromPageNumber: 2,
                        toPageNumber: 1,
                        count: 2,
                    },
                ],
            },
            forward: [null, 1, 2],
        },
        {
            name: 'compact insertion',
            delta: {
                previousPageCount: 2,
                nextPageCount: 3,
                ranges: [
                    {
                        kind: 'insert',
                        toPageNumber: 1,
                        count: 1,
                        identitySeed: 'new',
                    },
                    {
                        kind: 'retain',
                        fromPageNumber: 1,
                        toPageNumber: 2,
                        count: 2,
                    },
                ],
            },
            forward: [2, 3],
        },
        {
            name: 'move with a touched page',
            delta: {
                previousPageCount: 3,
                nextPageCount: 3,
                ranges: [
                    {
                        kind: 'move',
                        fromPageNumber: 3,
                        toPageNumber: 1,
                        count: 1,
                    },
                    {
                        kind: 'retain',
                        fromPageNumber: 1,
                        toPageNumber: 2,
                        count: 2,
                    },
                    {
                        kind: 'touch',
                        toPageNumber: 1,
                        count: 1,
                        reason: 'rotate',
                    },
                ],
            },
            forward: [2, 3, 1],
        },
    ];
    it.each(cases)('returns surviving content through $name', ({ delta, forward }) => {
        const inverse = invertPageIdentityDelta(delta);
        expect(inverse.nextPageCount).toBe(delta.previousPageCount);
        for (const [index, destination] of forward.entries()) {
            expect(mapPageNumberThroughPageIdentityDelta(delta, requirePageNumber(index + 1))).toBe(destination);
            if (destination !== null) {
                expect(mapPageNumberThroughPageIdentityDelta(inverse, requirePageNumber(destination))).toBe(index + 1);
            }
        }
    });
    it('has no predecessor for an inserted page when undone', () => {
        const inverse = invertPageIdentityDelta(cases[2]!.delta);
        expect(mapPageNumberThroughPageIdentityDelta(inverse, requirePageNumber(1))).toBeNull();
    });
});

describe('page ops platform feature schemas', () => {
    const channels = PAGE_OPS_PLATFORM_FEATURE.invokeChannels;
    const codecs = PAGE_OPS_PLATFORM_FEATURE.ipcCodecs;

    it('rejects unordered compact page-label ranges at the IPC boundary', () => {
        const codec = codecs[channels.rotate]!;
        expect(() =>
            codec.decodeArgs(
                codec.encodeArgs([
                    '/tmp/work.pdf',
                    [1],
                    3,
                    90,
                    {
                        metadataSnapshot: {
                            pageLabelRanges: [
                                {
                                    startPage: 2,
                                    style: 'D',
                                    prefix: '',
                                    startNumber: 1,
                                },
                                {
                                    startPage: 2,
                                    style: 'D',
                                    prefix: '',
                                    startNumber: 2,
                                },
                            ],
                            untitledBookmarkLabel: 'Untitled',
                        },
                    },
                ]),
            ),
        ).toThrow('pageLabelRanges');
    });

    it.each([1.01, Number.NaN])('validates bookmark offsets at the IPC boundary: %s', (pageYRatio) => {
        const codec = codecs[channels.reorder]!;
        const decode = () =>
            codec.decodeArgs(
                codec.encodeArgs([
                    '/tmp/work.pdf',
                    [1],
                    {
                        metadataSnapshot: {
                            bookmarks: [
                                {
                                    title: 'Bookmark',
                                    pageIndex: 0,
                                    pageYRatio,
                                    namedDest: null,
                                    bold: false,
                                    italic: false,
                                    color: null,
                                    items: [],
                                },
                            ],
                            untitledBookmarkLabel: 'Untitled',
                        },
                    },
                ]),
            );
        if (pageYRatio === null || (Number.isFinite(pageYRatio) && pageYRatio >= 0 && pageYRatio <= 1)) {
            expect(decode()[2]?.metadataSnapshot?.bookmarks?.[0]?.pageYRatio).toBe(pageYRatio);
        } else {
            expect(decode).toThrow('pageYRatio');
        }
    });

    it('preserves pageIdentityDelta through mutation and insert result decoders', () => {
        const documentRevision = {
            version: 1,
            token: 'revision-token',
            documentRef: '/tmp/work.pdf',
            authority: 'electron-working-copy',
            contentRevision: 1,
            mintedAt: 1,
        };
        const reorderResult = codecs[channels.reorder]!.decodeResult({
            success: true,
            documentRevision,
            pageCount: 2,
            pageIdentityDelta: {
                previousPageCount: 2,
                pages: [{ fromPageNumber: 2 }, { fromPageNumber: 1 }],
            },
        });
        expect(reorderResult).toEqual({
            success: true,
            documentRevision,
            pageCount: 2,
            pageIdentityDelta: {
                previousPageCount: 2,
                pages: [{ fromPageNumber: 2 }, { fromPageNumber: 1 }],
            },
        });

        const insertResult = codecs[channels.insert]!.decodeResult({
            success: true,
            documentRevision,
            pageIdentityDelta: {
                previousPageCount: 1,
                pages: [{ fromPageNumber: 1 }, { insertedId: 'inserted:1' }],
            },
        });
        expect(insertResult).toEqual({
            success: true,
            documentRevision,
            pageIdentityDelta: {
                previousPageCount: 1,
                pages: [{ fromPageNumber: 1 }, { insertedId: 'inserted:1' }],
            },
        });

        expect(() =>
            codecs[channels.delete]!.decodeResult({
                success: true,
                documentRevision,
                pageIdentityDelta: {
                    previousPageCount: 1,
                    pages: [{}],
                },
            }),
        ).toThrow('pageIdentityDelta.pages entries must carry fromPageNumber or insertedId');

        const moveResult = codecs[channels.move]!.decodeResult({
            success: true,
            documentRevision,
            pageCount: 1_000_000,
            pageIdentityDelta: {
                previousPageCount: 1_000_000,
                nextPageCount: 1_000_000,
                ranges: [
                    {
                        kind: 'retain',
                        fromPageNumber: 1,
                        toPageNumber: 1,
                        count: 1,
                    },
                    {
                        kind: 'move',
                        fromPageNumber: 2,
                        toPageNumber: 1,
                        count: 1,
                    },
                ],
            },
        });
        expect(moveResult).toMatchObject({ pageIdentityDelta: { nextPageCount: 1_000_000 } });
        expect(moveResult).not.toHaveProperty('pageIdentityDelta.pages');
    });
});
