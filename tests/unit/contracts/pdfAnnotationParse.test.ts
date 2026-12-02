import {describe, expect, it} from 'vitest';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {PDF_ANNOTATION_PARSE_MAX_ENTRIES} from '@contracts/pdfAnnotationParseTypes';
import {DOCUMENT_WORKING_COPY_PLATFORM_FEATURE} from '@contracts/documentsPlatformFeature';

const token = requireDocumentRevisionToken('drt1:annotation-parse-test');
const workingCopyParseCodec =
    DOCUMENT_WORKING_COPY_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_WORKING_COPY_PLATFORM_FEATURE.invokeChannels.parsePdfAnnotations]!;

// Decodes each entry through the parsePdfAnnotations result codec, keeping entry order.
function decodeEntries<T extends {entries: ReadonlyArray<{kind: string}>}>(chunk: T) {
    return {
        ...chunk,
        entries: chunk.entries.map((entry) => {
            const isForeign = entry.kind === 'foreign';
            const decoded = workingCopyParseCodec.decodeResult({
                documentRevisionToken: token,
                pageCount: 1,
                entities: isForeign ? [] : [entry],
                foreign: isForeign ? [entry] : [],
            });
            return isForeign ? decoded.foreign[0]! : decoded.entities[0]!;
        }),
    };
}

