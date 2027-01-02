import type { IPdfDocument, IPdfPage } from '@app/types/pdfDocument';
import { describe, expect, it, vi } from 'vitest';
import type { IBookmarkItem } from '@app/types/pdfOutline';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import {
    buildOutlineFromBookmarkEntries,
    createBookmarkPageIndex,
    flattenBookmarks,
    normalizeBookmarkColor,
    resolveActiveBookmarkFromPageIndex,
    resolveBookmarkDestinationTarget,
    resolveBookmarkPageTargets,
    summarizeBookmarkStyles,
} from '@app/utils/pdfOutlineHelpers';
import { cast } from '@tests/helpers/cast';
import { requirePageIndex } from '@contracts/pageNumbers';
import type { TPageIndex } from '@contracts/pageNumbers';

type TOutlinePdfDocumentStub = Pick<IPdfDocument, 'numPages' | 'getDestination' | 'getPageIndex' | 'getPage'>;
type TPdfPageView = [number, number, number, number];

function createPdfPageStub(view: TPdfPageView = [0, 0, 612, 792], rotation = 0): IPdfPage {
    return cast<IPdfPage>({
        view,
        rotate: rotation,
        getViewport: vi.fn((options?: { scale: number; rotation?: number }) => {
            const effectiveRotation = (((options?.rotation ?? rotation) % 360) + 360) % 360;
            const [left, bottom, right, top] = view;
            const width = right - left;
            const height = top - bottom;
            const transform =
                effectiveRotation === 90
                    ? [0, 1, 1, 0, -bottom, -left]
                    : effectiveRotation === 180
                      ? [-1, 0, 0, 1, right, -bottom]
                      : effectiveRotation === 270
                        ? [0, -1, -1, 0, top, right]
                        : [1, 0, 0, -1, -left, top];
            return {
                width: effectiveRotation % 180 === 0 ? width : height,
                height: effectiveRotation % 180 === 0 ? height : width,
                transform,
                convertToViewportPoint: (x: number, y: number) => [
                    transform[0]! * x + transform[2]! * y + transform[4]!,
                    transform[1]! * x + transform[3]! * y + transform[5]!,
                ],
            };
        }),
    });
}

function createPdfDocumentStub(overrides: Partial<TOutlinePdfDocumentStub> = {}): IPdfDocument {
    const base: TOutlinePdfDocumentStub = {
        numPages: 10,
        getDestination: vi.fn(async (_name: string) => null),
        getPageIndex: vi.fn(async (_ref: unknown) => 0),
        getPage: vi.fn(async (_pageNumber: number): Promise<IPdfPage> => createPdfPageStub()),
    };
    return {
        ...base,
        ...overrides,
    } as IPdfDocument;
}

function createBookmark(id: string, pageIndex: number | null): IBookmarkItem {
    return {
        id,
        title: id,
        dest: null,
        pageIndex: pageIndex === null ? null : Number.isNaN(pageIndex) ? cast<TPageIndex>(pageIndex) : requirePageIndex(pageIndex),
        bold: false,
        italic: false,
        color: null,
        items: [],
    };
}

function createDeepBookmarkEntry(depth: number): IPdfBookmarkEntry {
    let entry: IPdfBookmarkEntry | null = null;
    for (let index = depth - 1; index >= 0; index -= 1) {
        entry = {
            title: `child-${index}`,
            pageIndex: null,
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: entry ? [entry] : [],
        };
    }
    return entry!;
}

function countOutlineDepth(items: Array<{ items?: readonly unknown[] | undefined }>) {
    let depth = 0;
    let current = items[0] ?? null;
    while (current) {
        depth += 1;
        current = Array.isArray(current.items) ? ((current.items[0] as { items?: unknown[] } | undefined) ?? null) : null;
    }
    return depth;
}

