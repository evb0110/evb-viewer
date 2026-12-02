import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import * as v from 'valibot';
import {describe, expect, it} from 'vitest';
import {
    decodeOcrStructuredPageLayer,
    encodeOcrStructuredPageLayer,
    ocrAffineFromMatrix,
    OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES,
    OCR_STRUCTURED_PAGE_LAYER_SCHEMA,
    type IOcrStructuredPageLayer,
} from '@contracts/ocrStructuredPageLayer';
import {readHocrPages} from '@ocr-core/hocrReading';
import {buildOcrPageLayer, normalizeGreekMicroSign, ocrPageLayerText, ocrPageLayerWords} from '@ocr-core/ocrPageLayer';
import {recognizeOcrPages, type IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';

const FIXTURE = readFileSync(join(process.cwd(), 'native/protocol-fixtures/pdf-page-ops-ocr-structured-layer.json'), 'utf8');

/** An edit of the fixture that `pdf-page-ops-ocr-structured-layer-cases.json` describes, read by both test suites. */
interface ISharedLayerCase {
    label: string;
    path?: (string | number)[];
    value?: unknown;
    valueSource?: string;
    valueHex?: string;
    omit?: true;
    repeat?: number;
    prefixHex?: string;
}

const SHARED_CASES = JSON.parse(
    readFileSync(join(process.cwd(), 'native/protocol-fixtures/pdf-page-ops-ocr-structured-layer-cases.json'), 'utf8'),
) as Record<'refused' | 'accepted', ISharedLayerCase[]>;

function hexBytes(hex: string) {
    return Uint8Array.from(hex.match(/../gu)!, (pair) => Number.parseInt(pair, 16));
}

/** The fixture with the case's edit, as bytes. */
function sharedCaseBytes(sharedCase: ISharedLayerCase) {
    const marker = JSON.stringify('__EVB_SHARED_CASE_EDIT__');
    const encoder = new TextEncoder();
    const layer = JSON.parse(FIXTURE) as Record<string, any>;
    let edit: Uint8Array | undefined;
    if (sharedCase.path) {
        const key = sharedCase.path.at(-1)!;
        const parent = sharedCase.path.slice(0, -1).reduce<Record<string | number, any>>((value, step) => value[step], layer);
        if (sharedCase.omit) {
            delete parent[key];
        } else if (sharedCase.repeat !== undefined) {
            parent[key] = Array.from({length: sharedCase.repeat}, () => parent[key][0]);
        } else {
            edit =
                sharedCase.valueSource !== undefined
                    ? encoder.encode(sharedCase.valueSource)
                    : sharedCase.valueHex !== undefined
                      ? hexBytes(sharedCase.valueHex)
                      : encoder.encode(JSON.stringify(sharedCase.value));
            parent[key] = JSON.parse(marker);
        }
    }
    const [before, after] = JSON.stringify(layer).split(marker) as [string, string?];
    return new Uint8Array([
        ...(sharedCase.prefixHex === undefined ? [] : hexBytes(sharedCase.prefixHex)),
        ...encoder.encode(before),
        ...(edit && after !== undefined ? [...edit, ...encoder.encode(after)] : []),
    ]);
}

describe('buildOcrPageLayer', () => {
    const hocr = tesseractHocr(1000, 600, [
        {
            lines: [
                {
                    box: [10, 10, 400, 50],
                    geometry: 'baseline 0.012 -6',
                    words: [
                        {text: 'First', box: [10, 10, 120, 50]},
                        {text: 'line', box: [140, 12, 230, 50]},
                    ],
                },
                {
                    box: [10, 60, 400, 100],
                    words: [
                        {text: 'Skipped', box: [10, 60, 10, 100]},
                        {text: 'kept\u0007', box: [30, 60, 990, 100]},
                    ],
                },
            ],
        },
        {
            direction: 'rtl',
            lang: 'heb',
            lines: [
                {
                    box: [500, 200, 990, 260],
                    words: [
                        {text: 'שלום', box: [800, 200, 990, 260]},
                        {text: 'PDF', box: [600, 205, 760, 255], attributes: " dir='ltr' lang='eng'"},
                    ],
                },
            ],
        },
        {lines: [{box: [100, 300, 140, 590], geometry: 'textangle 90', words: [{text: 'sideways', box: [100, 300, 140, 590]}]}]},
    ]);

    it('keeps blocks, lines, words, directions, baselines and text angles in recognition order', () => {
        const layer = buildOcrPageLayer(readHocrPages(hocr), {width: 1000, height: 600, preprocessInverse: [1, 0, 0, 1, -3, 4]});
        expect(v.is(OCR_STRUCTURED_PAGE_LAYER_SCHEMA, layer)).toBe(true);
        expect(layer).toEqual<IOcrStructuredPageLayer>({
            rasterWidthPx: 1000,
            rasterHeightPx: 600,
            preprocessInverse: [1, 0, 0, 1, -3, 4],
            blocks: [
                {
                    lines: [
                        {
                            bbox: [10, 10, 400, 50],
                            direction: 'ltr',
                            baseline: {slope: 0.012, intercept: -6},
                            words: [
                                {text: 'First', bbox: [10, 10, 120, 50], direction: 'ltr', spaceAfter: true},
                                {text: 'line', bbox: [140, 12, 230, 50], direction: 'ltr', spaceAfter: true},
                            ],
                        },
                        {
                            bbox: [10, 60, 400, 100],
                            direction: 'ltr',
                            // A word without extent is left out, as from Tesseract's own PDF; a control character goes.
                            words: [{text: 'kept', bbox: [30, 60, 990, 100], direction: 'ltr', spaceAfter: true}],
                        },
                    ],
                },
                {
                    lines: [
                        {
                            bbox: [500, 200, 990, 260],
                            direction: 'rtl',
                            words: [
                                {text: 'שלום', bbox: [800, 200, 990, 260], direction: 'rtl', spaceAfter: true},
                                {text: 'PDF', bbox: [600, 205, 760, 255], direction: 'ltr', spaceAfter: true},
                            ],
                        },
                    ],
                },
                {
                    lines: [
                        {
                            bbox: [100, 300, 140, 590],
                            direction: 'ltr',
                            textAngle: 90,
                            // The page's last word ends the layer's text without a space.
                            words: [{text: 'sideways', bbox: [100, 300, 140, 590], direction: 'ltr', spaceAfter: false}],
                        },
                    ],
                },
            ],
        });
        expect(ocrPageLayerText(layer)).toBe('First line\nkept\nשלום PDF\nsideways');
    });

    it('replaces the text of the words early-print reading edited, by their place in hOCR order', () => {
        const layer = buildOcrPageLayer(
            readHocrPages(hocr),
            {width: 1000, height: 600},
            new Map([
                [1, 'lîne'],
                [3, 'kept here'],
            ]),
        );
        // The dropped word still counts: edits name every word Tesseract listed.
        expect(ocrPageLayerWords(layer).map((word) => word.text)).toEqual(['First', 'lîne', 'kept here', 'שלום', 'PDF', 'sideways']);
    });

    it('clamps boxes to the raster and drops a page without words', () => {
        const overflowing = tesseractHocr(200, 100, [
            {lines: [{box: [150, 40, 260, 120], words: [{text: 'edge', box: [150, 40, 260, 120]}]}]},
        ]);
        expect(buildOcrPageLayer(readHocrPages(overflowing), {width: 200, height: 100}).blocks[0]!.lines[0]).toMatchObject({
            bbox: [150, 40, 200, 100],
            words: [{bbox: [150, 40, 200, 100]}],
        });
        expect(buildOcrPageLayer(readHocrPages(tesseractHocr(200, 100, [])), {width: 200, height: 100})).toEqual({
            rasterWidthPx: 200,
            rasterHeightPx: 100,
            blocks: [],
        });
    });

    it('honors word.spaceAfter in ocrPageLayerText without inserting spaces when false', () => {
        const layer: IOcrStructuredPageLayer = {
            rasterWidthPx: 400,
            rasterHeightPx: 120,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [10, 10, 300, 40],
                            direction: 'ltr',
                            words: [
                                {text: 'foo', bbox: [10, 10, 80, 40], direction: 'ltr', spaceAfter: false},
                                {text: 'bar', bbox: [80, 10, 150, 40], direction: 'ltr', spaceAfter: true},
                                {text: 'baz', bbox: [160, 10, 240, 40], direction: 'ltr', spaceAfter: true},
                            ],
                        },
                        {
                            bbox: [10, 50, 200, 80],
                            direction: 'ltr',
                            words: [
                                {text: 'α', bbox: [10, 50, 40, 80], direction: 'ltr', spaceAfter: false},
                                {text: 'β', bbox: [40, 50, 70, 80], direction: 'ltr', spaceAfter: false},
                            ],
                        },
                    ],
                },
            ],
        };
        expect(ocrPageLayerText(layer)).toBe('foobar baz\nαβ');
    });

    it('escapes block.lang when building synthetic hOCR test fixtures', () => {
        const hocr = tesseractHocr(200, 100, [
            {
                lang: "eng' data-x='1",
                lines: [{box: [10, 10, 100, 40], words: [{text: 'ok', box: [10, 10, 100, 40]}]}],
            },
        ]);
        expect(readHocrPages(hocr)[0]?.blocks[0]?.paragraphs[0]?.lang).toBe("eng' data-x='1");
    });
});