describe('PDF annotation parse IPC contracts', () => {
    it('admits native-validated rotated base rectangles while rejecting impossible bounds', () => {
        const textBox = {
            kind: 'text-box',
            pageIndex: 0,
            objectNumber: 17,
            generationNumber: 0,
            name: 'rotated',
            author: null,
            createdAt: null,
            modifiedAt: null,
            text: 'Edge',
            rect: {
                left: -0.075,
                top: 0.4,
                width: 0.4,
                height: 0.2,
            },
            rotation: 90,
            fontSize: 12,
            color: '#336699',
        };
        const decode = (entry: typeof textBox) =>
            decodeEntries({
                offset: 0,
                nextOffset: null,
                byteLength: 0,
                done: true,
                entries: [entry],
            });
        expect(decode(textBox).entries[0]).toMatchObject({
            rect: textBox.rect,
            rotation: 90,
        });
        expect(() =>
            decode({
                ...textBox,
                rotation: 32.5,
            }),
        ).toThrow(/must be 0, 90, 180, or 270/iu);
        expect(() =>
            decode({
                ...textBox,
                rotation: 0,
            }),
        ).toThrow(/normalized page bounds/iu);
        expect(() =>
            decode({
                ...textBox,
                rect: {
                    ...textBox.rect,
                    left: -1,
                },
            }),
        ).toThrow(/normalized page bounds/iu);
        expect(() =>
            decode({
                ...textBox,
                rect: {
                    left: 0.4,
                    top: 0.4,
                    width: 0.9,
                    height: 0.9,
                },
            }),
        ).toThrow(/normalized page bounds/iu);
    });

    it('decodes bounded replies on a supported non-note parent', () => {
        const entry = {
            kind: 'highlight',
            pageIndex: 0,
            objectNumber: 17,
            generationNumber: 0,
            name: 'highlight-parent',
            author: 'Author',
            createdAt: null,
            modifiedAt: null,
            subtype: 'Highlight',
            quadPoints: [
                {
                    left: 0.1,
                    top: 0.2,
                    width: 0.3,
                    height: 0.1,
                },
            ],
            color: '#ffcc00',
            opacity: 1,
            contents: 'Parent comment',
            replies: [
                {
                    objectNumber: 18,
                    generationNumber: 0,
                    contents: '',
                    state: 'Accepted',
                    stateModel: 'Review',
                    author: 'Reader',
                    createdAt: null,
                    modifiedAt: null,
                },
            ],
        };
        const decode = (replies: unknown) =>
            decodeEntries({
                entries: [
                    {
                        ...entry,
                        replies,
                    },
                ],
            });
        expect(decode(entry.replies).entries).toEqual([entry]);
        expect(() => decode(Array.from({length: 4_097}, () => entry.replies[0]))).toThrow(/4096/iu);
        expect(() =>
            decode([
                {
                    ...entry.replies[0],
                    extra: true,
                },
            ]),
        ).toThrow(/unsupported field/iu);
    });

    it('reads a date before 1970 as unknown instead of rejecting the note', () => {
        // D:19691231235959Z parses to -1000 ms.
        const decoded = decodeEntries({
            entries: [
                {
                    kind: 'note' as const,
                    pageIndex: 0,
                    objectNumber: 18,
                    generationNumber: 0,
                    name: 'note-18',
                    author: null,
                    createdAt: -1_000,
                    modifiedAt: 1_788_091_200_000,
                    position: {
                        left: 0.4,
                        top: 0.1,
                        width: 0.1,
                        height: 0.1,
                    },
                    contents: 'An old note',
                    color: '#ff0000',
                    open: false,
                    replies: [
                        {
                            objectNumber: 24,
                            generationNumber: 0,
                            contents: 'An old reply',
                            author: null,
                            createdAt: null,
                            modifiedAt: -1_000,
                        },
                    ],
                },
            ],
        });

        expect(decoded.entries[0]).toMatchObject({
            contents: 'An old note',
            createdAt: null,
            modifiedAt: 1_788_091_200_000,
            replies: [{modifiedAt: null}],
        });
    });

    it('round-trips parsed annotation entries and results', () => {
        const textBox = {
            kind: 'text-box' as const,
            pageIndex: 0,
            objectNumber: 17,
            generationNumber: 0,
            name: 'text-box-17',
            author: 'Author',
            createdAt: 1_788_091_200_000,
            modifiedAt: null,
            text: 'A text box',
            rect: {
                left: 0.1,
                top: 0.2,
                width: 0.3,
                height: 0.4,
            },
            rotation: 0 as const,
            fontSize: 12,
            color: '#336699',
        };
        const note = {
            kind: 'note' as const,
            pageIndex: 0,
            objectNumber: 18,
            generationNumber: 0,
            name: 'note-18',
            author: null,
            createdAt: null,
            modifiedAt: null,
            position: {
                left: 0.4,
                top: 0.1,
                width: 0.1,
                height: 0.1,
            },
            contents: 'A note',
            color: '#ff0000',
            open: true,
            replies: [
                {
                    objectNumber: 24,
                    generationNumber: 0,
                    contents: 'A reply',
                    author: null,
                    createdAt: 1_788_091_320_000,
                    modifiedAt: null,
                },
            ],
        };
        const foreign = {
            kind: 'foreign' as const,
            pageIndex: 0,
            objectNumber: 19,
            generationNumber: 0,
            name: 'foreign-19',
            subtype: 'Link',
            reason: 'Unsupported annotation subtype /Link',
        };
        const highlight = {
            kind: 'highlight' as const,
            pageIndex: 0,
            objectNumber: 20,
            generationNumber: 0,
            name: 'highlight-20',
            author: 'Author',
            createdAt: null,
            modifiedAt: 1_788_091_300_000,
            subtype: 'Highlight' as const,
            quadPoints: [
                {
                    left: 0.2,
                    top: 0.3,
                    width: 0.4,
                    height: 0.05,
                },
            ],
            color: '#ffcc00',
            opacity: 0.5,
            contents: 'A highlight',
        };
        const stamp = {
            kind: 'stamp' as const,
            pageIndex: 0,
            objectNumber: 21,
            generationNumber: 0,
            name: 'stamp-21',
            author: null,
            createdAt: null,
            modifiedAt: null,
            rect: {
                left: 0.1,
                top: 0.2,
                width: 0.25,
                height: 0.35,
            },
            rotation: 90 as const,
            image: {
                objectNumber: 22,
                generationNumber: 0,
                byteLength: 128,
                sha256: 'a'.repeat(64),
            },
        };
        const shape = {
            kind: 'shape' as const,
            pageIndex: 0,
            objectNumber: 23,
            generationNumber: 0,
            name: 'shape-23',
            author: 'Author',
            createdAt: null,
            modifiedAt: null,
            stableKey: 'shape-23',
            pdfSubtype: 'Line' as const,
            type: 'line' as const,
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.4,
            x2: 0.8,
            y2: 0.9,
            color: '#112233',
            fillColor: null,
            opacity: 0.75,
            strokeWidth: 2,
            points: null,
            strokes: null,
            lineStartStyle: 'none' as const,
            lineEndStyle: 'closedArrow' as const,
        };
        const chunk = {
            offset: 0,
            nextOffset: null,
            byteLength: 512,
            done: true,
            entries: [textBox, note, foreign, highlight, stamp, shape],
        };

        const threadedEntries = [textBox, highlight, stamp, shape].map((entry) => ({
            ...entry,
            replies: note.replies,
        }));
        expect(decodeEntries({entries: threadedEntries}).entries).toEqual(threadedEntries);

        const decodedChunk = decodeEntries(chunk);
        expect(decodedChunk).toEqual(chunk);
        expect(decodedChunk.entries.map((entry) => entry.kind)).toEqual(['text-box', 'note', 'foreign', 'highlight', 'stamp', 'shape']);
        expect(decodedChunk.entries[1]).toMatchObject({
            kind: 'note',
            replies: [
                {
                    objectNumber: 24,
                    generationNumber: 0,
                    contents: 'A reply',
                    author: null,
                    createdAt: 1_788_091_320_000,
                    modifiedAt: null,
                },
            ],
        });
        expect(decodedChunk.entries[3]).toMatchObject({
            kind: 'highlight',
            subtype: 'Highlight',
            color: '#ffcc00',
            opacity: 0.5,
            quadPoints: [
                {
                    left: 0.2,
                    top: 0.3,
                    width: 0.4,
                    height: 0.05,
                },
            ],
        });
        expect(decodedChunk.entries[4]).toMatchObject({
            kind: 'stamp',
            rotation: 90,
            image: {
                byteLength: 128,
                sha256: 'a'.repeat(64),
            },
        });
        const arbitraryStampRotationChunk = {
            ...chunk,
            entries: chunk.entries.map((entry) =>
                entry.kind === 'stamp'
                    ? {
                          ...entry,
                          rotation: 32.5,
                      }
                    : entry,
            ),
        };
        expect(decodeEntries(arbitraryStampRotationChunk).entries[4]).toMatchObject({
            kind: 'stamp',
            rotation: 32.5,
        });
        for (const rotation of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
            expect(() =>
                decodeEntries({
                    ...chunk,
                    entries: chunk.entries.map((entry) =>
                        entry.kind === 'stamp'
                            ? {
                                  ...entry,
                                  rotation,
                              }
                            : entry,
                    ),
                }),
            ).toThrow(/finite/iu);
        }
        expect(decodedChunk.entries[5]).toMatchObject({
            kind: 'shape',
            pdfSubtype: 'Line',
            type: 'line',
            x2: 0.8,
            y2: 0.9,
            lineEndStyle: 'closedArrow',
        });
        const uppercaseStampChunk = {
            ...chunk,
            entries: chunk.entries.map((entry) =>
                entry.kind === 'stamp'
                    ? {
                          ...entry,
                          image: {
                              ...entry.image,
                              sha256: 'A'.repeat(64),
                          },
                      }
                    : entry,
            ),
        };
        const normalizedStampChunk = decodeEntries(uppercaseStampChunk);
        expect(normalizedStampChunk.entries[4]).toMatchObject({
            kind: 'stamp',
            image: {sha256: 'a'.repeat(64)},
        });
        const invalidStampChunk = {
            ...chunk,
            entries: chunk.entries.map((entry) =>
                entry.kind === 'stamp'
                    ? {
                          ...entry,
                          image: {
                              ...entry.image,
                              sha256: 'not-a-sha256',
                          },
                      }
                    : entry,
            ),
        };
        expect(() => decodeEntries(invalidStampChunk)).toThrow(/sha256/iu);
        const noteWithUnknownReply = {
            ...chunk,
            entries: chunk.entries.map((entry) =>
                entry.kind === 'note'
                    ? {
                          ...entry,
                          replies: entry.replies.map((reply) => ({
                              ...reply,
                              unexpected: true,
                          })),
                      }
                    : entry,
            ),
        };
        expect(() => decodeEntries(noteWithUnknownReply)).toThrow(/unsupported field/iu);

        const shapeWithUnknownPointField = {
            ...shape,
            points: [
                {
                    x: 0.1,
                    y: 0.2,
                    unexpected: true,
                },
            ],
        };
        expect(() =>
            decodeEntries({
                ...chunk,
                entries: [textBox, note, foreign, highlight, stamp, shapeWithUnknownPointField],
            }),
        ).toThrow(/unsupported field/iu);

        expect(() =>
            decodeEntries({
                ...chunk,
                entries: [
                    {
                        ...textBox,
                        fontSize: 512.01,
                    },
                    note,
                    foreign,
                    highlight,
                    stamp,
                    shape,
                ],
            }),
        ).toThrow(/fontSize.*512/iu);

        expect(() =>
            decodeEntries({
                ...chunk,
                entries: [
                    textBox,
                    note,
                    foreign,
                    {
                        ...highlight,
                        opacity: 1.01,
                    },
                    stamp,
                    shape,
                ],
            }),
        ).toThrow(/highlight\.opacity.*1/iu);

        expect(() =>
            decodeEntries({
                ...chunk,
                entries: [
                    textBox,
                    note,
                    foreign,
                    highlight,
                    stamp,
                    {
                        ...shape,
                        opacity: 1.01,
                    },
                ],
            }),
        ).toThrow(/shape\.opacity.*1/iu);

        const parseResult = {
            documentRevisionToken: token,
            pageCount: 1,
            entities: [textBox, note, highlight, stamp, shape],
            foreign: [foreign],
        };
        expect(workingCopyParseCodec.decodeArgs(['/tmp/document.pdf', {expectedDocumentRevisionToken: token}])).toEqual([
            '/tmp/document.pdf',
            {expectedDocumentRevisionToken: token},
        ]);
        expect(workingCopyParseCodec.decodeResult(parseResult)).toEqual(parseResult);
    });

    it('rejects missing revisions, invalid entities, and oversized results', () => {
        expect(() => workingCopyParseCodec.decodeArgs(['/tmp/document.pdf', {}])).toThrow(/invalid document revision options/iu);
        expect(() =>
            decodeEntries({
                offset: 0,
                nextOffset: null,
                byteLength: 0,
                done: true,
                entries: [
                    {
                        kind: 'text-box',
                        pageIndex: 0,
                        objectNumber: 1,
                        generationNumber: 0,
                        name: 'invalid',
                        author: null,
                        createdAt: null,
                        modifiedAt: null,
                        text: 'bad',
                        rect: {
                            left: 0.9,
                            top: 0.9,
                            width: 0.2,
                            height: 0.2,
                        },
                        rotation: 0,
                        fontSize: 12,
                        color: '#336699',
                    },
                ],
            }),
        ).toThrow(/normalized page bounds/iu);
        expect(() =>
            decodeEntries({
                offset: 0,
                nextOffset: null,
                byteLength: 0,
                done: true,
                entries: [
                    {
                        kind: 'foreign',
                        pageIndex: 0,
                        objectNumber: 1,
                        generationNumber: 0,
                        name: 'foreign',
                        subtype: 'Link',
                        reason: 'unsupported',
                        unexpected: true,
                    },
                ],
            }),
        ).toThrow(/unsupported field/iu);

        expect(() =>
            workingCopyParseCodec.decodeResult({
                documentRevisionToken: token,
                pageCount: 1,
                entities: new Array(PDF_ANNOTATION_PARSE_MAX_ENTRIES + 1).fill(null),
                foreign: [],
            }),
        ).toThrow(/more than/iu);
    });

    it('carries a page scope only as distinct ascending page indices', () => {
        const parseOf = (pageIndices: unknown) =>
            workingCopyParseCodec.decodeArgs([
                '/tmp/document.pdf',
                {
                    expectedDocumentRevisionToken: token,
                    pageIndices,
                },
            ]);
        expect(parseOf([0, 3, 21600])[1]).toEqual({
            expectedDocumentRevisionToken: token,
            pageIndices: [0, 3, 21600],
        });
        for (const pageIndices of [[], [3, 0], [2, 2], [-1], [0.5]]) {
            expect(() => parseOf(pageIndices)).toThrow(/pageIndices/iu);
        }
        expect(
            workingCopyParseCodec.decodeResult({
                documentRevisionToken: token,
                pageCount: 21601,
                pageIndices: [21600],
                entities: [],
                foreign: [],
            }).pageIndices,
        ).toEqual([21600]);
    });
});