describe('pdfOutlineHelpers', () => {
    it('normalizes bookmark color values', () => {
        expect(normalizeBookmarkColor('#abc')).toBe('#aabbcc');
        expect(normalizeBookmarkColor('  #A1b2C3  ')).toBe('#a1b2c3');
        expect(normalizeBookmarkColor('blue')).toBeNull();
    });

    it('projects more than ten thousand pending bookmark entries without truncation', () => {
        const source = Array.from({ length: 10_001 }, (_, index) => ({
            title: `entry-${index}`,
            pageIndex: requirePageIndex(index),
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: [],
        }));

        let id = 0;
        const items = buildOutlineFromBookmarkEntries(source, () => {
            const currentId = id;
            id += 1;
            return `bookmark-${currentId}`;
        });

        expect(items).toHaveLength(10_001);
        expect(items[10_000]?.title).toBe('entry-10000');
    });

    it('projects deeply nested bookmark entries without recursive stack growth', () => {
        const root = createDeepBookmarkEntry(320);

        const resolved = buildOutlineFromBookmarkEntries([root], () => 'bookmark-id');

        expect(resolved[0]?.title).toBe('child-0');
        expect(countOutlineDepth(resolved)).toBe(256);
    });

    it('projects pending bookmark entries into visible outline items without PDF.js', () => {
        let bookmarkId = 0;

        const resolved = buildOutlineFromBookmarkEntries(
            [
                {
                    title: 'Contents',
                    pageIndex: requirePageIndex(4),
                    namedDest: 'page-5',
                    bold: true,
                    italic: false,
                    color: '#ABC',
                    items: [
                        {
                            title: 'Chapter',
                            pageIndex: cast<TPageIndex>(10.8),
                            pageYRatio: 0.42,
                            namedDest: null,
                            bold: false,
                            italic: true,
                            color: '#123456',
                            items: [],
                        },
                    ],
                },
            ],
            () => {
                const id = `bookmark-${bookmarkId}`;
                bookmarkId += 1;
                return id;
            },
        );

        expect(resolved).toEqual([
            {
                id: 'bookmark-0',
                title: 'Contents',
                dest: 'page-5',
                pageIndex: 4,
                bold: true,
                italic: false,
                color: '#aabbcc',
                items: [
                    {
                        id: 'bookmark-1',
                        title: 'Chapter',
                        dest: null,
                        pageIndex: 10,
                        pageYRatio: 0.42,
                        bold: false,
                        italic: true,
                        color: '#123456',
                        items: [],
                    },
                ],
            },
        ]);
    });

    it.each([
        [0, 0.25],
        [90, 0.25],
    ])('maps an imported bookmark through the cropped page view at %s degrees', async (rotation, expected) => {
        const pdfDoc = createPdfDocumentStub({ getPage: async () => createPdfPageStub([60, 80, 460, 320], rotation) });
        const target = await resolveBookmarkDestinationTarget(pdfDoc, [0, { name: 'XYZ' }, 160, 260, null]);
        expect(target?.pageYRatio).toBeCloseTo(expected!);
    });

    it.each([
        [0, 0.25, 0.25],
        [90, 0.75, 0.25],
        [180, 0.75, 0.75],
        [270, 0.25, 0.75],
    ] as const)(
        'maps an /XYZ destination through view rotation %s degrees on a cropped page',
        async (viewRotation, expectedX, expectedY) => {
            const pdfDoc = createPdfDocumentStub({ getPage: async () => createPdfPageStub([60, 80, 460, 320], 0) });
            const target = await resolveBookmarkDestinationTarget(pdfDoc, [0, { name: 'XYZ' }, 160, 260, null], undefined, viewRotation);
            expect(target?.pageXRatio).toBeCloseTo(expectedX);
            expect(target?.pageYRatio).toBeCloseTo(expectedY);
        },
    );

    it('maps /FitH, /FitV, and /FitR destinations through combined page and view rotation', async () => {
        const pdfDoc = createPdfDocumentStub({ getPage: async () => createPdfPageStub([0, 0, 400, 200], 90) });
        // Page rotation 90 + view rotation 90 = 180 degrees.
        const fitH = await resolveBookmarkDestinationTarget(pdfDoc, [0, { name: 'FitH' }, 150], undefined, 90);
        expect(fitH).toEqual({ page: 1, pageYRatio: 0.75 });

        const pdfDocUpright = createPdfDocumentStub({ getPage: async () => createPdfPageStub([0, 0, 400, 200], 0) });
        // /FitV left=100 becomes vertical 0.25 at view rotation 90 degrees.
        const fitV = await resolveBookmarkDestinationTarget(pdfDocUpright, [0, { name: 'FitV' }, 100], undefined, 90);
        expect(fitV).toEqual({ page: 1, pageYRatio: 0.25 });

        // /FitR centers horizontally and aligns the upper edge vertically after rotation.
        const fitR = await resolveBookmarkDestinationTarget(pdfDocUpright, [0, { name: 'FitR' }, 100, 40, 300, 160], undefined, 90);
        expect(fitR?.pageXRatio).toBeCloseTo(0.5);
        expect(fitR?.pageYRatio).toBeCloseTo(0.25);
        expect(fitR?.centerX).toBe(true);
    });

    it('resolves the vertical anchor of a lazily loaded bookmark with its page', async () => {
        const pdfDoc = createPdfDocumentStub({
            numPages: 2,
            getPage: vi.fn(async (_pageNumber: number) => createPdfPageStub([0, 0, 612, 800])),
        });
        const lazyBookmark: IBookmarkItem = {
            ...createBookmark('lazy', null),
            dest: [0, { name: 'XYZ' }, null, 600, null],
        };

        const targets = await resolveBookmarkPageTargets(pdfDoc, [lazyBookmark], new Map(), new Map());

        expect(targets?.get(lazyBookmark)).toEqual({
            pageIndex: 0,
            pageYRatio: 0.25,
        });
    });

    it('stops stale named-destination resolution before scheduling page lookup', async () => {
        const destination = Promise.withResolvers<unknown[] | null>();
        const getDestination = vi.fn(() => destination.promise);
        const getPageIndex = vi.fn(async () => 3);
        const pdfDoc = createPdfDocumentStub({
            getDestination,
            getPageIndex,
        });
        const controller = new AbortController();

        const resolution = resolveBookmarkDestinationTarget(pdfDoc, 'chapter-1', controller.signal);
        expect(getDestination).toHaveBeenCalledOnce();

        controller.abort();
        destination.resolve([
            {
                num: 4,
                gen: 0,
            },
        ]);

        await expect(resolution).rejects.toMatchObject({ name: 'AbortError' });
        expect(getPageIndex).not.toHaveBeenCalled();
    });

    it('resolves /XYZ bookmark top coordinates into normalized page y targets', async () => {
        const getPage = vi.fn(async (_pageNumber: number) => createPdfPageStub([0, 100, 612, 900]));
        const pdfDoc = createPdfDocumentStub({
            numPages: 6,
            getPage,
        });

        await expect(resolveBookmarkDestinationTarget(pdfDoc, [2, { name: 'XYZ' }, null, 500, null])).resolves.toEqual({
            page: 3,
            pageYRatio: 0.5,
        });
        expect(getPage).toHaveBeenCalledWith(3);
    });

    it('preserves an explicitly active bookmark when multiple entries share the current page', () => {
        const bookmarks = [createBookmark('first-on-page', 4), createBookmark('last-on-page', 4), createBookmark('next-page', 5)];

        const index = createBookmarkPageIndex(bookmarks);
        expect(resolveActiveBookmarkFromPageIndex(index, 5, 'first-on-page')?.id).toBe('first-on-page');
    });

    it('prefers the shallower bookmark when a parent and its child share the page', () => {
        const parent = createBookmark('chapter', 4);
        const child = createBookmark('chapter-opening', 4);
        parent.items = [child];

        const index = createBookmarkPageIndex(flattenBookmarks([createBookmark('intro', 0), parent]));
        expect(resolveActiveBookmarkFromPageIndex(index, 5, 'intro')?.id).toBe('chapter');
    });

    it('ignores bookmarks with non-finite page indices', () => {
        const index = createBookmarkPageIndex([createBookmark('chapter', 4), createBookmark('invalid', Number.NaN)]);
        expect(resolveActiveBookmarkFromPageIndex(index, 5, null)?.id).toBe('chapter');
    });

    it('uses the nearest preceding page even when outline destinations are out of order', () => {
        const bookmarks = [
            createBookmark('intro', 0),
            createBookmark('first-on-page', 4),
            createBookmark('last-on-page', 4),
            createBookmark('next-page', 5),
            createBookmark('back-reference', 1),
        ];

        const index = createBookmarkPageIndex(bookmarks);
        expect(resolveActiveBookmarkFromPageIndex(index, 5, 'intro')?.id).toBe('last-on-page');
    });

    it('resolves active bookmarks in a large nested outline with shared and out-of-order destinations', () => {
        const roots: IBookmarkItem[] = [];
        for (let chapter = 0; chapter < 500; chapter += 1) {
            const chapterPage = chapter * 4;
            const childA = createBookmark(`ch-${chapter}-a`, chapterPage);
            const childB = createBookmark(`ch-${chapter}-b`, chapterPage + 2);
            const grandchild = createBookmark(`ch-${chapter}-b-1`, chapterPage + 2);
            childB.items = [grandchild];
            const parent = createBookmark(`ch-${chapter}`, chapterPage);
            parent.items = [childA, childB];
            roots.push(parent);
            if (chapter % 10 === 0) {
                roots.push(createBookmark(`ch-${chapter}-anchor-2`, chapterPage));
            }
        }
        roots.push(createBookmark('appendix-backref', 7));

        const flat = flattenBookmarks(roots);
        const index = createBookmarkPageIndex(flat);

        for (const [page, activeId, expectedId] of [
            [1, null, 'ch-0-anchor-2'],
            [1, 'ch-0', 'ch-0'],
            [1, 'ch-0-a', 'ch-0-a'],
            [3, null, 'ch-0-b'],
            [3, 'ch-0-b-1', 'ch-0-b-1'],
            [5, null, 'ch-1'],
            [8, null, 'appendix-backref'],
            [8, 'ch-1', 'appendix-backref'],
            [41, null, 'ch-10-anchor-2'],
            [1000, null, 'ch-249-b'],
            [1999, null, 'ch-499-b'],
            [2000, 'ch-499-b-1', 'ch-499-b'],
        ] as const) {
            expect(resolveActiveBookmarkFromPageIndex(index, page, activeId)?.id).toBe(expectedId);
        }
    });

    it('reports mixed flags and colors instead of picking one target', () => {
        const items: IBookmarkItem[] = [
            {
                id: 'a',
                title: 'A',
                dest: null,
                pageIndex: requirePageIndex(0),
                bold: true,
                italic: true,
                color: null,
                items: [],
            },
            {
                id: 'b',
                title: 'B',
                dest: null,
                pageIndex: requirePageIndex(1),
                bold: false,
                italic: true,
                color: '#b91c1c',
                items: [],
            },
        ];

        expect(summarizeBookmarkStyles(items)).toEqual({
            targetCount: 2,
            bold: 'mixed',
            italic: 'on',
            color: null,
            colorMixed: true,
        });
        expect(summarizeBookmarkStyles([])).toEqual({
            targetCount: 0,
            bold: 'off',
            italic: 'off',
            color: null,
            colorMixed: false,
        });
    });
});
