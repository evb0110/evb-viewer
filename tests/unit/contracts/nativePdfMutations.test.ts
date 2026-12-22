import { createHash } from 'node:crypto';
import { parseNativePdfSaveReport, mergeNativeAnnotationDeleteEffects } from '@contracts/nativePdfSaveReport';
import { describe, expect, it } from 'vitest';
import {
    PDF_NATIVE_MUTATION_LIMITS,
    normalizePdfNativeAnnotationIdentityBindings,
    normalizePdfNativeMutationSet,
} from '@contracts/nativePdfMutations';
import { requirePageIndex } from '@contracts/pageNumbers';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireLeaseId } from '@contracts/shared';
import { collectExpectedNativeIdentityIds, splitPdfNativeMutationSetIntoBoundedChunks } from '@pdf-core/nativePdfMutationPolicy';
import type { TPdfNativeMutationChunk } from '@pdf-core/nativePdfMutationPolicy';
import type { IPdfNativeShapeAnnotation } from '@contracts/electronApiDocuments';
import type { TPdfNativeMutationContinuationFamily } from '@contracts/nativePdfMutations';

const validNoteTextUpdate = {
    objectNumber: 42,
    generationNumber: 0,
    text: 'Updated note',
};

const validNoteGeometryUpdate = {
    objectNumber: 42,
    generationNumber: 0,
    pageIndex: 1,
    markerRect: {
        left: 0.6,
        top: 0.25,
        width: 0.15,
        height: 0.12,
    },
    color: '#336699',
    open: true,
};

const validFreeTextNote = {
    pageIndex: 0,
    stableKey: 'uid:0:pdfjs_internal_editor_0',
    text: 'Editor note',
    markerRect: {
        left: 0.1,
        top: 0.2,
        width: 0.0016,
        height: 0.0016,
    },
    open: true,
};

const validPageLabelRange = {
    startPage: 1,
    style: 'D',
    prefix: '',
    startNumber: 1,
};

const validShape = {
    type: 'rectangle',
    pageIndex: 0,
    x: 0.1,
    y: 0.2,
    width: 0.3,
    height: 0.2,
    color: '#336699',
    opacity: 0.5,
    strokeWidth: 3,
};

describe('text markup date boundary', () => {
    it.each([-1, Number.NaN, Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER + 1, '1793750400000'])(
        'rejects invalid markup date %s',
        (value) => {
            for (const field of ['createdAt', 'modifiedAt']) {
                expect(() =>
                    normalizePdfNativeMutationSet(
                        {
                            markup: {
                                hints: [
                                    {
                                        subtype: 'Highlight',
                                        pageIndex: 0,
                                        markerRect: {
                                            left: 0.1,
                                            top: 0.2,
                                            width: 0.3,
                                            height: 0.1,
                                        },
                                        [field]: value,
                                    },
                                ],
                            },
                        },
                        'invalid markup date',
                    ),
                ).toThrow();
            }
        },
    );
});

const validImage = {
    pageIndex: 0,
    x: 0.1,
    y: 0.2,
    width: 0.3,
    height: 0.2,
    rotationDegrees: 0,
    mimeType: 'image/jpeg',
    source: {
        path: '/tmp/image.jpg',
        size: 3,
        sha256: 'a'.repeat(64),
        leaseId: 'image-lease',
        revision: null,
    },
};

const validIdentityBinding = {
    annotationId: 'app-annotation-1',
    pdfRef: '700 0 R',
};

interface INativeBookmarkTestItem {
    title: string;
    pageIndex: number | null;
    pageYRatio?: number | null;
    namedDest: string | null;
    bold: boolean;
    italic: boolean;
    color: string | null;
    items: readonly INativeBookmarkTestItem[];
}

function createBookmark(title = 'Chapter'): INativeBookmarkTestItem {
    return {
        title,
        pageIndex: 0,
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
    };
}

function createDeepBookmarkItems(depth: number) {
    const root = createBookmark('Root');
    let current = root;
    for (let index = 0; index < depth; index += 1) {
        const child = createBookmark(`Child ${index}`);
        current.items = [child];
        current = child;
    }
    return [root];
}

function countBookmarkItems(items: readonly INativeBookmarkTestItem[]): number {
    return items.reduce((count, item) => count + 1 + countBookmarkItems(item.items), 0);
}

function createShapeMutation(shapes: IPdfNativeShapeAnnotation[]) {
    return {
        totalPages: 1,
        rewriteShapeState: true,
        shapes,
        deletedAnnotationIds: [],
        deletedStableKeys: [],
    };
}

function createNewShapes(count: number, idLength: number) {
    return Array.from({ length: count }, (_, index) => ({
        ...validShape,
        type: 'rectangle' as const,
        pageIndex: requirePageIndex(0),
        stableKey: `shape-${index}`.padEnd(idLength, 'x'),
    }));
}

