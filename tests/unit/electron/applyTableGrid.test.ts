import { describe, expect, it } from 'vitest';
import type { IOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { applyTableGridsToStructuredLayer, tableRegionWords, type ITableRegionAssignment } from '@ocr-core/applyTableGrid';

describe('applyTableGridsToStructuredLayer', () => {
    it('assigns OCR words to spanned cells in row-major order without dropping any words', () => {
        const layer: IOcrStructuredPageLayer = {
            rasterWidthPx: 1000,
            rasterHeightPx: 1000,
            blocks: [
                {
                    role: 'heading',
                    lines: [
                        {
                            bbox: [100, 40, 900, 90],
                            direction: 'ltr',
                            words: [{ text: 'Paradigm', bbox: [100, 40, 320, 90], direction: 'ltr', spaceAfter: true }],
                        },
                    ],
                },
                {
                    role: 'table',
                    lines: [
                        {
                            bbox: [120, 220, 880, 260],
                            direction: 'ltr',
                            words: [{ text: 'HeaderSpan', bbox: [280, 220, 720, 260], direction: 'ltr', spaceAfter: true }],
                        },
                        {
                            bbox: [120, 420, 880, 460],
                            direction: 'ltr',
                            words: [
                                { text: 'LeftCell', bbox: [140, 420, 360, 460], direction: 'ltr', spaceAfter: true },
                                { text: 'RightCell', bbox: [620, 420, 840, 460], direction: 'ltr', spaceAfter: true },
                            ],
                        },
                        {
                            bbox: [120, 640, 880, 680],
                            direction: 'ltr',
                            words: [{ text: 'BottomRight', bbox: [620, 640, 840, 680], direction: 'ltr', spaceAfter: false }],
                        },
                    ],
                },
            ],
        };

        const tables: ITableRegionAssignment[] = [
            {
                tableId: 1,
                tableBbox: [0.1, 0.2, 0.9, 0.8],
                grid: {
                    rows: 3,
                    cols: 2,
                    confidence: 0.84,
                    rowCuts: [0, 0.33, 0.66, 1],
                    colCuts: [0, 0.5, 1],
                    cells: [
                        { row: 0, col: 0, rowSpan: 1, colSpan: 2, bbox: [0, 0, 1, 0.33] },
                        { row: 1, col: 0, rowSpan: 2, colSpan: 1, bbox: [0, 0.33, 0.5, 1] },
                        { row: 1, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0.33, 1, 0.66] },
                        { row: 2, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0.66, 1, 1] },
                    ],
                },
            },
        ];

        const out = applyTableGridsToStructuredLayer(layer, tables);
        expect(out.blocks[0]?.role).toBe('heading');
        const tableBlocks = out.blocks.filter((b) => b.tableCell !== undefined);
        expect(tableBlocks.map((b) => [b.tableCell, b.lines[0]!.words.map((w) => w.text).join(' ')])).toEqual([
            [{ tableId: 1, row: 0, col: 0, colSpan: 2 }, 'HeaderSpan'],
            [{ tableId: 1, row: 1, col: 0, rowSpan: 2 }, 'LeftCell'],
            [{ tableId: 1, row: 1, col: 1 }, 'RightCell'],
            [{ tableId: 1, row: 2, col: 1 }, 'BottomRight'],
        ]);
        expect(out.blocks.at(-1)?.lines.at(-1)?.words.at(-1)?.spaceAfter).toBe(false);
    });

    it('falls back cleanly when grid confidence is below threshold', () => {
        const layer: IOcrStructuredPageLayer = {
            rasterWidthPx: 1000,
            rasterHeightPx: 1000,
            blocks: [
                {
                    role: 'table',
                    lines: [
                        {
                            bbox: [120, 220, 880, 260],
                            direction: 'ltr',
                            words: [{ text: 'PlainLine', bbox: [120, 220, 420, 260], direction: 'ltr', spaceAfter: false }],
                        },
                    ],
                },
            ],
        };
        const out = applyTableGridsToStructuredLayer(layer, [
            {
                tableId: 1,
                tableBbox: [0.1, 0.2, 0.9, 0.8],
                grid: {
                    rows: 2,
                    cols: 2,
                    confidence: 0.3,
                    rowCuts: [0, 0.5, 1],
                    colCuts: [0, 0.5, 1],
                    cells: [{ row: 0, col: 0, rowSpan: 1, colSpan: 1, bbox: [0, 0, 0.5, 0.5] }],
                },
            },
        ]);
        expect(out).toBe(layer);
    });

    it('preserves untouched prose baselines, trailing caption order, cell paragraphBreak, and rotated textAngle', () => {
        const layer: IOcrStructuredPageLayer = {
            rasterWidthPx: 1000,
            rasterHeightPx: 1000,
            blocks: [
                {
                    role: 'body',
                    lines: [
                        // Leading prose with explicit padded box & baseline must stay verbatim.
                        {
                            bbox: [100, 50, 400, 90],
                            direction: 'ltr',
                            baseline: { slope: 0, intercept: -6 },
                            words: [{ text: 'Intro', bbox: [110, 54, 240, 82], direction: 'ltr', spaceAfter: true }],
                        },
                        // Table lines inside the same OCR block, with rotated header + paragraph break.
                        {
                            bbox: [120, 220, 880, 280],
                            direction: 'ltr',
                            textAngle: 90,
                            words: [{ text: 'RotHead', bbox: [140, 220, 200, 280], direction: 'ltr', spaceAfter: true }],
                        },
                        {
                            bbox: [120, 420, 880, 450],
                            direction: 'ltr',
                            words: [
                                { text: 'P1', bbox: [140, 420, 220, 450], direction: 'ltr', spaceAfter: true },
                                { text: 'R1', bbox: [620, 420, 700, 450], direction: 'ltr', spaceAfter: true },
                            ],
                        },
                        {
                            bbox: [120, 460, 880, 490],
                            direction: 'ltr',
                            paragraphBreak: true,
                            words: [{ text: 'P2', bbox: [140, 460, 220, 490], direction: 'ltr', spaceAfter: true }],
                        },
                        // Trailing caption after the table inside the same OCR block must stay AFTER table cells.
                        {
                            bbox: [100, 840, 500, 880],
                            direction: 'ltr',
                            baseline: { slope: 0, intercept: -5 },
                            words: [{ text: 'TableCaption', bbox: [110, 844, 340, 874], direction: 'ltr', spaceAfter: false }],
                        },
                    ],
                },
            ],
        };
        const out = applyTableGridsToStructuredLayer(layer, [
            {
                tableId: 1,
                tableBbox: [0.1, 0.2, 0.9, 0.8],
                grid: {
                    rows: 2,
                    cols: 2,
                    confidence: 0.9,
                    rowCuts: [0, 0.35, 1],
                    colCuts: [0, 0.5, 1],
                    cells: [
                        { row: 0, col: 0, rowSpan: 1, colSpan: 1, bbox: [0, 0, 0.5, 0.35] },
                        { row: 0, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0, 1, 0.35] },
                        { row: 1, col: 0, rowSpan: 1, colSpan: 1, bbox: [0, 0.35, 0.5, 1] },
                        { row: 1, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0.35, 1, 1] },
                    ],
                },
            },
        ]);

        // Order: Intro block -> 3 populated table cells -> TableCaption block.
        expect(out.blocks[0]?.lines[0]?.words[0]?.text).toBe('Intro');
        expect(out.blocks[0]?.lines[0]?.bbox).toEqual([100, 50, 400, 90]);
        expect(out.blocks[0]?.lines[0]?.baseline).toEqual({ slope: 0, intercept: -6 });

        expect(out.blocks[1]?.tableCell).toEqual({ tableId: 1, row: 0, col: 0 });
        expect(out.blocks[1]?.lines[0]?.textAngle).toBe(90);

        expect(out.blocks[2]?.tableCell).toEqual({ tableId: 1, row: 1, col: 0 });
        expect(out.blocks[2]?.lines.map((l) => [l.words[0]?.text, l.paragraphBreak])).toEqual([
            ['P1', undefined],
            ['P2', true],
        ]);

        expect(out.blocks[3]?.tableCell).toEqual({ tableId: 1, row: 1, col: 1 });

        expect(out.blocks[4]?.lines[0]?.words[0]?.text).toBe('TableCaption');
        expect(out.blocks[4]?.lines[0]?.bbox).toEqual([100, 840, 500, 880]);
    });

    it('leaves a prose line that the coarse table box cuts through whole in its paragraph', () => {
        const word = (text: string, x1: number, y1: number, x2: number, y2: number) => ({
            text,
            bbox: [x1, y1, x2, y2] as [number, number, number, number],
            direction: 'ltr' as const,
            spaceAfter: true,
        });
        const layer: IOcrStructuredPageLayer = {
            rasterWidthPx: 1000,
            rasterHeightPx: 1000,
            blocks: [
                {
                    role: 'table',
                    lines: [
                        {
                            bbox: [200, 220, 800, 250],
                            direction: 'ltr',
                            words: [word('aktyor', 200, 220, 300, 250), word('shchuka', 700, 220, 800, 250)],
                        },
                        {
                            bbox: [200, 300, 800, 330],
                            direction: 'ltr',
                            words: [word('armiya', 200, 300, 300, 330), word('aktyor', 700, 300, 800, 330)],
                        },
                    ],
                },
                {
                    role: 'body',
                    lines: [
                        // The table box ends at y = 380, inside this paragraph's first line.
                        {
                            bbox: [200, 360, 800, 394],
                            direction: 'ltr',
                            words: [word('Chtoby', 200, 360, 300, 392), word('pri', 520, 367, 600, 394), word('slo-', 760, 360, 800, 392)],
                        },
                        { bbox: [100, 400, 880, 435], direction: 'ltr', words: [word('va', 100, 400, 160, 435)] },
                    ],
                },
            ],
        };
        const tableBbox = [0.15, 0.2, 0.85, 0.38] as const;

        expect(tableRegionWords(layer, tableBbox).map((w) => w.text)).toEqual(['aktyor', 'shchuka', 'armiya', 'aktyor']);
        const out = applyTableGridsToStructuredLayer(layer, [
            {
                tableId: 1,
                tableBbox,
                grid: {
                    rows: 2,
                    cols: 2,
                    confidence: 0.9,
                    rowCuts: [0, 0.5, 1],
                    colCuts: [0, 0.5, 1],
                    cells: [
                        { row: 0, col: 0, rowSpan: 1, colSpan: 1, bbox: [0, 0, 0.5, 0.5] },
                        { row: 0, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0, 1, 0.5] },
                        { row: 1, col: 0, rowSpan: 1, colSpan: 1, bbox: [0, 0.5, 0.5, 1] },
                        { row: 1, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0.5, 1, 1] },
                    ],
                },
            },
        ]);
        expect(out.blocks.filter((b) => b.tableCell !== undefined)).toHaveLength(4);
        const proseLines = (block: IOcrStructuredPageLayer['blocks'][number] | undefined) =>
            block?.lines.map((line) => [line.bbox, line.words.map((w) => [w.text, w.bbox])]);
        expect(proseLines(out.blocks.at(-1))).toEqual(proseLines(layer.blocks[1]));
    });

    it('declines converting a tall unspanned two-column prose block into an N-by-2 line-grid table', () => {
        const lines = Array.from({ length: 12 }, (_, row) => {
            const y1 = 100 + row * 60;
            const y2 = y1 + 30;
            return {
                bbox: [60, y1, 940, y2] as [number, number, number, number],
                direction: 'ltr' as const,
                words: [
                    ...Array.from({ length: 5 }, (__, wi) => ({
                        text: `left${row}_${wi}`,
                        bbox: [60 + wi * 70, y1, 120 + wi * 70, y2] as [number, number, number, number],
                        direction: 'ltr' as const,
                        spaceAfter: true,
                    })),
                    ...Array.from({ length: 5 }, (__, wi) => ({
                        text: `right${row}_${wi}`,
                        bbox: [540 + wi * 70, y1, 600 + wi * 70, y2] as [number, number, number, number],
                        direction: 'ltr' as const,
                        spaceAfter: true,
                    })),
                ],
            };
        });
        const layer: IOcrStructuredPageLayer = {
            rasterWidthPx: 1000,
            rasterHeightPx: 1000,
            blocks: [{ role: 'body', lines }],
        };
        const cells = Array.from({ length: 12 }, (_, row) => [
            { row, col: 0, rowSpan: 1, colSpan: 1, bbox: [0, row / 12, 0.5, (row + 1) / 12] as [number, number, number, number] },
            { row, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, row / 12, 1, (row + 1) / 12] as [number, number, number, number] },
        ]).flat();

        const out = applyTableGridsToStructuredLayer(layer, [
            {
                tableId: 1,
                tableBbox: [0.05, 0.08, 0.95, 0.85],
                grid: {
                    rows: 12,
                    cols: 2,
                    confidence: 0.82,
                    rowCuts: Array.from({ length: 13 }, (_, i) => i / 12),
                    colCuts: [0, 0.5, 1],
                    cells,
                },
            },
        ]);
        // Must leave all 120 prose words intact without emitting tableCell blocks!
        expect(out.blocks.every((b) => b.tableCell === undefined)).toBe(true);
        expect(out.blocks.flatMap((b) => b.lines.flatMap((l) => l.words))).toHaveLength(120);
    });
});
