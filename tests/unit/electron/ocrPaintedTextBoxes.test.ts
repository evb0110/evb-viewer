import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {getDocument} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {describe, expect, it} from 'vitest';
import type {IOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {createPdfjsNodeDocumentOptions} from '@electron/features/search/pdfjsPageTexts';
import {
    extractPdfjsPageTextAndBoxes,
    filterOcrLayerPaintedWords,
    parsePdftotextBboxPages,
    probePdfjsPageTextAndBoxes,
} from '@ocr-core/paintedTextBoxes';

function makeLayer(
    words: Array<{text: string; bbox: [number, number, number, number]}>,
    preprocessInverse?: [number, number, number, number, number, number],
): IOcrStructuredPageLayer {
    return {
        rasterWidthPx: 1000,
        rasterHeightPx: 2000,
        ...(preprocessInverse ? {preprocessInverse} : {}),
        blocks: [
            {
                lines: words.map((word, index) => ({
                    bbox: word.bbox,
                    direction: 'ltr',
                    words: [{text: word.text, bbox: word.bbox, direction: 'ltr', spaceAfter: index < words.length - 1}],
                })),
            },
        ],
    };
}

describe('hybrid OCR painted text box filtering', () => {
    it('parses pdftotext -cropbox -bbox pages including self-closing empty pages', () => {
        const xml = [
            '<html><body><doc>',
            '<page width="200" height="400"><word xMin="20" yMin="40" xMax="40" yMax="60">8</word></page>',
            '<page width="200" height="400"/>',
            '<page width="200" height="400"><word xMin="10" yMin="360" xMax="110" yMax="380">Footnote</word></page>',
            '</doc></body></html>',
        ].join('');
        expect(parsePdftotextBboxPages(xml, 3)).toEqual([[[0.1, 0.1, 0.2, 0.15]], [], [[0.05, 0.9, 0.55, 0.95]]]);
    });

    it('drops OCR words overlapping painted folios, footnotes, and multi-glyph formulas while keeping body words', () => {
        const layer = makeLayer([
            {text: '8', bbox: [95, 195, 205, 305]},
            {text: 'BodyWord', bbox: [100, 600, 400, 680]},
            // One OCR token spanning 3 adjacent painted character boxes (e.g. a patched formula).
            {text: '4k+1', bbox: [100, 1200, 220, 1260]},
            {text: 'TrailingBody', bbox: [100, 1400, 420, 1480]},
            {text: 'Footnote', bbox: [50, 1800, 550, 1900]},
        ]);
        const painted: Array<[number, number, number, number]> = [
            [0.1, 0.1, 0.2, 0.15],
            [0.1, 0.6, 0.14, 0.63],
            [0.14, 0.6, 0.18, 0.63],
            [0.18, 0.6, 0.22, 0.63],
            [0.05, 0.9, 0.55, 0.95],
        ];

        const filtered = filterOcrLayerPaintedWords(layer, painted);
        const remaining = filtered.blocks.flatMap((block) => block.lines.flatMap((line) => line.words));
        expect(remaining.map((word) => word.text)).toEqual(['BodyWord', 'TrailingBody']);
        expect(remaining[0]?.spaceAfter).toBe(true);
        expect(remaining[1]?.spaceAfter).toBe(false);
    });

    it('maps OCR boxes through preprocessInverse before comparing against painted text boxes', () => {
        // Cleaned raster shifted left by 50 px relative to the original render (inverse adds +50 to x).
        const layer = makeLayer(
            [
                {text: '8', bbox: [50, 200, 150, 300]},
                {text: 'Body', bbox: [50, 800, 300, 880]},
            ],
            [1, 0, 0, 1, 50, 0],
        );
        const filtered = filterOcrLayerPaintedWords(layer, [[0.1, 0.1, 0.2, 0.15]]);
        expect(filtered.blocks.flatMap((b) => b.lines.flatMap((l) => l.words.map((w) => w.text)))).toEqual(['Body']);
    });

    it('normalizes quarter-turned pdftotext -cropbox -bbox coordinates against displayed crop dimensions', () => {
        // Poppler emits unrotated CropBox dimensions (200x350) even on 90/270-degree pages
        // whose word coordinates lie in displayed 350x200 space.
        const xml = [
            '<html><body><doc>',
            '<page width="200.000000" height="350.000000"><word xMin="317.5" yMin="20" xMax="328.6" yMax="33.3">88</word></page>',
            '<page width="200.000000" height="350.000000"><word xMin="21.4" yMin="166.7" xMax="32.5" yMax="180">88</word></page>',
            '</doc></body></html>',
        ].join('');
        const [rot90, rot270] = parsePdftotextBboxPages(xml, 2, [90, 270]);
        expect(rot90).toHaveLength(1);
        expect(rot90![0]![0]).toBeCloseTo(317.5 / 350, 4);
        expect(rot90![0]![1]).toBeCloseTo(20 / 200, 4);
        expect(rot90![0]![2]).toBeCloseTo(328.6 / 350, 4);
        expect(rot90![0]![3]).toBeCloseTo(33.3 / 200, 4);

        expect(rot270).toHaveLength(1);
        expect(rot270![0]![0]).toBeCloseTo(21.4 / 350, 4);
        expect(rot270![0]![1]).toBeCloseTo(166.7 / 200, 4);
        expect(rot270![0]![2]).toBeCloseTo(32.5 / 350, 4);
        expect(rot270![0]![3]).toBeCloseTo(180 / 200, 4);
    });

    it('extracts text and normalized boxes from PDF.js pages on unrotated, rotated, and vertical-font viewports', async () => {
        const unrotated = await extractPdfjsPageTextAndBoxes({
            getViewport: () => ({width: 200, height: 400, transform: [1, 0, 0, -1, 0, 400]}),
            getTextContent: async () => ({
                items: [{str: '8', hasEOL: true, transform: [10, 0, 0, 10, 20, 350], width: 10, height: 10}],
            }),
        });
        expect(unrotated.text).toBe('8\n');
        expect(unrotated.boxes).toEqual([[0.1, 0.105, 0.15, 0.13]]);

        // 90-degree clockwise viewport (page 200x400 rotated -> displayed 400x200): (x, y) -> (y, x).
        const rotated = await extractPdfjsPageTextAndBoxes({
            getViewport: () => ({width: 400, height: 200, transform: [0, 1, 1, 0, 0, 0]}),
            getTextContent: async () => ({
                items: [{str: '8', hasEOL: false, transform: [10, 0, 0, 10, 20, 350], width: 10, height: 10}],
            }),
        });
        expect(rotated.text).toBe('8');
        expect(rotated.boxes).toEqual([[0.87, 0.1, 0.895, 0.15]]);

        // Missing viewport transform reports boxes as unavailable instead of an empty list.
        const missingTransform = await probePdfjsPageTextAndBoxes(
            {
                getViewport: () => ({width: 200, height: 400}),
                getTextContent: async () => ({items: [{str: '8'}]}),
            },
            '[unavailable]',
        );
        expect(missingTransform).toEqual({text: '8', boxes: undefined});

        // Real vertical-writing fixture with pinned PDF.js suppresses the vertical painted header.
        const verticalBytes = new Uint8Array(await readFile(resolve(process.cwd(), 'tests/fixtures/browser/search/vertical.pdf')));
        const loadingTask = getDocument({data: verticalBytes, ...createPdfjsNodeDocumentOptions()});
        try {
            const pdf = await loadingTask.promise;
            const page = await pdf.getPage(1);
            const extracted = await extractPdfjsPageTextAndBoxes(page);
            expect(extracted.text).toBe('日本語文');
            expect(extracted.boxes).toHaveLength(1);
            // Suppresses the vertical header whether located at Poppler's [200,72,220,152] or rendered ink [192,91,207,170].
            const layer: IOcrStructuredPageLayer = {
                rasterWidthPx: 612,
                rasterHeightPx: 792,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [200, 72, 220, 152],
                                direction: 'ltr',
                                words: [{text: '日本語文', bbox: [200, 72, 220, 152], direction: 'ltr', spaceAfter: true}],
                            },
                            {
                                bbox: [192, 91, 207, 170],
                                direction: 'ltr',
                                words: [{text: '日本語文', bbox: [192, 91, 207, 170], direction: 'ltr', spaceAfter: true}],
                            },
                            {
                                bbox: [320, 400, 480, 440],
                                direction: 'ltr',
                                words: [{text: 'BodyScan', bbox: [320, 400, 480, 440], direction: 'ltr', spaceAfter: false}],
                            },
                        ],
                    },
                ],
            };
            const filtered = filterOcrLayerPaintedWords(layer, extracted.boxes);
            expect(filtered.blocks.flatMap((b) => b.lines.flatMap((l) => l.words.map((w) => w.text)))).toEqual(['BodyScan']);
        } finally {
            await loadingTask.destroy();
        }
    });
});