function expectFamilyContinuation<T>(
    chunks: TPdfNativeMutationChunk[],
    family: TPdfNativeMutationContinuationFamily,
    payload: (chunk: TPdfNativeMutationChunk) => readonly T[],
    items: readonly NoInfer<T>[],
) {
    expect(chunks).toHaveLength(2);
    expect(chunks[0]).not.toHaveProperty('continuation');
    expect(chunks[1]?.continuation).toEqual({
        family,
        chunkIndex: 1,
        chunkCount: 2,
    });
    expect(chunks.map((chunk) => payload(chunk).length)).toEqual([items.length - 1, 1]);
    expect(chunks.flatMap(payload)).toEqual(items);
}

describe('native PDF save packets', () => {
    it('emits the mixed note and rotation sidecars checked by Rust admission', () => {
        const mutations = normalizePdfNativeMutationSet(
            {
                updates: Array.from({ length: 257 }, (_, index) => ({
                    ...validNoteTextUpdate,
                    objectNumber: index + 1,
                    text: 'Edited',
                })),
                pageRotations: [{ pageIndex: 0, angle: 90 }],
            },
            'mutations',
        );

        // Match the exact wire bytes replayed by typescript_save_packets_cross_native_admission in input.rs.
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks(mutations);
        expect(chunks.map((chunk) => createHash('sha256').update(JSON.stringify(chunk)).digest('hex'))).toEqual([
            '6bca566a6d0ffc8fc49d556d5dcb5c3af58a255c5194e35571886497c0edbf5b',
            '220f1355bd265fa783e82b3f5111798dc92c7c4bec38cdc85b254cc08e23b6ef',
        ]);
    });

    it('preserves page labels in the pageLabels continuation', () => {
        const ranges = Array.from({ length: 2_049 }, (_, index) => ({
            ...validPageLabelRange,
            style: 'D' as const,
            startPage: index + 1,
        }));
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks({ pageLabels: { totalPages: 2_049, ranges } });
        expectFamilyContinuation(chunks, 'pageLabels', (chunk) => chunk.pageLabels?.ranges ?? [], ranges);
    });

    it('preserves shapes in the shapes continuation', () => {
        const shapes = createNewShapes(4_097, 10);
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks({ shapes: createShapeMutation(shapes) });
        expectFamilyContinuation(chunks, 'shapes', (chunk) => chunk.shapes?.shapes ?? [], shapes);
    });

    it('preserves markup hints in the markup continuation', () => {
        const markerRect = { left: 0.1, top: 0.2, width: 0.3, height: 0.2 };
        const hints = Array.from({ length: PDF_NATIVE_MUTATION_LIMITS.markupGeometryItems + 1 }, (_, index) => ({
            subtype: 'Highlight' as const,
            pageIndex: requirePageIndex(0),
            source: 'editor',
            appAnnotationId: `h-${index}`,
            markerRect,
            markupGeometry: [markerRect],
        }));
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks({ markup: { hints } });
        expectFamilyContinuation(chunks, 'markup', (chunk) => chunk.markup?.hints ?? [], hints);
    });

    it('preserves placed images in the placedImages continuation', () => {
        const placedImages = Array.from({ length: 17 }, (_, index) => ({
            ...validImage,
            mimeType: 'image/jpeg' as const,
            pageIndex: requirePageIndex(0),
            stableKey: `image-${index}`,
            source: {
                ...validImage.source,
                path: requireDocumentRef(validImage.source.path),
                leaseId: requireLeaseId(validImage.source.leaseId),
            },
        }));
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks({ placedImages });
        expectFamilyContinuation(chunks, 'placedImages', (chunk) => chunk.placedImages ?? [], placedImages);
    });

    it.each([
        { budget: '4,096 IDs', shapeCount: 4_095, shapeIdLength: 10, noteIdLength: 10, chunkCount: 1 },
        { budget: '4,097 IDs', shapeCount: 4_096, shapeIdLength: 10, noteIdLength: 10, chunkCount: 2 },
        // Each worst-case binding costs 50 bytes plus the ID, with one additional byte for the array.
        { budget: '262,144 report bytes', shapeCount: 2_047, shapeIdLength: 78, noteIdLength: 77, chunkCount: 1 },
        { budget: '262,145 report bytes', shapeCount: 2_047, shapeIdLength: 78, noteIdLength: 78, chunkCount: 2 },
    ])('packs mixed families at $budget into $chunkCount packet(s)', ({ shapeCount, shapeIdLength, noteIdLength, chunkCount }) => {
        const shapes = createNewShapes(shapeCount, shapeIdLength);
        const freeTextNotes = [
            {
                ...validFreeTextNote,
                pageIndex: requirePageIndex(0),
                stableKey: 'note'.padEnd(noteIdLength, 'x'),
            },
        ];
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks({ freeTextNotes, shapes: createShapeMutation(shapes) });
        const familySizes = chunks.map((chunk) => [chunk.freeTextNotes?.length ?? 0, chunk.shapes?.shapes.length ?? 0]);
        expect(familySizes).toEqual(
            chunkCount === 1
                ? [[1, shapeCount]]
                : [
                      [1, 0],
                      [0, shapeCount],
                  ],
        );
    });

    it.each([
        { itemCount: 100_000, finalPoints: 19_994, chunkCount: 1 },
        { itemCount: 100_001, finalPoints: 19_995, chunkCount: 2 },
    ])('packs $itemCount weighted items into $chunkCount packet(s)', ({ finalPoints, chunkCount }) => {
        const point = { x: 0.2, y: 0.2 };
        const points = Array.from({ length: 20_000 }, () => point);
        const pointCounts = [20_000, 20_000, 20_000, 20_000, finalPoints];
        const shapes = createShapeMutation(
            pointCounts.map((count) => ({
                ...validShape,
                type: 'polyline',
                pageIndex: requirePageIndex(0),
                points: points.slice(0, count),
            })),
        );
        const pageRotations = [{ pageIndex: requirePageIndex(0), angle: 90 as const }];
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks({ pageRotations, shapes });
        expect(
            chunks.map((chunk) => ({
                rotations: chunk.pageRotations?.length ?? 0,
                points: chunk.shapes?.shapes.map((shape) => shape.points?.length) ?? [],
            })),
        ).toEqual(
            chunkCount === 1
                ? [{ rotations: 1, points: pointCounts }]
                : [
                      { rotations: 1, points: [] },
                      { rotations: 0, points: pointCounts },
                  ],
        );
    });

    it('reserves the report array delimiter when splitting 78-byte IDs', () => {
        const shapes = createNewShapes(2_048, 78);
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks({ shapes: createShapeMutation(shapes) });
        expectFamilyContinuation(chunks, 'shapes', (chunk) => chunk.shapes?.shapes ?? [], shapes);
    });
});