it('admits exact native text-box source descriptors and bounded original appearance recovery', () => {
    const source = {
        version: 1,
        settlementRect: [10, 20, 100, 60],
        rawRD: [15, 0, 15, 0],
        borderWidth: 1.5,
        borderColor: [0.1, 0.2, 0.3, 0.4],
        background: [0.8],
        staleFill: false,
    };
    const entry = {
        kind: 'text-box',
        pageIndex: 0,
        objectNumber: 17,
        generationNumber: 0,
        name: 'source',
        text: 'Original',
        rect: {
            left: 0.1,
            top: 0.2,
            width: 0.3,
            height: 0.4,
        },
        rotation: 0,
        fontSize: 18,
        color: '#111827',
        source,
        recoveryData: '0011',
    };
    const decode = (value: unknown) =>
        workingCopyParseCodec.decodeResult({
            documentRevisionToken: token,
            pageCount: 1,
            entities: [value],
            foreign: [],
        });
    expect(decode(entry).entities[0]).toMatchObject({
        source,
        recoveryData: '0011',
    });
    expect(() =>
        decode({
            ...entry,
            source: {
                ...source,
                borderColor: [0.1, 0.2],
            },
        }),
    ).toThrow();
    expect(() =>
        decode({
            ...entry,
            recoveryData: 'not-hex',
        }),
    ).toThrow();
});