describe('normalizeGreekMicroSign', () => {
    it.each([
        ['a Greek word', {text: 'µέτρα', lang: 'ell'}, 'μέτρα'],
        ['a Greek word a Greek model read', {text: 'µέτρο', lang: 'ell'}, 'μέτρο'],
        ['a Greek word another model read', {text: 'αµ', lang: 'eng'}, 'αμ'],
        ['a lone sign a Greek model read', {text: 'µ.', lang: 'grc'}, 'μ.'],
        ['a unit an English model read', {text: 'µm', lang: 'eng'}, 'µm'],
        ['a unit a Greek model read beside Latin letters', {text: 'µm', lang: 'ell'}, 'µm'],
        ['a unit beside a Greek symbol an English model read', {text: '3Ω/µm', lang: 'eng'}, '3Ω/µm'],
        ['a sign beside a Cyrillic letter a Greek model read', {text: 'мµ', lang: 'ell'}, 'мµ'],
        ['a sign beside a Latin letter in a word with Greek', {text: 'αβ-µm', lang: 'ell'}, 'αβ-µm'],
        ['a sign within decomposed Greek letters', {text: 'µε\u0301τρο', lang: 'eng'}, 'με\u0301τρο'],
        ['a lone sign an English model read', {text: 'µ', lang: 'eng'}, 'µ'],
        ['a lone sign a Greek model read', {text: 'µ', lang: 'ell'}, 'μ'],
        ['a lone sign without a language', {text: 'µ'}, 'µ'],
    ])('%s', (_label, word, expected) => {
        expect(normalizeGreekMicroSign(word)).toBe(expected);
    });

    it('applies to the words of a page, not the whole page', () => {
        const hocr = tesseractHocr(600, 100, [
            {
                lang: 'ell',
                lines: [
                    {
                        box: [10, 10, 590, 50],
                        words: [
                            {text: '10', box: [10, 10, 60, 50], attributes: " lang='eng'"},
                            {text: 'µm', box: [70, 10, 150, 50], attributes: " lang='eng'"},
                            {text: 'µέτρα', box: [160, 10, 300, 50]},
                        ],
                    },
                ],
            },
        ]);
        expect(ocrPageLayerText(buildOcrPageLayer(readHocrPages(hocr), {width: 600, height: 100}))).toBe('10 µm μέτρα');
    });
});