describe('native PDF mutation contracts', () => {
    it('preserves bounded source destinations through save and rejects invalid coordinate shapes', () => {
        const originalDestination = {
            kind: 'XYZ',
            sourceTarget: {
                num: 17,
                gen: 0,
            },
            coordinates: [null, null, null],
        };
        const bookmark = {
            title: 'Source',
            pageIndex: null,
            pageYRatio: null,
            namedDest: null,
            originalDestination,
            bold: false,
            italic: false,
            color: null,
            items: [],
        };
        const mutations = {
            bookmarks: {
                totalPages: 2,
                untitledLabel: 'Untitled',
                items: [bookmark],
            },
        };
        expect(normalizePdfNativeMutationSet(mutations, 'mutations').bookmarks?.items[0]?.originalDestination).toEqual(originalDestination);
        for (const invalid of [
            {
                ...originalDestination,
                kind: 'Invalid',
            },
            {
                ...originalDestination,
                coordinates: [null],
            },
            {
                ...originalDestination,
                coordinates: [NaN, null, null],
            },
            {
                ...originalDestination,
                sourceTarget: {
                    num: -1,
                    gen: 0,
                },
            },
        ]) {
            expect(() =>
                normalizePdfNativeMutationSet(
                    {
                        bookmarks: {
                            ...mutations.bookmarks,
                            items: [
                                {
                                    ...bookmark,
                                    originalDestination: invalid,
                                },
                            ],
                        },
                    },
                    'mutations',
                ),
            ).toThrow();
        }
    });

    it('preserves a source action through save and rejects actions outside its bounds', () => {
        const originalAction = {
            dict: [
                ['S', { name: 'GoToR' }],
                ['F', { literal: [111, 116, 104, 101, 114, 46, 112, 100, 102] }],
                ['D', [0, { name: 'FitH' }, null]],
                ['NewWindow', true],
                ['Zoom', { real: 1.5 }],
            ],
        };
        const bookmark = {
            title: 'Remote',
            pageIndex: null,
            pageYRatio: null,
            namedDest: null,
            originalAction,
            bold: false,
            italic: false,
            color: null,
            items: [],
        };
        const mutations = {
            bookmarks: {
                totalPages: 1,
                untitledLabel: 'Untitled',
                items: [bookmark],
            },
        };
        expect(normalizePdfNativeMutationSet(mutations, 'mutations').bookmarks?.items[0]?.originalAction).toEqual(originalAction);
        let nested: unknown = null;
        for (let depth = 0; depth < 100_000; depth += 1) {
            nested = [nested];
        }
        for (const invalid of [
            [['S', { name: 'URI' }]],
            {
                dict: [
                    ['S', { name: 'URI' }],
                    ['URI', { literal: [256] }],
                ],
            },
            {
                dict: [
                    ['S', { name: 'URI' }],
                    ['URI', { text: 'https://example.org' }],
                ],
            },
            {
                dict: [
                    ['S', { name: 'URI' }],
                    ['Zoom', 1.5],
                ],
            },
            {
                dict: [
                    ['S', { name: 'URI' }],
                    ['URI', { literal: Array.from({ length: 70_000 }, () => 97) }],
                ],
            },
            {
                dict: [
                    ['S', { name: 'Named' }],
                    ['Next', nested],
                ],
            },
        ]) {
            expect(() =>
                normalizePdfNativeMutationSet(
                    {
                        bookmarks: {
                            ...mutations.bookmarks,
                            items: [
                                {
                                    ...bookmark,
                                    originalAction: invalid,
                                },
                            ],
                        },
                    },
                    'mutations',
                ),
            ).toThrow();
        }
    });

    it('keeps a source name form through save and rejects what native admission refuses', () => {
        const bookmark = {
            title: 'Named',
            pageIndex: null,
            pageYRatio: null,
            namedDest: 'caf\u00e9',
            bold: false,
            italic: false,
            color: null,
            items: [],
        };
        const save = (originalNamedDest: unknown) =>
            normalizePdfNativeMutationSet(
                {
                    bookmarks: {
                        totalPages: 1,
                        untitledLabel: 'Untitled',
                        items: [
                            {
                                ...bookmark,
                                originalNamedDest,
                            },
                        ],
                    },
                },
                'mutations',
            ).bookmarks?.items[0]?.originalNamedDest;
        // Native writes back a PDF name or string of at most 16,383 bytes.
        for (const valid of [
            { literal: [99, 97, 102, 233] },
            { hex: [254, 255, 0, 99] },
            { name: 'chapter' },
            { literal: Array.from({ length: 16_383 }, () => 97) },
            { name: '\u00e9'.repeat(8_191) },
        ]) {
            expect(save(valid)).toEqual(valid);
        }
        for (const invalid of [
            null,
            true,
            7,
            { real: 1.5 },
            { dict: [] },
            [{ literal: [97] }],
            { literal: [256] },
            { literal: Array.from({ length: 16_384 }, () => 97) },
            { name: '\u00e9'.repeat(8_192) },
        ]) {
            expect(() => save(invalid)).toThrow();
        }
    });

    it('normalizes native canonical identity bindings without changing their proof', () => {
        expect(
            normalizePdfNativeAnnotationIdentityBindings([
                {
                    annotationId: '  app-annotation-1 ',
                    pdfRef: '700 0 R',
                },
            ]),
        ).toEqual([validIdentityBinding]);
    });

    it.each([
        ['Hebrew', 'א'.repeat(1_024)],
        ['CJK', `${'界'.repeat(682)}ab`],
    ])('budgets %s report identities in UTF-8 bytes', (_language, annotationId) => {
        const binding = {
            annotationId,
            pdfRef: '700 0 R',
        };
        expect(new TextEncoder().encode(annotationId)).toHaveLength(2_048);
        expect(normalizePdfNativeAnnotationIdentityBindings([binding])).toEqual([binding]);
        expect(() =>
            normalizePdfNativeAnnotationIdentityBindings([
                {
                    ...binding,
                    annotationId: `${annotationId}a`,
                },
            ]),
        ).toThrow('2048 UTF-8 bytes');
    });

    it.each([
        {
            family: 'shape stable key',
            payload: (identity: string) => ({
                shapes: {
                    totalPages: 1,
                    rewriteShapeState: true,
                    shapes: [
                        {
                            ...validShape,
                            stableKey: identity,
                        },
                    ],
                    deletedAnnotationIds: [],
                    deletedStableKeys: [],
                },
            }),
        },
        {
            family: 'markup app identity',
            payload: (identity: string) => ({
                markup: {
                    hints: [
                        {
                            subtype: 'Highlight',
                            pageIndex: 0,
                            markerRect: validFreeTextNote.markerRect,
                            source: 'editor',
                            appAnnotationId: identity,
                        },
                    ],
                },
            }),
        },
    ])('budgets $family at mutation admission in UTF-8 bytes', ({ payload }) => {
        for (const identity of ['א'.repeat(1_024), 'ع'.repeat(1_024), `${'界'.repeat(682)}ab`]) {
            expect(new TextEncoder().encode(identity)).toHaveLength(2_048);
            expect(() => normalizePdfNativeMutationSet(payload(identity), 'mutations')).not.toThrow();
            expect(() => normalizePdfNativeMutationSet(payload(`${identity}a`), 'mutations')).toThrow('2048 UTF-8 bytes');
        }
    });

    it.each([
        [
            'malformed PDF ref',
            [
                {
                    annotationId: 'app-annotation-1',
                    pdfRef: '700R',
                },
            ],
        ],
        [
            'unexpected field',
            [
                {
                    ...validIdentityBinding,
                    extra: true,
                },
            ],
        ],
    ])('rejects %s identity bindings', (_label, value) => {
        expect(() => normalizePdfNativeAnnotationIdentityBindings(value)).toThrow();
    });

    it('rejects duplicate identity ids and duplicate PDF refs', () => {
        expect(() =>
            normalizePdfNativeAnnotationIdentityBindings([
                validIdentityBinding,
                {
                    annotationId: validIdentityBinding.annotationId,
                    pdfRef: '701 0 R',
                },
            ]),
        ).toThrow('duplicate annotation identity');
        expect(() =>
            normalizePdfNativeAnnotationIdentityBindings([
                validIdentityBinding,
                {
                    annotationId: 'app-annotation-2',
                    pdfRef: validIdentityBinding.pdfRef,
                },
            ]),
        ).toThrow('duplicate PDF object reference');
    });

    it('keeps every new identity across a chunked save and bounds each report', () => {
        const mutations = normalizePdfNativeMutationSet(
            {
                freeTextNotes: Array.from({ length: 4_097 }, (_, index) => ({
                    ...validFreeTextNote,
                    stableKey: `uid:0:new-${index}`,
                })),
                shapes: {
                    totalPages: 1,
                    rewriteShapeState: true,
                    shapes: Array.from({ length: 4_096 }, (_, index) => ({
                        ...validShape,
                        stableKey: `evb-shape:${index.toString(16).padStart(8, '0')}-0000-4000-8000-000000000000`,
                    })),
                    deletedAnnotationIds: [],
                    deletedStableKeys: [],
                },
            },
            'mutations',
        );
        let nextRef = 1;
        const reports = splitPdfNativeMutationSetIntoBoundedChunks(mutations).map((chunk) => {
            const bindings = collectExpectedNativeIdentityIds(chunk).map((annotationId) => ({
                annotationId,
                pdfRef: `${nextRef++} 0 R`,
            }));
            expect(bindings.length).toBeLessThanOrEqual(4_096);
            expect(new TextEncoder().encode(JSON.stringify(bindings)).byteLength).toBeLessThanOrEqual(256 * 1024);
            return bindings;
        });
        const allBindings = reports.flat();
        expect(normalizePdfNativeAnnotationIdentityBindings(allBindings)).toEqual(allBindings);
        expect(new Set(allBindings.map((binding) => binding.annotationId))).toEqual(new Set(collectExpectedNativeIdentityIds(mutations)));
        expect(allBindings).toHaveLength(8_193);
    });

    it('admits native page-label starts only within the unsigned 32-bit wire range', () => {
        const labels = (startNumber: number) => ({
            pageLabels: {
                totalPages: 1,
                ranges: [
                    {
                        ...validPageLabelRange,
                        startNumber,
                    },
                ],
            },
        });
        expect(normalizePdfNativeMutationSet(labels(4_294_967_295), 'mutations').pageLabels?.ranges[0]?.startNumber).toBe(4_294_967_295);
        expect(() => normalizePdfNativeMutationSet(labels(4_294_967_296), 'mutations')).toThrow();
    });

    it('keeps depth, item, geometry, and byte validation while allowing continuation-sized collections', () => {
        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    bookmarks: {
                        totalPages: 3,
                        untitledLabel: 'Untitled',
                        items: createDeepBookmarkItems(PDF_NATIVE_MUTATION_LIMITS.bookmarkDepth + 1),
                    },
                },
                'mutations',
            ),
        ).toThrow('maximum bookmark depth');

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    bookmarks: {
                        totalPages: 3,
                        untitledLabel: 'Untitled',
                        items: [
                            {
                                ...createBookmark(),
                                pageYRatio: 1.5,
                            },
                        ],
                    },
                },
                'mutations',
            ),
        ).toThrow('pageYRatio must be a finite number from 0 to 1 or null');

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    shapes: {
                        totalPages: 3,
                        rewriteShapeState: true,
                        shapes: [
                            {
                                ...validShape,
                                points: Array.from({ length: PDF_NATIVE_MUTATION_LIMITS.shapePoints + 1 }, () => ({
                                    x: 0.1,
                                    y: 0.2,
                                })),
                            },
                        ],
                        deletedAnnotationIds: [],
                        deletedStableKeys: [],
                    },
                },
                'mutations',
            ),
        ).toThrow(`at most ${PDF_NATIVE_MUTATION_LIMITS.shapePoints} points`);

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    markup: {
                        hints: [
                            {
                                subtype: 'Highlight',
                                pageIndex: 0,
                                appAnnotationId: '   ',
                                markerRect: {
                                    left: 0.1,
                                    top: 0.2,
                                    width: 0.3,
                                    height: 0.2,
                                },
                            },
                        ],
                    },
                },
                'mutations',
            ),
        ).toThrow('appAnnotationId must be a non-empty string or null');

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    markup: {
                        hints: [
                            {
                                subtype: 'Highlight',
                                pageIndex: 0,
                                markerRect: {
                                    left: 0.1,
                                    top: 0.2,
                                    width: 0.3,
                                    height: 0.2,
                                },
                                markupGeometry: Array.from({ length: PDF_NATIVE_MUTATION_LIMITS.markupGeometryItems + 1 }, () => ({
                                    left: 0.1,
                                    top: 0.2,
                                    width: 0.1,
                                    height: 0.2,
                                })),
                            },
                        ],
                    },
                },
                'mutations',
            ),
        ).toThrow(`at most ${PDF_NATIVE_MUTATION_LIMITS.markupGeometryItems} rectangles`);

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    placedImages: [
                        {
                            ...validImage,
                            source: null,
                        },
                    ],
                },
                'mutations',
            ),
        ).toThrow('valid managed binary handle');
    });

    it('preserves exactly 10,001 bookmarks across path-addressed fragments', () => {
        const root = createBookmark('Root');
        root.items = Array.from({ length: 10_000 }, (_, index) => createBookmark(`Child ${index}`));
        const normalized = normalizePdfNativeMutationSet(
            {
                bookmarks: {
                    totalPages: 3,
                    untitledLabel: 'Untitled',
                    items: [root],
                },
            },
            'mutations',
        );

        const chunks = splitPdfNativeMutationSetIntoBoundedChunks(normalized);
        const bookmarkChunks = chunks.filter((chunk) => chunk.bookmarks !== undefined);
        expect(bookmarkChunks).toHaveLength(3);
        expect(countBookmarkItems(bookmarkChunks[0]!.bookmarks!.items)).toBe(1);
        expect(bookmarkChunks[0]!.continuation).toBeUndefined();
        expect(
            bookmarkChunks
                .slice(1)
                .every((chunk) => chunk.continuation?.family === 'bookmarks' && chunk.continuation.bookmarkPath?.join('.') === '0'),
        ).toBe(true);
        expect(bookmarkChunks.slice(1).reduce((count, chunk) => count + countBookmarkItems(chunk.bookmarks!.items), 0)).toBe(10_000);
        for (const chunk of bookmarkChunks) {
            expect(countBookmarkItems(chunk.bookmarks!.items)).toBeLessThanOrEqual(PDF_NATIVE_MUTATION_LIMITS.bookmarkItems);
        }
        expect(
            bookmarkChunks
                .slice(1)
                .flatMap((chunk) => chunk.bookmarks!.items)
                .map((item) => item.title),
        ).toEqual([...Array.from({ length: 10_000 }, (_, index) => `Child ${index}`)]);
    });

    it('takes legacy handle metadata from the managed source', () => {
        const normalized = normalizePdfNativeMutationSet(
            {
                placedImages: [
                    {
                        ...validImage,
                        byteLength: 99,
                        sha256: '0'.repeat(64),
                    },
                ],
            },
            'mutations',
        );
        expect(normalized.placedImages?.[0]?.source).toEqual(validImage.source);
        expect(normalized.placedImages?.[0]).not.toHaveProperty('byteLength');
        expect(normalized.placedImages?.[0]).not.toHaveProperty('sha256');
    });

    it.each([{ bytesBase64: '!!!=' }, { sha256: 'not-a-sha256' }])('rejects invalid inline image admission %j', (invalid) => {
        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    placedImages: [
                        {
                            ...validImage,
                            source: undefined,
                            bytesBase64: 'AQID',
                            byteLength: 3,
                            sha256: 'ab'.repeat(32),
                            ...invalid,
                        },
                    ],
                },
                'mutations',
            ),
        ).toThrow();
    });

    it('accepts native mutation bounds that exactly touch normalized page edges', () => {
        const normalized = normalizePdfNativeMutationSet(
            {
                freeTextNotes: [
                    {
                        ...validFreeTextNote,
                        markerRect: {
                            left: 0.5,
                            top: 0.25,
                            width: 0.5,
                            height: 0.75,
                        },
                    },
                ],
                placedImages: [
                    {
                        ...validImage,
                        x: 0.75,
                        y: 0.5,
                        width: 0.25,
                        height: 0.5,
                    },
                ],
            },
            'mutations',
        );

        expect(normalized.freeTextNotes?.[0]?.markerRect).toEqual({
            left: 0.5,
            top: 0.25,
            width: 0.5,
            height: 0.75,
        });
        expect(normalized.placedImages?.[0]).toMatchObject({
            x: 0.75,
            y: 0.5,
            width: 0.25,
            height: 0.5,
        });
    });

    it.each([
        [
            'shape width',
            {
                shapes: {
                    totalPages: 3,
                    rewriteShapeState: true,
                    shapes: [
                        {
                            ...validShape,
                            width: Number.MAX_VALUE,
                        },
                    ],
                    deletedAnnotationIds: [],
                    deletedStableKeys: [],
                },
            },
        ],
        [
            'placed image rotation',
            {
                placedImages: [
                    {
                        ...validImage,
                        rotationDegrees: Number.MAX_VALUE,
                    },
                ],
            },
        ],
    ])('rejects finite %s values outside the native f32 range at the IPC boundary', (_label, mutations) => {
        expect(() => normalizePdfNativeMutationSet(mutations, 'mutations')).toThrowError(TypeError);
    });

    it('rejects zero-sized and overflowing normalized page bounds', () => {
        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    freeTextNotes: [
                        {
                            ...validFreeTextNote,
                            markerRect: {
                                ...validFreeTextNote.markerRect,
                                width: 0,
                            },
                        },
                    ],
                },
                'mutations',
            ),
        ).toThrow('must fit inside the normalized page bounds');

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    placedImages: [
                        {
                            ...validImage,
                            x: 0.75,
                            width: 0.26,
                        },
                    ],
                },
                'mutations',
            ),
        ).toThrow('must fit inside the normalized page bounds');
    });
});