describe('WS-12a annotation parse contract extensions (L-56 transparent stroke & L-62a inline foreign)', () => {
    const baseShape = {
        kind: 'shape' as const,
        pageIndex: 0,
        objectNumber: 12,
        generationNumber: 0,
        name: 'shape-12',
        author: null,
        createdAt: null,
        modifiedAt: null,
        stableKey: null,
        pdfSubtype: 'Square' as const,
        type: 'rectangle' as const,
        x: 0.1,
        y: 0.2,
        width: 0.3,
        height: 0.2,
        x2: null,
        y2: null,
        color: 'transparent',
        fillColor: '#00ff00',
        opacity: 1,
        strokeWidth: 2,
        points: null,
        strokes: null,
        lineStartStyle: null,
        lineEndStyle: null,
    };

    it('admits transparent stroke color for shapes only while keeping non-shape and fill colors strict RGB', () => {
        const decoded = decodeEntries({entries: [baseShape]});
        expect(decoded.entries[0]).toMatchObject({
            kind: 'shape',
            color: 'transparent',
            fillColor: '#00ff00',
        });

        expect(() =>
            decodeEntries({
                entries: [
                    {
                        ...baseShape,
                        fillColor: 'transparent',
                    },
                ],
            }),
        ).toThrow(/8-bit RGB color/iu);

        expect(() =>
            decodeEntries({
                entries: [
                    {
                        kind: 'highlight',
                        pageIndex: 0,
                        objectNumber: 14,
                        generationNumber: 0,
                        name: 'hl-14',
                        author: null,
                        createdAt: null,
                        modifiedAt: null,
                        subtype: 'Highlight',
                        quadPoints: [
                            {
                                left: 0.1,
                                top: 0.2,
                                width: 0.3,
                                height: 0.1,
                            },
                        ],
                        color: 'transparent',
                        opacity: 0.5,
                        contents: '',
                    },
                ],
            }),
        ).toThrow(/8-bit RGB color/iu);
    });

    it('admits mutually exclusive indirect and inline foreign locations and rejects object 0 or mixed keys', () => {
        const indirect = {
            kind: 'foreign' as const,
            pageIndex: 0,
            objectNumber: 5,
            generationNumber: 1,
            name: 'group-primary',
            subtype: 'Text',
            reason: 'Annotation is the primary of an annotation group',
        };
        const inline = {
            kind: 'foreign' as const,
            pageIndex: 2,
            inlineKey: 'inline:2:1',
            name: 'inline-note',
            subtype: 'Text',
            reason: 'Inline annotation dictionary is read-only',
        };
        const decoded = decodeEntries({entries: [indirect, inline]});
        expect(decoded.entries).toEqual([indirect, inline]);

        // Zero object number must be rejected on both foreign and entity records.
        expect(() =>
            decodeEntries({
                entries: [
                    {
                        ...indirect,
                        objectNumber: 0,
                    },
                ],
            }),
        ).toThrow();
        expect(() =>
            decodeEntries({
                entries: [
                    {
                        ...baseShape,
                        objectNumber: 0,
                    },
                ],
            }),
        ).toThrow();

        // Mixing objectNumber/generationNumber with inlineKey must be rejected.
        expect(() =>
            decodeEntries({
                entries: [
                    {
                        ...inline,
                        objectNumber: 5,
                        generationNumber: 0,
                    },
                ],
            }),
        ).toThrow();

        // Mismatched pageIndex vs inlineKey or malformed inlineKey must be rejected.
        expect(() =>
            decodeEntries({
                entries: [
                    {
                        ...inline,
                        inlineKey: 'inline:0:1',
                    },
                ],
            }),
        ).toThrow();
        expect(() =>
            decodeEntries({
                entries: [
                    {
                        ...inline,
                        inlineKey: '0R0',
                    },
                ],
            }),
        ).toThrow();
    });
});
