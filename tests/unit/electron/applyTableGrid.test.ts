import {describe, expect, it} from 'vitest';
import type {IOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {applyTableGridsToStructuredLayer, type ITableRegionAssignment} from '@ocr-core/applyTableGrid';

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
                            words: [{text: 'Paradigm', bbox: [100, 40, 320, 90], direction: 'ltr', spaceAfter: true}],
                        },
                    ],
                },
                {
                    role: 'table',
                    lines: [
                        {
                            bbox: [120, 220, 880, 260],
                            direction: 'ltr',
                            words: [{text: 'HeaderSpan', bbox: [280, 220, 720, 260], direction: 'ltr', spaceAfter: true}],
                        },
                        {
                            bbox: [120, 420, 880, 460],
                            direction: 'ltr',
                            words: [
                                {text: 'LeftCell', bbox: [140, 420, 360, 460], direction: 'ltr', spaceAfter: true},
                                {text: 'RightCell', bbox: [620, 420, 840, 460], direction: 'ltr', spaceAfter: true},
                            ],
                        },
                        {
                            bbox: [120, 640, 880, 680],
                            direction: 'ltr',
                            words: [{text: 'BottomRight', bbox: [620, 640, 840, 680], direction: 'ltr', spaceAfter: false}],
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
                        {row: 0, col: 0, rowSpan: 1, colSpan: 2, bbox: [0, 0, 1, 0.33]},
                        {row: 1, col: 0, rowSpan: 2, colSpan: 1, bbox: [0, 0.33, 0.5, 1]},
                        {row: 1, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0.33, 1, 0.66]},
                        {row: 2, col: 1, rowSpan: 1, colSpan: 1, bbox: [0.5, 0.66, 1, 1]},
                    ],
                },
            },
        ];

        const out = applyTableGridsToStructuredLayer(layer, tables);
        expect(out.blocks[0]?.role).toBe('heading');
        const tableBlocks = out.blocks.filter((b) => b.tableCell !== undefined);
        expect(tableBlocks.map((b) => [b.tableCell, b.lines[0]!.words.map((w) => w.text).join(' ')])).toEqual([
            [{tableId: 1, row: 0, col: 0, colSpan: 2}, 'HeaderSpan'],
            [{tableId: 1, row: 1, col: 0, rowSpan: 2}, 'LeftCell'],
            [{tableId: 1, row: 1, col: 1}, 'RightCell'],
            [{tableId: 1, row: 2, col: 1}, 'BottomRight'],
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
                            words: [{text: 'PlainLine', bbox: [120, 220, 420, 260], direction: 'ltr', spaceAfter: false}],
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
                    cells: [{row: 0, col: 0, rowSpan: 1, colSpan: 1, bbox: [0, 0, 0.5, 0.5]}],
                },
            },
        ]);
        expect(out).toBe(layer);
    });
});
