import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { linkSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
    applyPageMetadataRemap,
    remapPageMetadata,
    resolvePageMetadataSourceTargets,
} from '@electron/features/page-ops/main/pageMetadataRemap';
import { requirePageIndex } from '@contracts/pageNumbers';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';

const mocks = vi.hoisted(() => ({
    runDesktopEngine: vi.fn(),
}));

vi.mock('@electron/engine', () => ({
    runDesktopEngine: (...args: unknown[]) => mocks.runDesktopEngine(...args),
}));

const bookmark = (title: string, pageIndex: number | null, items: IPdfBookmarkEntry[] = []): IPdfBookmarkEntry => ({
    title,
    pageIndex: pageIndex === null ? null : requirePageIndex(pageIndex),
    namedDest: pageIndex === null ? 'named' : null,
    bold: false,
    italic: false,
    color: null,
    items,
});

let tempRoot = '';

describe('page metadata remap', () => {
    beforeEach(() => {
        tempRoot = mkdtempSync(join(tmpdir(), 'evb-page-metadata-remap-'));
        mocks.runDesktopEngine.mockReset();
        mocks.runDesktopEngine.mockImplementation(async (job: { kind: string }) =>
            job.kind === 'pdf-structure'
                ? { output: null, report: { pageCount: 2, warnings: [] } }
                : { output: null, report: { pageCount: 2, bytes: 0, appended: false, data: [] } },
        );
    });

    afterEach(() => {
        rmSync(tempRoot, {
            force: true,
            recursive: true,
        });
    });

    it('resolves source references before renumbering and promotes children of removed pages', async () => {
        const child = {
            ...bookmark('child', null),
            namedDest: null,
            originalDestination: {
                sourceTarget: {
                    num: 7,
                    gen: 0,
                },
                kind: 'Fit' as const,
                coordinates: [],
            },
        };
        const pending = {
            ...bookmark('pending', null, [child]),
            namedDest: null,
            originalDestination: {
                sourceTarget: {
                    num: 4,
                    gen: 0,
                },
                kind: 'FitH' as const,
                coordinates: [null],
            },
        };
        const metadata = {
            bookmarks: [pending],
            untitledBookmarkLabel: 'Untitled',
        };
        mocks.runDesktopEngine.mockImplementation(async (job: { kind: string }) =>
            job.kind === 'pdf-structure'
                ? { output: null, report: { pageCount: 2, warnings: [] } }
                : {
                      output: null,
                      report: {
                          pageCount: 2,
                          bytes: 0,
                          appended: false,
                          data: {
                              bookmarks: [
                                  {
                                      ...pending,
                                      pageIndex: 1,
                                      originalDestination: {
                                          ...pending.originalDestination,
                                          sourceTarget: 1,
                                      },
                                      items: [
                                          {
                                              ...child,
                                              pageIndex: 0,
                                              originalDestination: {
                                                  ...child.originalDestination,
                                                  sourceTarget: 0,
                                              },
                                          },
                                      ],
                                  },
                              ],
                          },
                      },
                  },
        );
        const source = await resolvePageMetadataSourceTargets(metadata, '/source.pdf', {
            signal: new AbortController().signal,
            cancelGroup: 'test',
        });
        const moved = remapPageMetadata(source!, {
            previousPageCount: 2,
            pages: [{ fromPageNumber: 2 }, { fromPageNumber: 1 }],
        });
        expect(moved.bookmarks?.items[0]?.pageIndex).toBe(0);
        expect(moved.bookmarks?.items[0]?.originalDestination?.sourceTarget).toBe(0);
        const deleted = remapPageMetadata(source!, {
            previousPageCount: 2,
            pages: [{ fromPageNumber: 1 }],
        });
        expect(deleted.bookmarks?.items.map((item) => item.title)).toEqual(['child']);
        expect(deleted.bookmarks?.items[0]?.originalDestination?.sourceTarget).toBe(0);
    });

    it("leaves the document's own page labels to the page engine and remaps unsaved ones as ranges", async () => {
        mocks.runDesktopEngine.mockResolvedValue({
            output: null,
            report: {
                pageCount: 4,
                bytes: 0,
                appended: false,
                data: {
                    bookmarks: [],
                    pageLabels: [
                        { pageIndex: 0, style: 'r', prefix: 'front-' },
                        { pageIndex: 2, style: 'D', prefix: 'chapter-' },
                    ],
                },
            },
        });
        const front = { startPage: 1, style: 'r' as const, prefix: 'front-', startNumber: 1 };
        const read = (prefix: string) =>
            resolvePageMetadataSourceTargets(
                {
                    pageLabels: ['front-i', 'front-ii', `${prefix}1`, `${prefix}2`],
                    pageLabelRanges: [front, { startPage: 3, style: 'D', prefix, startNumber: 1 }],
                    bookmarks: [],
                    untitledBookmarkLabel: 'Untitled',
                },
                '/source.pdf',
                { signal: new AbortController().signal, cancelGroup: 'test' },
            );
        const deleteThird = { previousPageCount: 4, pages: [{ fromPageNumber: 1 }, { fromPageNumber: 2 }, { fromPageNumber: 4 }] };

        expect(remapPageMetadata((await read('chapter-'))!, deleteThird).pageLabels).toBeUndefined();
        expect(remapPageMetadata((await read('part-'))!, deleteThird).pageLabels?.ranges).toEqual([
            front,
            { startPage: 3, style: 'D', prefix: 'part-', startNumber: 2 },
        ]);
    });

    it('remaps exact labels and bookmark destinations through reorder/delete/insert', () => {
        const result = remapPageMetadata(
            {
                pageLabels: ['i', 'ii', '1', '2'],
                bookmarks: [bookmark('deleted parent', 1, [bookmark('surviving child', 3)]), bookmark('first', 0), bookmark('named', null)],
                untitledBookmarkLabel: 'Untitled',
            },
            {
                previousPageCount: 4,
                pages: [{ fromPageNumber: 4 }, { insertedId: 'inserted' }, { fromPageNumber: 1 }, { fromPageNumber: 3 }],
            },
        );

        const pageLabels = result.pageLabels;
        const bookmarks = result.bookmarks;
        expect(pageLabels).toBeDefined();
        expect(bookmarks).toBeDefined();
        if (!pageLabels || !bookmarks) {
            throw new Error('known metadata was not remapped');
        }
        expect(pageLabels.ranges.map((range) => range.prefix)).toEqual(['2', '2', 'i', '1']);
        expect(bookmarks.items).toEqual([
            expect.objectContaining({
                title: 'surviving child',
                pageIndex: 0,
            }),
            expect.objectContaining({
                title: 'first',
                pageIndex: 2,
            }),
            expect.objectContaining({
                title: 'named',
                pageIndex: null,
                namedDest: 'named',
            }),
        ]);
    });

    it('remaps compact ranges without materializing the compatibility label array', () => {
        const result = remapPageMetadata(
            {
                pageLabels: null,
                pageLabelRanges: [
                    {
                        startPage: 1,
                        style: 'r',
                        prefix: '',
                        startNumber: 1,
                    },
                    {
                        startPage: 3,
                        style: 'D',
                        prefix: 'A-',
                        startNumber: 1,
                    },
                ],
                untitledBookmarkLabel: 'Untitled',
            },
            {
                previousPageCount: 4,
                pages: [{ fromPageNumber: 4 }, { insertedId: 'inserted' }, { fromPageNumber: 1 }, { fromPageNumber: 3 }],
            },
        );

        expect(result.pageLabels?.ranges).toEqual([
            {
                startPage: 1,
                style: 'D',
                prefix: 'A-',
                startNumber: 2,
            },
            {
                startPage: 2,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 3,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 4,
                style: 'D',
                prefix: 'A-',
                startNumber: 1,
            },
        ]);
    });

    it('keeps implicit decimal labels before a sparse first compact range', () => {
        const result = remapPageMetadata(
            {
                pageLabels: null,
                pageLabelRanges: [
                    {
                        startPage: 3,
                        style: 'r',
                        prefix: '',
                        startNumber: 1,
                    },
                ],
                untitledBookmarkLabel: 'Untitled',
            },
            {
                previousPageCount: 4,
                pages: [{ fromPageNumber: 1 }, { fromPageNumber: 2 }, { fromPageNumber: 3 }, { fromPageNumber: 4 }],
            },
        );

        expect(result.pageLabels?.ranges).toEqual([
            {
                startPage: 1,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 3,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
        ]);
    });

    it('refuses a metadata remap when the working-copy inode is shared', async () => {
        const originalPath = join(tempRoot, 'original.pdf');
        const workingCopyPath = join(tempRoot, 'working.pdf');
        writeFileSync(originalPath, 'pdf');
        linkSync(originalPath, workingCopyPath);

        await expect(
            applyPageMetadataRemap({
                workingCopyPath,
                delta: {
                    previousPageCount: 1,
                    pages: [{ fromPageNumber: 1 }],
                },
                metadataSnapshot: {
                    pageLabels: ['1'],
                    bookmarks: [],
                    untitledBookmarkLabel: 'Untitled',
                },
                signal: new AbortController().signal,
                cancelGroup: 'page-remap-shared-inode',
            }),
        ).rejects.toThrow('exclusively owned working-copy inode');
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();
    });
});
