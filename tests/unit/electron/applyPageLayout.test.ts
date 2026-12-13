import { describe, expect, it } from 'vitest';
import { OCR_PAGE_LAYOUT_CHANNEL, OCR_PAGE_LAYOUT_GRID_CHANNELS, type IOcrPageLayoutAnalysis } from '@contracts/ocrPageLayout';
import type { IOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import {
    applyPageLayoutToStructuredLayer,
    filterFigureNoiseHocrPages,
    filterFigureNoiseHocrPagesWithEdits,
    findBridgedColumnGutter,
    offsetHocrPages,
    replaceBridgedGutterLines,
} from '@ocr-core/applyPageLayout';
import { cropPnmBytes, encodePnm, parsePnmHeader } from '@ocr-core/ppmRaster';
import type { IHocrPage } from '@ocr-core/hocrReading';

function makeLayoutAnalysis(
    gridW: number,
    gridH: number,
    paint: (setRect: (ch: number, x1: number, y1: number, x2: number, y2: number, prob?: number) => void) => void,
    extras: Partial<Pick<IOcrPageLayoutAnalysis, 'columnGutters' | 'tableBoxes' | 'figureBoxes'>> = {},
): IOcrPageLayoutAnalysis {
    const plane = gridW * gridH;
    const bytes = new Uint8Array(OCR_PAGE_LAYOUT_GRID_CHANNELS * plane);
    const setRect = (ch: number, x1: number, y1: number, x2: number, y2: number, prob = 0.95) => {
        const val = Math.round(prob * 255);
        const ix1 = Math.max(0, Math.floor(x1 * gridW));
        const iy1 = Math.max(0, Math.floor(y1 * gridH));
        const ix2 = Math.min(gridW, Math.ceil(x2 * gridW));
        const iy2 = Math.min(gridH, Math.ceil(y2 * gridH));
        for (let y = iy1; y < iy2; y += 1) {
            for (let x = ix1; x < ix2; x += 1) {
                bytes[ch * plane + y * gridW + x] = val;
            }
        }
    };
    paint(setRect);
    let binary = '';
    for (const byte of bytes) {
        binary += String.fromCharCode(byte);
    }
    return {
        gridWidth: gridW,
        gridHeight: gridH,
        roleGridBase64: btoa(binary),
        columnGutters: extras.columnGutters ?? [],
        tableBoxes: extras.tableBoxes ?? [],
        figureBoxes: extras.figureBoxes ?? [],
    };
}

describe('applyPageLayout (Option B layout-guided OCR)', () => {
    it('filters low-confidence figure gibberish while preserving captions and high-confidence map labels', () => {
        const analysis = makeLayoutAnalysis(
            24,
            32,
            (setRect) => {
                setRect(OCR_PAGE_LAYOUT_CHANNEL.figure, 0.1, 0.1, 0.9, 0.6, 0.95);
                setRect(OCR_PAGE_LAYOUT_CHANNEL.caption, 0.1, 0.62, 0.9, 0.72, 0.92);
            },
            { figureBoxes: [{ bbox: [0.1, 0.1, 0.9, 0.6], confidence: 0.95 }] },
        );
        const pages: IHocrPage[] = [
            {
                box: [0, 0, 1000, 1000],
                width: 1000,
                height: 1000,
                blocks: [
                    {
                        box: [150, 150, 850, 700],
                        paragraphs: [
                            {
                                box: [150, 150, 850, 700],
                                direction: 'ltr',
                                lines: [
                                    // Low-confidence noise inside figure -> dropped
                                    {
                                        kind: 'line',
                                        box: [200, 200, 450, 240],
                                        direction: 'ltr',
                                        words: [
                                            { text: '.;~^', box: [200, 200, 310, 240], confidence: 22, direction: 'ltr' },
                                            { text: 'il1', box: [320, 200, 450, 240], confidence: 40, direction: 'ltr' },
                                        ],
                                    },
                                    // High-confidence legible map label inside figure -> preserved
                                    {
                                        kind: 'line',
                                        box: [300, 380, 600, 420],
                                        direction: 'ltr',
                                        words: [{ text: 'Damascus', box: [300, 380, 600, 420], confidence: 92, direction: 'ltr' }],
                                    },
                                    // Caption below figure -> preserved
                                    {
                                        kind: 'line',
                                        box: [150, 640, 750, 690],
                                        direction: 'ltr',
                                        words: [{ text: 'Fig. 1', box: [150, 640, 320, 690], confidence: 55, direction: 'ltr' }],
                                    },
                                ],
                            },
                        ],
                    },
                ],
            },
        ];

        const filtered = filterFigureNoiseHocrPages(pages, analysis, 1000, 1000);
        const texts = filtered.flatMap((p) =>
            p.blocks.flatMap((b) => b.paragraphs.flatMap((par) => par.lines.map((l) => l.words.map((w) => w.text).join(' ')))),
        );
        expect(texts).toEqual(['Damascus', 'Fig. 1']);
    });

    it('detects bridged body lines across a confident column gutter while ignoring spanning headings', () => {
        const analysis = makeLayoutAnalysis(
            24,
            32,
            (setRect) => {
                setRect(OCR_PAGE_LAYOUT_CHANNEL.heading, 0.1, 0.05, 0.9, 0.14, 0.92);
                setRect(OCR_PAGE_LAYOUT_CHANNEL.body, 0.08, 0.2, 0.92, 0.88, 0.9);
            },
            { columnGutters: [{ x: 0.5, yTop: 0.18, yBottom: 0.9, confidence: 0.82 }] },
        );
        const makePage = (lines: Array<{ box: [number, number, number, number]; text: string }>): IHocrPage[] => [
            {
                box: [0, 0, 1000, 1000],
                width: 1000,
                height: 1000,
                blocks: [
                    {
                        box: [0, 0, 1000, 1000],
                        paragraphs: [
                            {
                                box: [0, 0, 1000, 1000],
                                direction: 'ltr',
                                lines: lines.map((entry) => ({
                                    kind: 'line' as const,
                                    box: entry.box,
                                    direction: 'ltr' as const,
                                    words: [{ text: entry.text, box: entry.box, confidence: 90, direction: 'ltr' as const }],
                                })),
                            },
                        ],
                    },
                ],
            },
        ];

        // Spanning heading alone does not trigger column re-OCR.
        expect(findBridgedColumnGutter(makePage([{ box: [120, 60, 880, 120], text: 'TITLE' }]), analysis, 1000, 1000)).toBeNull();

        // Two body lines bridging x=500 trigger selective column re-OCR.
        const bridged = findBridgedColumnGutter(
            makePage([
                { box: [100, 260, 900, 290], text: 'left col right col' },
                { box: [100, 310, 900, 340], text: 'left two right two' },
            ]),
            analysis,
            1000,
            1000,
        );
        expect(bridged?.x).toBeCloseTo(0.5, 2);
    });

    it('tags semantic roles and orders spanning heading, RTL columns right-first, and bottom notes cleanly', () => {
        const analysis = makeLayoutAnalysis(
            24,
            32,
            (setRect) => {
                setRect(OCR_PAGE_LAYOUT_CHANNEL.headerFooter, 0.1, 0.01, 0.9, 0.08, 0.95);
                setRect(OCR_PAGE_LAYOUT_CHANNEL.heading, 0.1, 0.12, 0.9, 0.2, 0.92);
                setRect(OCR_PAGE_LAYOUT_CHANNEL.body, 0.05, 0.24, 0.95, 0.78, 0.9);
                setRect(OCR_PAGE_LAYOUT_CHANNEL.note, 0.08, 0.82, 0.92, 0.95, 0.93);
            },
            { columnGutters: [{ x: 0.5, yTop: 0.22, yBottom: 0.78, confidence: 0.85 }] },
        );
        const mkBlock = (text: string, bbox: [number, number, number, number], direction: 'ltr' | 'rtl' = 'rtl') => ({
            lines: [
                {
                    bbox,
                    direction,
                    words: [{ text, bbox, direction, spaceAfter: true }],
                },
            ],
        });
        // Feed blocks out of reading order (note first, left column before right column, header last).
        const rawLayer: IOcrStructuredPageLayer = {
            rasterWidthPx: 1000,
            rasterHeightPx: 1000,
            blocks: [
                mkBlock('הערת שוליים', [100, 840, 850, 870]),
                mkBlock('טור שמאל', [80, 320, 440, 355]),
                mkBlock('כותרת ראשית', [150, 130, 850, 190]),
                mkBlock('טור ימין', [560, 320, 920, 355]),
                mkBlock('כותרת עמוד', [350, 20, 650, 50]),
            ],
        };

        const structured = applyPageLayoutToStructuredLayer(rawLayer, analysis);
        expect(structured.blocks.map((b) => [b.role, b.lines[0]!.words[0]!.text])).toEqual([
            ['header', 'כותרת עמוד'],
            ['heading', 'כותרת ראשית'],
            ['body', 'טור ימין'],
            ['body', 'טור שמאל'],
            ['note', 'הערת שוליים'],
        ]);
        expect(structured.blocks[1]?.headingLevel).toBe(1);
        expect(structured.blocks.at(-1)?.lines.at(-1)?.words.at(-1)?.spaceAfter).toBe(false);
    });

    it('detaches a running title from the following column and orders its folios across the top', () => {
        const analysis = makeLayoutAnalysis(32, 32, (setRect) => {
            setRect(OCR_PAGE_LAYOUT_CHANNEL.headerFooter, 0, 0, 1, 0.08, 0.96);
            setRect(OCR_PAGE_LAYOUT_CHANNEL.body, 0, 0.1, 1, 0.8, 0.92);
        });
        const line = (text: string, bbox: [number, number, number, number]) => ({
            bbox,
            direction: 'ltr' as const,
            words: [{ text, bbox, direction: 'ltr' as const, spaceAfter: true }],
        });
        const layer = applyPageLayoutToStructuredLayer(
            {
                rasterWidthPx: 1000,
                rasterHeightPx: 1000,
                blocks: [
                    {
                        lines: [
                            line('VIII. 302', [585, 19, 960, 48]),
                            line('scilicet', [510, 130, 960, 165]),
                            line('post', [510, 180, 960, 215]),
                        ],
                    },
                    { lines: [line('Title', [250, 24, 570, 48])] },
                    { lines: [line('301', [50, 20, 100, 50])] },
                ],
            },
            analysis,
        );
        expect(layer.blocks.map((b) => [b.role, ...b.lines.map((l) => l.words[0]!.text)])).toEqual([
            ['header', '301'],
            ['header', 'Title'],
            ['header', 'VIII. 302'],
            ['body', 'scilicet', 'post'],
        ]);
    });

    it('remaps early-print edit ordinals accurately when dropping figure noise words', () => {
        const analysis = makeLayoutAnalysis(
            24,
            32,
            (setRect) => {
                setRect(OCR_PAGE_LAYOUT_CHANNEL.figure, 0.1, 0.1, 0.9, 0.5, 0.95);
                setRect(OCR_PAGE_LAYOUT_CHANNEL.body, 0.1, 0.55, 0.9, 0.9, 0.92);
            },
            { figureBoxes: [{ bbox: [0.1, 0.1, 0.9, 0.5], confidence: 0.95 }] },
        );
        const pages: IHocrPage[] = [
            {
                box: [0, 0, 1000, 1000],
                width: 1000,
                height: 1000,
                blocks: [
                    {
                        box: [100, 150, 900, 850],
                        paragraphs: [
                            {
                                box: [100, 150, 900, 850],
                                direction: 'ltr',
                                lines: [
                                    {
                                        kind: 'line',
                                        box: [200, 200, 450, 240],
                                        direction: 'ltr',
                                        words: [
                                            { text: '.;~^', box: [200, 200, 310, 240], confidence: 20, direction: 'ltr' },
                                            { text: 'il1', box: [320, 200, 450, 240], confidence: 35, direction: 'ltr' },
                                        ],
                                    },
                                    {
                                        kind: 'line',
                                        box: [120, 620, 800, 660],
                                        direction: 'ltr',
                                        words: [
                                            { text: 'fame', box: [120, 620, 300, 660], confidence: 90, direction: 'ltr' },
                                            { text: 'fign', box: [320, 620, 500, 660], confidence: 91, direction: 'ltr' },
                                        ],
                                    },
                                ],
                            },
                        ],
                    },
                ],
            },
        ];
        // Original ordinals: 0='.;~^' (dropped), 1='il1' (dropped), 2='fame' -> 'same', 3='fign' -> 'sign'.
        const edits = new Map<number, string>([
            [2, 'same'],
            [3, 'sign'],
        ]);
        const result = filterFigureNoiseHocrPagesWithEdits(pages, edits, analysis, 1000, 1000);
        const kept = result.pages.flatMap((p) => p.blocks.flatMap((b) => b.paragraphs.flatMap((par) => par.lines.flatMap((l) => l.words))));
        expect(kept.map((w) => w.text)).toEqual(['fame', 'fign']);
        expect([...result.edits.entries()]).toEqual([
            [0, 'same'],
            [1, 'sign'],
        ]);
    });

    it('replaces bridged gutter lines with translated column crops and aborts replacement on severe recall drop', () => {
        const gutter = { x: 0.5, yTop: 0.2, yBottom: 0.8, confidence: 0.85 };
        const full: IHocrPage[] = [
            {
                box: [0, 0, 1000, 1000],
                width: 1000,
                height: 1000,
                blocks: [
                    {
                        box: [100, 50, 900, 900],
                        paragraphs: [
                            {
                                box: [100, 50, 900, 900],
                                direction: 'ltr',
                                lines: [
                                    {
                                        kind: 'line',
                                        box: [200, 50, 800, 90],
                                        direction: 'ltr',
                                        words: [{ text: 'Heading', box: [200, 50, 800, 90], confidence: 95, direction: 'ltr' }],
                                    },
                                    {
                                        kind: 'line',
                                        box: [100, 300, 900, 340],
                                        direction: 'ltr',
                                        words: [
                                            { text: 'Alpha', box: [100, 300, 260, 340], confidence: 90, direction: 'ltr' },
                                            { text: 'Beta', box: [600, 300, 760, 340], confidence: 90, direction: 'ltr' },
                                        ],
                                    },
                                ],
                            },
                        ],
                    },
                ],
            },
        ];
        const leftCrop = offsetHocrPages(
            [
                {
                    box: [0, 0, 510, 600],
                    width: 510,
                    height: 600,
                    blocks: [
                        {
                            box: [100, 100, 260, 140],
                            paragraphs: [
                                {
                                    box: [100, 100, 260, 140],
                                    direction: 'ltr',
                                    lines: [
                                        {
                                            kind: 'line',
                                            box: [100, 100, 260, 140],
                                            direction: 'ltr',
                                            words: [{ text: 'Alpha', box: [100, 100, 260, 140], confidence: 92, direction: 'ltr' }],
                                        },
                                    ],
                                },
                            ],
                        },
                    ],
                },
            ],
            0,
            200,
        );
        const rightCrop = offsetHocrPages(
            [
                {
                    box: [0, 0, 510, 600],
                    width: 510,
                    height: 600,
                    blocks: [
                        {
                            box: [110, 100, 270, 140],
                            paragraphs: [
                                {
                                    box: [110, 100, 270, 140],
                                    direction: 'ltr',
                                    lines: [
                                        {
                                            kind: 'line',
                                            box: [110, 100, 270, 140],
                                            direction: 'ltr',
                                            words: [{ text: 'Beta', box: [110, 100, 270, 140], confidence: 92, direction: 'ltr' }],
                                        },
                                    ],
                                },
                            ],
                        },
                    ],
                },
            ],
            490,
            200,
        );

        const replaced = replaceBridgedGutterLines(full, leftCrop, rightCrop, gutter, 1000, 1000);
        const words = replaced[0]!.blocks.flatMap((b) => b.paragraphs.flatMap((p) => p.lines.flatMap((l) => l.words)));
        expect(words.map((w) => [w.text, w.box])).toEqual([
            ['Heading', [200, 50, 800, 90]],
            ['Alpha', [100, 300, 260, 340]],
            ['Beta', [600, 300, 760, 340]],
        ]);

        // Safety invariant: empty crops must keep the original bridged lines instead of losing text.
        const fallback = replaceBridgedGutterLines(full, [], [], gutter, 1000, 1000);
        expect(fallback).toEqual(full);
    });

    it('crops P5 and P6 Netpbm rasters accurately', () => {
        const pixels = new Uint8Array(10 * 10);
        for (let y = 0; y < 10; y += 1) {
            for (let x = 0; x < 10; x += 1) {
                pixels[y * 10 + x] = y * 10 + x;
            }
        }
        const pgm = encodePnm(10, 10, 1, pixels);
        const cropped = cropPnmBytes(pgm, [2, 3, 7, 8]);
        expect(cropped).not.toBeNull();
        expect(cropped?.width).toBe(5);
        expect(cropped?.height).toBe(5);
        const header = parsePnmHeader(cropped!.bytes)!;
        expect(cropped!.bytes[header.headerBytes]).toBe(32); // (x=2, y=3)
        expect(cropped!.bytes[header.headerBytes + 5 * 5 - 1]).toBe(76); // (x=6, y=7)
    });
});