describe('rotated placed image canonical bounds', () => {
    it('preserves unrotated bounds when native page geometry must validate the painted corners', () => {
        const mutations = normalizePdfNativeMutationSet(
            {
                placedImages: [
                    {
                        ...validImage,
                        x: -0.05,
                        y: 0.4,
                        width: 0.3,
                        height: 0.05,
                        rotationDegrees: 90,
                    },
                ],
            },
            'mutations',
        );
        expect(mutations.placedImages?.[0]).toMatchObject({
            x: -0.05,
            y: 0.4,
            width: 0.3,
            height: 0.05,
        });
    });
});

describe('native deletion reports', () => {
    it('preserves legacy bindings and validates bounded deletion proofs', () => {
        expect(parseNativePdfSaveReport([])).toEqual({ identityBindings: [] });
        const effects = {
            affectedPageIndices: [0, 2],
            deletedReplyRefs: ['9 0 R'],
        };
        expect(
            parseNativePdfSaveReport({
                identityBindings: [],
                annotationDeleteEffects: effects,
            }).annotationDeleteEffects,
        ).toEqual(effects);
        for (const invalid of [
            {
                ...effects,
                affectedPageIndices: [2, 0],
            },
            {
                ...effects,
                affectedPageIndices: [],
            },
            {
                ...effects,
                deletedReplyRefs: ['9R'],
            },
            {
                ...effects,
                deletedReplyRefs: ['9007199254740993 0 R'],
            },
        ]) {
            expect(() =>
                parseNativePdfSaveReport({
                    identityBindings: [],
                    annotationDeleteEffects: invalid,
                }),
            ).toThrow();
        }
        expect(
            mergeNativeAnnotationDeleteEffects([
                effects,
                {
                    affectedPageIndices: [1, 2],
                    deletedReplyRefs: ['9 0 R', '10 0 R'],
                },
            ]),
        ).toEqual({
            affectedPageIndices: [0, 1, 2],
            deletedReplyRefs: ['9 0 R', '10 0 R'],
        });
    });

    it('splits 10,001 geometry mutations into valid continuation chunks and rejects duplicate or conflicting page indices', () => {
        const rotations = Array.from({ length: 10_001 }, (_, index) => ({
            pageIndex: requirePageIndex(index),
            angle: 90 as const,
        }));
        const rotationChunks = splitPdfNativeMutationSetIntoBoundedChunks({ pageRotations: rotations });
        expect(rotationChunks).toHaveLength(2);
        expect(rotationChunks[0]?.pageRotations).toHaveLength(10_000);
        expect(rotationChunks[1]).toMatchObject({
            continuation: {
                family: 'pageRotations',
                chunkIndex: 1,
                chunkCount: 2,
            },
            pageRotations: [
                {
                    pageIndex: 10_000,
                    angle: 90,
                },
            ],
        });

        const crops = Array.from({ length: 10_001 }, (_, index) => ({
            pageIndex: requirePageIndex(index),
            top: 1,
            bottom: 2,
            left: 3,
            right: 4,
        }));
        const cropChunks = splitPdfNativeMutationSetIntoBoundedChunks({ pageCrops: crops });
        expect(cropChunks).toHaveLength(2);
        expect(cropChunks[0]?.pageCrops).toHaveLength(10_000);
        expect(cropChunks[1]).toMatchObject({
            continuation: {
                family: 'pageCrops',
                chunkIndex: 1,
                chunkCount: 2,
            },
            pageCrops: [
                {
                    pageIndex: 10_000,
                    top: 1,
                    bottom: 2,
                    left: 3,
                    right: 4,
                },
            ],
        });

        const removals = Array.from({ length: 10_001 }, (_, index) => requirePageIndex(index));
        const removalChunks = splitPdfNativeMutationSetIntoBoundedChunks({ pageCropRemovals: removals });
        expect(removalChunks).toHaveLength(2);
        expect(removalChunks[0]?.pageCropRemovals).toHaveLength(10_000);
        expect(removalChunks[1]).toMatchObject({
            continuation: {
                family: 'pageCropRemovals',
                chunkIndex: 1,
                chunkCount: 2,
            },
            pageCropRemovals: [10_000],
        });

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    pageRotations: [
                        { pageIndex: 0, angle: 90 },
                        { pageIndex: 0, angle: 180 },
                    ],
                },
                'mutations',
            ),
        ).toThrow('duplicates page index 0');
        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    pageCrops: [{ pageIndex: 2, top: 1, bottom: 1, left: 1, right: 1 }],
                    pageCropRemovals: [2],
                },
                'mutations',
            ),
        ).toThrow('conflicts');
    });

    it('enforces the PDF object generation limit at 65535 across note and delete mutations', () => {
        expect(
            normalizePdfNativeMutationSet(
                {
                    updates: [
                        {
                            ...validNoteTextUpdate,
                            generationNumber: 65_535,
                        },
                    ],
                    geometryUpdates: [
                        {
                            ...validNoteGeometryUpdate,
                            generationNumber: 65_535,
                        },
                    ],
                    deletes: [
                        {
                            pageIndex: 0,
                            objectNumber: 12,
                            generationNumber: 65_535,
                        },
                    ],
                },
                'mutations',
            ),
        ).toMatchObject({
            updates: [{ generationNumber: 65_535 }],
            geometryUpdates: [{ generationNumber: 65_535 }],
            deletes: [{ generationNumber: 65_535 }],
        });

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    updates: [
                        {
                            ...validNoteTextUpdate,
                            generationNumber: 65_536,
                        },
                    ],
                },
                'mutations',
            ),
        ).toThrow('must be an integer from 0 to 65535');

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    geometryUpdates: [
                        {
                            ...validNoteGeometryUpdate,
                            generationNumber: 65_536,
                        },
                    ],
                },
                'mutations',
            ),
        ).toThrow('must be an integer from 0 to 65535');

        expect(() =>
            normalizePdfNativeMutationSet(
                {
                    deletes: [
                        {
                            pageIndex: 0,
                            objectNumber: 12,
                            generationNumber: 65_536,
                        },
                    ],
                },
                'mutations',
            ),
        ).toThrow('must contain a valid pageIndex and either a PDF object ref or stableKey');
    });

    it('admits complex 50,000-point ink shapes and 2,000-quad highlights with long comments', () => {
        const densePoints = Array.from({ length: 50_000 }, (_, index) => ({
            x: (index % 100) / 100,
            y: Math.floor(index / 100) / 1_000,
        }));
        const denseQuads = Array.from({ length: 2_000 }, (_, index) => ({
            left: 0.1,
            top: (index % 500) / 1_000,
            width: 0.2,
            height: 0.001,
        }));
        const normalized = normalizePdfNativeMutationSet(
            {
                shapes: {
                    totalPages: 1,
                    rewriteShapeState: true,
                    shapes: [
                        {
                            ...validShape,
                            type: 'polyline',
                            pdfSubtype: 'Ink',
                            points: [],
                            strokes: [densePoints],
                        },
                    ],
                    deletedAnnotationIds: [],
                    deletedStableKeys: [],
                },
                markup: {
                    hints: [
                        {
                            subtype: 'Highlight',
                            pageIndex: 0,
                            markerRect: { left: 0.1, top: 0, width: 0.2, height: 0.6 },
                            markupGeometry: denseQuads,
                            contents: 'x'.repeat(4_096),
                        },
                    ],
                },
            },
            'mutations',
        );
        expect(normalized.shapes?.shapes[0]?.strokes?.[0]).toHaveLength(50_000);
        expect(normalized.markup?.hints[0]?.markupGeometry).toHaveLength(2_000);
        expect(normalized.markup?.hints[0]?.contents).toHaveLength(4_096);
    });
});