describe('the structured page layer contract', () => {
    it('reads the fixture the Rust writer reads, and round-trips its bytes', () => {
        const layer = decodeOcrStructuredPageLayer(new TextEncoder().encode(FIXTURE));
        expect(layer).toEqual(JSON.parse(FIXTURE));
        expect(decodeOcrStructuredPageLayer(encodeOcrStructuredPageLayer(layer!))).toEqual(layer);
    });

    it.each(SHARED_CASES.refused.map((sharedCase) => [sharedCase.label, sharedCase] as const))(
        'refuses %s, as the writer does',
        (_label, sharedCase) => {
            expect(decodeOcrStructuredPageLayer(sharedCaseBytes(sharedCase))).toBeNull();
        },
    );

    it.each(SHARED_CASES.accepted.map((sharedCase) => [sharedCase.label, sharedCase] as const))(
        'accepts %s, as the writer does',
        (_label, sharedCase) => {
            expect(decodeOcrStructuredPageLayer(sharedCaseBytes(sharedCase))).not.toBeNull();
        },
    );

    it('turns an affine 3 x 3 matrix into the layer six numbers', () => {
        expect(
            ocrAffineFromMatrix([
                [0.9994, -0.0349, 61.5],
                [0.0349, 0.9994, -42.25],
                [0, 0, 1],
            ]),
        ).toEqual([0.9994, 0.0349, -0.0349, 0.9994, 61.5, -42.25]);
    });

    it('refuses to encode a layer larger than the 16 MiB writer ceiling', () => {
        const oversized: IOcrStructuredPageLayer = {
            rasterWidthPx: 200,
            rasterHeightPx: 100,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [10, 10, 190, 40],
                            direction: 'ltr',
                            words: [
                                {
                                    text: 'a'.repeat(OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES),
                                    bbox: [10, 10, 190, 40],
                                    direction: 'ltr',
                                    spaceAfter: false,
                                },
                            ],
                        },
                    ],
                },
            ],
        };
        expect(() => encodeOcrStructuredPageLayer(oversized)).toThrow(RangeError);
    });

    it('fails an oversized page layer per page in recognizeOcrPages without poisoning sibling pages', async () => {
        const encoder = new TextEncoder();
        const oversizedHocr = encoder.encode(
            tesseractHocr(200, 100, [
                {
                    lines: [
                        {
                            box: [10, 10, 190, 40],
                            words: [{text: 'a'.repeat(OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES), box: [10, 10, 190, 40]}],
                        },
                    ],
                },
            ]),
        );
        const normalHocr = encoder.encode(
            tesseractHocr(200, 100, [{lines: [{box: [10, 10, 190, 40], words: [{text: 'ok', box: [10, 10, 190, 40]}]}]}]),
        );
        const accepted: IOcrRecognizedPage[] = [];
        const released: number[] = [];

        const result = await recognizeOcrPages({
            pages: [
                {pageNumber: 1, languages: ['eng']},
                {pageNumber: 2, languages: ['eng']},
            ],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({image: pageNumber, width: 200, height: 100}),
            releaseRaster: (pageNumber) => released.push(pageNumber),
            runEngine: async (request) => ({
                passes: [{stderr: '', outputs: [request.image === 1 ? oversizedHocr : normalHocr]}],
            }),
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array([1]),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(result.acceptedPages).toEqual([2]);
        expect(accepted.map((page) => page.pageNumber)).toEqual([2]);
        expect(result.errors.items).toHaveLength(1);
        expect(result.errors.items[0]).toContain('Page 1:');
        expect(result.errors.items[0]).toContain(`${OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES}`);
        expect(released).toEqual([1, 2]);
    });

    it('bases multilingual small-text upsampling on the primary language pass regardless of lane ping-pong order', async () => {
        const encoder = new TextEncoder();
        const smallTextHocr = (text: string) => {
            const words = text.split(' ');
            return encoder.encode(
                tesseractHocr(480, 140, [
                    {
                        lines: [
                            {
                                box: [10, 10, 460, 22],
                                words: words.map((word, index) => ({
                                    text: word,
                                    box: [10 + index * 35, 10, 40 + index * 35, 22] as const,
                                })),
                            },
                        ],
                    },
                ]),
            );
        };
        const lowDpiPrimaryText = 'Itis an ox or an ax in my ox now on it';
        const highDpiPrimaryText = 'It is an ox or an ax in my ox now on it';
        const tallGarbageHocr = encoder.encode(
            tesseractHocr(480, 140, [
                {
                    lines: [
                        {
                            box: [10, 10, 420, 60],
                            words: Array.from({length: 10}, (_, index) => ({
                                text: 'אבג',
                                box: [10 + index * 40, 10, 45 + index * 40, 60] as const,
                                direction: 'rtl' as const,
                            })),
                        },
                    ],
                },
            ]),
        );
        const renderedDpis: Array<[number, number]> = [];
        const accepted: IOcrRecognizedPage[] = [];

        const result = await recognizeOcrPages({
            pages: [
                {pageNumber: 1, languages: ['eng', 'heb']},
                {pageNumber: 2, languages: ['eng', 'heb']},
            ],
            extractionDpi: 300,
            sourceDpiByPage: new Map([
                [1, 72],
                [2, 72],
            ]),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber, dpi) => {
                renderedDpis.push([pageNumber, dpi]);
                return {image: {pageNumber, dpi}, width: dpi === 72 ? 480 : 1334, height: dpi === 72 ? 140 : 389};
            },
            runEngine: async (request) => {
                const pass = request.passes[0]!;
                const isPrimary = pass.models.includes('eng');
                if (request.image.dpi === 72) {
                    return {
                        passes: [{stderr: '', outputs: [isPrimary ? smallTextHocr(lowDpiPrimaryText) : tallGarbageHocr]}],
                    };
                }
                return {
                    passes: [
                        {
                            stderr: '',
                            outputs: [isPrimary ? smallTextHocr(highDpiPrimaryText) : encoder.encode(tesseractHocr(1334, 389, []))],
                        },
                    ],
                };
            },
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array([1]),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(result.acceptedPages).toEqual([1, 2]);
        expect(renderedDpis).toEqual([
            [1, 72],
            [1, 200],
            [2, 72],
            [2, 200],
        ]);
        expect(accepted.map((page) => ocrPageLayerText(page.layer))).toEqual([highDpiPrimaryText, highDpiPrimaryText]);
    });

    it('waits for all early-print model preparations and gives a fatal storage-quota error precedence over an earlier non-fatal failure', async () => {
        const {OcrFatalJobError} = await import('@ocr-core/recognizeOcrPages');
        const encoder = new TextEncoder();
        const repeatedWords = Array.from({length: 20}, (_, index) => ({
            text: 'feftum',
            box: [10 + index * 18, 10, 26 + index * 18, 40] as const,
        }));
        const baseHocr = encoder.encode(
            tesseractHocr(400, 120, [
                {
                    lines: [
                        {
                            box: [10, 10, 380, 40],
                            words: repeatedWords,
                        },
                    ],
                },
            ]),
        );
        const longSWords = repeatedWords
            .map((word) => {
                const [x0, y0, , y1] = word.box;
                return (
                    `<span class='ocrx_word' title='bbox ${x0} ${y0} ${x0 + 16} ${y1}'>` +
                    `<span class='ocrx_cinfo' title='x_bboxes ${x0} ${y0} ${x0 + 3} ${y1}; x_conf 95'>ſ</span>` +
                    `<span class='ocrx_cinfo' title='x_bboxes ${x0 + 3} ${y0} ${x0 + 6} ${y1}; x_conf 95'>e</span>` +
                    `<span class='ocrx_cinfo' title='x_bboxes ${x0 + 6} ${y0} ${x0 + 9} ${y1}; x_conf 95'>ſ</span>` +
                    `<span class='ocrx_cinfo' title='x_bboxes ${x0 + 9} ${y0} ${x0 + 12} ${y1}; x_conf 95'>t</span>` +
                    `<span class='ocrx_cinfo' title='x_bboxes ${x0 + 12} ${y0} ${x0 + 14} ${y1}; x_conf 95'>u</span>` +
                    `<span class='ocrx_cinfo' title='x_bboxes ${x0 + 14} ${y0} ${x0 + 16} ${y1}; x_conf 95'>m</span>` +
                    `</span>`
                );
            })
            .join('');
        const longSHocr = encoder.encode(
            `<?xml version="1.0" encoding="UTF-8"?><html><body><div class='ocr_page' title='bbox 0 0 400 120'>` +
                `<span class='ocr_line' id='line_1' title="bbox 10 10 380 40; x_size 30">${longSWords}</span></div></body></html>`,
        );
        const dictionaryStarted = Promise.withResolvers<void>();
        const dictionaryGate = Promise.withResolvers<void>();
        let dictionarySettled = false;
        const accepted: number[] = [];

        const job = recognizeOcrPages({
            pages: [{pageNumber: 1, languages: ['lat']}],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({image: 1, width: 400, height: 120}),
            runEngine: async (request) => ({
                passes: [{stderr: '', outputs: [request.passes[0]!.models.includes('ita_old') ? longSHocr : baseHocr]}],
            }),
            prepareEarlyPrintModels: async (codes) => {
                if (codes[0] === 'fra') {
                    throw new Error('transient network failure');
                }
                if (codes[0] === 'lat_dictionary') {
                    dictionaryStarted.resolve();
                    await dictionaryGate.promise;
                    dictionarySettled = true;
                    throw new OcrFatalJobError('storage full', {code: 'OCR_STORAGE_QUOTA_EXCEEDED'});
                }
            },
            readModel: async () => new Uint8Array([1]),
            acceptPage: async (page) => {
                accepted.push(page.pageNumber);
            },
        });

        await dictionaryStarted.promise;
        for (let tick = 0; tick < 5; tick += 1) {
            await Promise.resolve();
        }
        expect(dictionarySettled).toBe(false);
        expect(accepted).toEqual([]);

        dictionaryGate.resolve();
        await expect(job).rejects.toThrow('storage full');
        expect(dictionarySettled).toBe(true);
        expect(accepted).toEqual([]);
    });
});
