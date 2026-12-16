import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createCanvas, GlobalFonts } from '@napi-rs/canvas';
import { describe, expect, it } from 'vitest';
import type { TOcrLanguageCode, TOcrLanguageScript } from '@contracts/ocrLanguages';
import {
    readHocrPages,
    type IHocrPage,
    type IHocrParagraph,
    type IHocrTextWord,
    type THocrTextDirection,
    type THocrTextLine,
} from '@ocr-core/hocrReading';
import {
    canReadEarlyPrintForSelection,
    combinePassLexicons,
    fuseMultilingualHocrPages,
    planMultilingualScriptPasses,
    type IMultilingualHocrPass,
} from '@ocr-core/multilingualFusion';
import { ocrPageLayerText } from '@ocr-core/ocrPageLayer';
import { resolveSmallTextUpsampleDpi } from '@ocr-core/ocrRenderDpi';
import { openTraineddataLexicon } from '@ocr-core/readTraineddataWordList';
import { recognizeOcrPages, type IOcrRecognizedPage } from '@ocr-core/recognizeOcrPages';
import { createTesseractEngine, type ITesseractEngine, type TTesseractModuleFactory } from '@ocr-core/tesseractEngine';
import { createTesseractPassPlan } from '@ocr-core/tesseractRecipe';

describe('planMultilingualScriptPasses', () => {
    it('makes the first language Primary and reads each script in its own pass, Primary first', () => {
        expect(planMultilingualScriptPasses(['eng', 'heb'])).toEqual({
            primaryLanguage: 'eng',
            primaryDirection: 'ltr',
            passes: [
                { script: 'latin', languages: ['eng'], models: ['eng'] },
                { script: 'hebrew', languages: ['heb'], models: ['heb'] },
            ],
        });
        expect(planMultilingualScriptPasses(['heb', 'eng'])).toEqual({
            primaryLanguage: 'heb',
            primaryDirection: 'rtl',
            passes: [
                { script: 'hebrew', languages: ['heb'], models: ['heb'] },
                { script: 'latin', languages: ['eng'], models: ['eng'] },
            ],
        });
    });

    it('reads the languages of one script together, in selection order', () => {
        expect(planMultilingualScriptPasses(['fra', 'heb', 'eng']).passes).toEqual([
            { script: 'latin', languages: ['fra', 'eng'], models: ['fra', 'eng'] },
            { script: 'hebrew', languages: ['heb'], models: ['heb'] },
        ]);
        expect(planMultilingualScriptPasses(['ara', 'eng', 'fra']).passes.map((pass) => pass.languages)).toEqual([['ara'], ['eng', 'fra']]);
    });

    it('leaves out a language an earlier model of its script already loads', () => {
        // Modern Greek's model loads Ancient Greek as a sub-language.
        expect(planMultilingualScriptPasses(['ell', 'grc']).passes).toEqual([
            { script: 'greek', languages: ['ell'], models: ['ell', 'grc'] },
        ]);
        // Ancient Greek first does not load Modern Greek, so both stay, Primary first.
        expect(planMultilingualScriptPasses(['grc', 'ell']).passes).toEqual([
            { script: 'greek', languages: ['grc', 'ell'], models: ['grc', 'ell'] },
        ]);
        // Serbian keeps its Latin recognizer out of the run and mounts nothing beside its own model.
        expect(planMultilingualScriptPasses(['srp', 'rus']).passes).toEqual([
            { script: 'cyrillic', languages: ['srp', 'rus'], models: ['srp', 'rus'] },
        ]);
        expect(planMultilingualScriptPasses(['eng', 'eng', 'heb']).passes.map((pass) => pass.languages)).toEqual([['eng'], ['heb']]);
    });
});

describe('canReadEarlyPrintForSelection', () => {
    it('reads early print only for an all-Latin selection', () => {
        expect(canReadEarlyPrintForSelection(['eng'])).toBe(true);
        expect(canReadEarlyPrintForSelection(['lat', 'ita', 'fra'])).toBe(true);
        expect(canReadEarlyPrintForSelection(['eng', 'heb'])).toBe(false);
        expect(canReadEarlyPrintForSelection(['lat', 'grc'])).toBe(false);
        expect(canReadEarlyPrintForSelection(['ell'])).toBe(false);
        expect(canReadEarlyPrintForSelection([])).toBe(false);
    });
});

/** A word as a pass read it: text, left and right edge, and confidence. */
type TWordSpec = [text: string, left: number, right: number, confidence?: number, lang?: string];

const LINE_HEIGHT = 40;

interface ILineOptions {
    direction?: THocrTextDirection;
    lang?: string;
    /** The baseline's slope; it starts 8 pixels above the line's bottom. */
    slope?: number;
}

function hocrLine(top: number, words: readonly TWordSpec[], { direction = 'ltr', lang, slope = 0 }: ILineOptions = {}): THocrTextLine {
    const textWords = words.map(([text, left, right, confidence = 95, wordLang = lang]): IHocrTextWord => ({
        text,
        box: [left, top, right, top + LINE_HEIGHT],
        confidence,
        direction,
        ...(wordLang === undefined ? {} : { lang: wordLang }),
    }));
    let left = Infinity;
    let right = -Infinity;
    for (const word of textWords) {
        left = Math.min(left, word.box[0]);
        right = Math.max(right, word.box[2]);
    }
    return {
        kind: 'line',
        box: [left, top, right, top + LINE_HEIGHT],
        baseline: { slope, intercept: -8 },
        direction,
        ...(lang === undefined ? {} : { lang }),
        words: textWords,
    };
}

function hocrParagraph(lines: THocrTextLine[]): IHocrParagraph {
    let box: [number, number, number, number] = [Infinity, Infinity, -Infinity, -Infinity];
    for (const line of lines) {
        box = [Math.min(box[0], line.box[0]), Math.min(box[1], line.box[1]), Math.max(box[2], line.box[2]), Math.max(box[3], line.box[3])];
    }
    const [first] = lines;
    return { box, direction: first!.direction, ...(first!.lang === undefined ? {} : { lang: first!.lang }), lines };
}

/** A page of blocks, each block a list of paragraphs. */
function hocrPage(...blocks: IHocrParagraph[][]): IHocrPage {
    return {
        box: [0, 0, 1700, 1000],
        width: 1700,
        height: 1000,
        blocks: blocks.map((paragraphs) => {
            let box: [number, number, number, number] = [Infinity, Infinity, -Infinity, -Infinity];
            for (const paragraph of paragraphs) {
                box = [
                    Math.min(box[0], paragraph.box[0]),
                    Math.min(box[1], paragraph.box[1]),
                    Math.max(box[2], paragraph.box[2]),
                    Math.max(box[3], paragraph.box[3]),
                ];
            }
            return { box, paragraphs };
        }),
    };
}

const LANGUAGE_SCRIPTS: Readonly<Partial<Record<TOcrLanguageCode, TOcrLanguageScript>>> = {
    eng: 'latin',
    deu: 'latin',
    lat: 'latin',
    rus: 'cyrillic',
    ell: 'greek',
    grc: 'greek',
    heb: 'hebrew',
    ara: 'arabic',
    syr: 'syriac',
};

function hocrPass(language: TOcrLanguageCode, ...pages: IHocrPage[]): IMultilingualHocrPass {
    return { script: LANGUAGE_SCRIPTS[language]!, languages: [language], pages };
}

function lines(pages: readonly IHocrPage[]) {
    return pages.flatMap((page) => page.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines)));
}

function lineTexts(pages: readonly IHocrPage[]) {
    return lines(pages).map((line) => line.words.map((word) => word.text).join(' '));
}

function blockLineTexts(pages: readonly IHocrPage[]) {
    return pages.flatMap((page) =>
        page.blocks.map((block) =>
            block.paragraphs.flatMap((paragraph) => paragraph.lines.map((line) => line.words.map((word) => word.text).join(' '))),
        ),
    );
}

function words(pages: readonly IHocrPage[]) {
    return lines(pages).flatMap((line) => line.words);
}

const rtl = { direction: 'rtl', lang: 'heb' } as const;
const eng = { lang: 'eng' } as const;

describe('fuseMultilingualHocrPages', () => {
    it.each(['syr', 'eng'] as const)('keeps a Syriac line in reading order around Latin apparatus with %s Primary', (primary) => {
        const syr = { direction: 'rtl', lang: 'syr' } as const;
        const body: TWordSpec[] = [
            // The native reading stretched across the separate capital.
            ['ܟܬܒܐ', 740, 900, 92],
            ['ܡܠܦܢܐ', 620, 715, 90],
            ['ܩܐܡ', 500, 570, 74],
            ['ܒܫܘܩܐ', 380, 480, 86],
            ['ܚܿܙܐ', 300, 360, 34],
            ['ܡܪܝ', 40, 100, 89],
        ];
        const latin: TWordSpec[] = [
            ['ow', 40, 100, 19],
            ['(42)', 130, 200, 91],
            ['J', 300, 360, 42],
            // A losing Latin lookalike beside a stronger one does not make a phrase.
            ['bl', 380, 480, 76],
            ['plo', 500, 570, 85],
            ['woo', 740, 840, 12],
            ['B', 870, 900, 93],
        ];
        const readings = [
            hocrPass('syr', hocrPage([hocrParagraph([hocrLine(100, body, syr)])])),
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, latin, eng)])])),
        ];
        const fused = fuseMultilingualHocrPages(primary === 'syr' ? readings : readings.reverse());
        expect(lineTexts(fused)).toEqual(['B ܟܬܒܐ ܡܠܦܢܐ ܩܐܡ ܒܫܘܩܐ ܚܿܙܐ (42) ܡܪܝ']);
        expect(lines(fused)[0]).toMatchObject(syr);
        expect(
            words(fused)
                .slice(0, 2)
                .map((word) => word.box),
        ).toEqual([
            [870, 100, 900, 140],
            [740, 100, 840, 140],
        ]);
    });

    it.each([
        [88, 85],
        [80, 85],
        [85, 80],
    ])('preserves an inline Latin phrase (%i/%i) and a standalone heading in a Syriac edition', (see, also) => {
        const syr = { direction: 'rtl', lang: 'syr' } as const;
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(20, [['Notes', 400, 500]], eng),
                        hocrLine(
                            100,
                            [
                                ['wll', 30, 150, 30],
                                ['see', 310, 380, see],
                                ['also', 390, 480, also],
                                ['ow', 750, 850, 19],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'syr',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ܐܬܘܬܐ', 750, 850],
                                ['ܡܠܦܢܐ', 600, 720],
                                ['ܟܬܒܐ', 500, 580],
                                ['ܕܐ', 390, 480, 54],
                                ['ܣܐ', 310, 380, 42],
                                ['ܝܘܚܢܢ', 175, 290],
                                ['ܬܠܡܝܕܐ', 30, 150],
                            ],
                            syr,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(fused)).toEqual(['Notes', 'ܐܬܘܬܐ ܡܠܦܢܐ ܟܬܒܐ see also ܝܘܚܢܢ ܬܠܡܝܕܐ']);
    });

    // All passes see the same line and column, even when their word boxes do not overlap.
    function passOnSameLine(language: TOcrLanguageCode, wordSpecs: readonly TWordSpec[], options?: ILineOptions) {
        const line = { ...hocrLine(100, wordSpecs, options), box: [0, 100, 170, 140] as const };
        return hocrPass(language, hocrPage([hocrParagraph([line])]));
    }

    it('drops wrong-pass Hebrew even inside a winning English span', () => {
        const fused = fuseMultilingualHocrPages([
            passOnSameLine(
                'eng',
                [
                    ['Latin', 0, 95],
                    ['זבל', 20, 45],
                ],
                eng,
            ),
            passOnSameLine('heb', [['שלום', 105, 155]], rtl),
        ]);

        expect(lines(fused).map((line) => line.words.map(({ text, direction }) => [text, direction]))).toEqual([
            [
                ['Latin', 'ltr'],
                ['שלום', 'rtl'],
            ],
        ]);
    });

    it('uses the following English run for a leading number on a Hebrew Primary line', () => {
        const fused = fuseMultilingualHocrPages([
            passOnSameLine(
                'heb',
                [
                    ['שלום', 120, 150],
                    ['17', 15, 30],
                ],
                rtl,
            ),
            passOnSameLine(
                'eng',
                [
                    ['77', 15, 30],
                    ['Latin', 60, 105],
                ],
                eng,
            ),
        ]);

        expect(lines(fused).map((line) => line.words.map(({ text, direction, lang }) => [text, direction, lang]))).toEqual([
            [
                ['שלום', 'rtl', 'heb'],
                ['77', 'ltr', 'eng'],
                ['Latin', 'ltr', 'eng'],
            ],
        ]);
    });

    it('discards an English-only number without reordering the surrounding Hebrew words', () => {
        const fused = fuseMultilingualHocrPages([
            passOnSameLine(
                'heb',
                [
                    ['שלום', 20, 55],
                    ['עולם', 110, 150],
                ],
                rtl,
            ),
            passOnSameLine('eng', [['17', 75, 90]], eng),
        ]);

        expect(lineTexts(fused)).toEqual(['שלום עולם']);
    });

    it('keeps a dropped edge sliver out when it contains both a letter and a number', () => {
        const fused = fuseMultilingualHocrPages([
            passOnSameLine(
                'eng',
                [
                    ['X', 0, 20, 40],
                    ['17', 0, 20, 40],
                ],
                eng,
            ),
            passOnSameLine('heb', [['שלום', 14, 60]], rtl),
        ]);

        expect(lineTexts(fused)).toEqual(['שלום']);
    });

    it('chooses one reading across a span connected by overlapping word boxes', () => {
        const fused = fuseMultilingualHocrPages([
            passOnSameLine('heb', [['ה', 75, 90, 50]], rtl),
            passOnSameLine('eng', [['AA', 0, 45]], eng),
            passOnSameLine('ell', [['δ', 15, 90]], { lang: 'ell' }),
        ]);

        expect(lineTexts(fused)).toEqual(['AA']);
    });

    it('labels a preceding number from the shorter Greek word when two words start at the same edge', () => {
        const greek = passOnSameLine(
            'ell',
            [
                ['17', 5, 20],
                ['λόγος', 35, 125],
                ['θεός', 35, 75, 95, 'grc'],
            ],
            { lang: 'ell' },
        );
        const fused = fuseMultilingualHocrPages([{ ...greek, languages: ['ell', 'grc'] }, passOnSameLine('eng', [['17', 5, 20]], eng)]);

        expect(words(fused).map(({ text, lang }) => [text, lang])).toEqual([
            ['17', 'grc'],
            ['λόγος', 'ell'],
            ['θεός', 'grc'],
        ]);
    });

    it('keeps a secondary number on a line where no pass supplied owned letters', () => {
        const fused = fuseMultilingualHocrPages([
            passOnSameLine('heb', [['Latin', 20, 50]], rtl),
            passOnSameLine('eng', [['17', 65, 85]], eng),
        ]);

        expect(lineTexts(fused)).toEqual(['17']);
    });

    it('keeps a Hebrew number when the nearer English run has no reading of it', () => {
        const fused = fuseMultilingualHocrPages([
            passOnSameLine(
                'heb',
                [
                    ['שלום', 10, 45],
                    ['17', 85, 100],
                ],
                rtl,
            ),
            passOnSameLine('eng', [['Latin', 105, 150]], eng),
        ]);

        expect(words(fused).map(({ text, lang }) => [text, lang])).toEqual([
            ['Latin', 'eng'],
            ['שלום', 'heb'],
            ['17', 'heb'],
        ]);
    });

    it('reads a Hebrew word inline in an English Primary line from the Hebrew pass', () => {
        // The engine's own readings of "The word שלום means peace" (tests below render it).
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            87,
                            [
                                ['The', 81, 177, 96],
                                ['word', 195, 334, 92],
                                ['D1>W', 367, 481, 30],
                                ['means', 513, 685, 96],
                                ['peace', 703, 852, 95],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'heb',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            87,
                            [
                                ['8', 703, 852, 79],
                                ['פתהסחת', 513, 685, 16],
                                ['שלום', 367, 481, 91],
                                ['0עסטו', 195, 334, 13],
                                ['מ"', 81, 177, 28],
                            ],
                            rtl,
                        ),
                    ]),
                ]),
            ),
        ]);

        expect(lineTexts(fused)).toEqual(['The word שלום means peace']);
        expect(words(fused).map((word) => [word.text, word.direction, word.lang])).toEqual([
            ['The', 'ltr', 'eng'],
            ['word', 'ltr', 'eng'],
            ['שלום', 'rtl', 'heb'],
            ['means', 'ltr', 'eng'],
            ['peace', 'ltr', 'eng'],
        ]);
        const paragraph = fused[0]!.blocks[0]!.paragraphs[0]!;
        expect([paragraph.direction, paragraph.lang]).toEqual(['ltr', 'eng']);
    });

    it('orders a Hebrew Primary line right to left, each English run in its own order', () => {
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'heb',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            87,
                            [
                                ['שלום', 1503, 1618, 90],
                                ['סופסוי', 1282, 1471, 12],
                                ['תמק', 1162, 1265, 4],
                                ['עולם', 1029, 1130, 92],
                            ],
                            rtl,
                        ),
                        hocrLine(
                            203,
                            [
                                ['58', 1578, 1617, 66],
                                ['עברית', 1284, 1419, 88],
                                ['2024', 1132, 1253, 88],
                                ['18%', 1014, 1113, 0],
                            ],
                            rtl,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            87,
                            [
                                ['02y', 1029, 1130, 0],
                                ['PDF', 1162, 1265, 95],
                                ['Viewer', 1282, 1471, 93],
                                ['015W', 1503, 1618, 10],
                            ],
                            eng,
                        ),
                        hocrLine(
                            203,
                            [
                                ['text', 1014, 1113, 96],
                                ['2024', 1132, 1253, 92],
                                ['n>1ay', 1284, 1419, 0],
                                ['This', 1451, 1560, 83],
                                ['is', 1578, 1617, 83],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
        ]);

        // Right to left: "This is" on the right, then the Hebrew word, then "text 2024" on the left.
        expect(lineTexts(fused)).toEqual(['שלום PDF Viewer עולם', 'This is עברית text 2024']);
        const paragraph = fused[0]!.blocks[0]!.paragraphs[0]!;
        expect([paragraph.direction, paragraph.lang]).toEqual(['rtl', 'heb']);
        expect(lines(fused).map((line) => line.direction)).toEqual(['rtl', 'rtl']);
        // The year sits in the English run, so it reads as the English pass read it.
        expect(words(fused).find((word) => word.text === '2024')).toMatchObject({ direction: 'ltr', lang: 'eng', confidence: 92 });
    });

    it('puts a right-to-left Primary page’s missed column where its reading order goes', () => {
        const fused = fuseMultilingualHocrPages([
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['שלום', 1100, 1500]], rtl)])])),
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['Hello', 80, 300]], eng)])])),
        ]);
        // Right to left, the right column comes first.
        expect(blockLineTexts(fused)).toEqual([['שלום'], ['Hello']]);
        expect(fused[0]!.blocks[1]!.paragraphs[0]).toMatchObject({ direction: 'ltr', lang: 'eng' });

        const ltrFused = fuseMultilingualHocrPages([
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['Hello', 1100, 1500]], eng)])])),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['שלום', 80, 300]], rtl)])])),
        ]);
        expect(blockLineTexts(ltrFused)).toEqual([['שלום'], ['Hello']]);
    });

    it('places a column Primary missed in its own block and keeps the columns apart', () => {
        // English Primary reads the left column and misses the Hebrew right column, which
        // Russian misreads first and Hebrew reads; Greek reads the line English garbles.
        const leftColumn = (top: number, spec: TWordSpec[]) => hocrLine(top, spec, eng);
        const rightColumn = (top: number, spec: TWordSpec[], options: ILineOptions) => hocrLine(top, spec, options);
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        leftColumn(100, [
                            ['First', 80, 200],
                            ['line', 220, 320],
                        ]),
                        leftColumn(200, [
                            ['Second', 80, 240],
                            ['line', 260, 360],
                        ]),
                        leftColumn(300, [
                            ['Aoyos', 80, 230, 9],
                            ['eotiv', 250, 380, 20],
                        ]),
                    ]),
                ]),
            ),
            hocrPass(
                'rus',
                hocrPage(
                    [
                        hocrParagraph([
                            hocrLine(
                                100,
                                [
                                    ['Пирст', 80, 200, 30],
                                    ['лине', 220, 320, 25],
                                ],
                                { lang: 'rus' },
                            ),
                        ]),
                    ],
                    [
                        hocrParagraph([
                            rightColumn(100, [['шшшш', 1100, 1500, 10]], { lang: 'rus' }),
                            rightColumn(200, [['ццц', 1200, 1500, 12]], { lang: 'rus' }),
                        ]),
                    ],
                ),
            ),
            hocrPass(
                'grc',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            300,
                            [
                                ['λόγος', 80, 230, 93],
                                ['ἐστίν', 250, 380, 90],
                            ],
                            { lang: 'grc' },
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'heb',
                hocrPage(
                    [
                        hocrParagraph([
                            hocrLine(
                                100,
                                [
                                    ['116', 220, 320, 72],
                                    ['1181', 80, 200, 38],
                                ],
                                rtl,
                            ),
                        ]),
                    ],
                    [
                        hocrParagraph([
                            rightColumn(
                                100,
                                [
                                    ['שורה', 1400, 1500, 96],
                                    ['ראשונה', 1250, 1380, 93],
                                    ['בעברית', 1100, 1230, 92],
                                ],
                                rtl,
                            ),
                            rightColumn(
                                200,
                                [
                                    ['שורה', 1400, 1500, 96],
                                    ['שנייה', 1200, 1380, 89],
                                ],
                                rtl,
                            ),
                        ]),
                    ],
                ),
            ),
        ]);

        expect(blockLineTexts(fused)).toEqual([
            ['First line', 'Second line', 'λόγος ἐστίν'],
            ['שורה ראשונה בעברית', 'שורה שנייה'],
        ]);
        for (const line of lines(fused)) {
            // No line reaches across the gutter.
            expect(line.box[2] < 800 || line.box[0] > 800).toBe(true);
        }
        const hebrewColumn = fused[0]!.blocks[1]!;
        expect(hebrewColumn.box).toEqual([1100, 100, 1500, 240]);
        expect([hebrewColumn.paragraphs[0]!.direction, hebrewColumn.paragraphs[0]!.lang]).toEqual(['rtl', 'heb']);
        expect(hebrewColumn.paragraphs[0]!.lines.map((line) => [line.direction, line.lang])).toEqual([
            ['rtl', 'heb'],
            ['rtl', 'heb'],
        ]);
        expect(words(fused).find((word) => word.text === 'λόγος')).toMatchObject({ direction: 'ltr', lang: 'grc' });
    });

    it('drops letters a pass wrote in a script another selected pass owns, on matched and unmatched lines', () => {
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Open', 100, 200],
                                ['W1', 300, 400, 5],
                                ['file', 600, 700],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'heb',
                hocrPage(
                    [
                        hocrParagraph([
                            // Matched: a stray Latin "Il" beside a Hebrew word, where English read nothing.
                            hocrLine(
                                100,
                                [
                                    ['Il', 500, 560, 80],
                                    ['שלום', 300, 400, 91],
                                ],
                                rtl,
                            ),
                        ]),
                    ],
                    [
                        hocrParagraph([
                            // Unmatched: a line Primary never read.
                            hocrLine(
                                400,
                                [
                                    ['שלום', 900, 1000, 90],
                                    ['ABC', 700, 850, 88],
                                    ['עולם', 550, 650, 90],
                                ],
                                rtl,
                            ),
                            // Unmatched, Latin and its digits only: nothing of it is Hebrew's to keep.
                            hocrLine(
                                500,
                                [
                                    ['116', 900, 1000, 72],
                                    ['Ill', 700, 850, 60],
                                ],
                                rtl,
                            ),
                        ]),
                    ],
                ),
            ),
        ]);
        expect(lineTexts(fused)).toEqual(['Open שלום file', 'שלום עולם']);
        expect(lines(fused)[1]!.box).toEqual([550, 400, 1000, 440]);
        expect(words(fused).some((word) => /\p{Script=Latin}/u.test(word.text) && word.lang === 'heb')).toBe(false);
    });

    it('drops Latin an Arabic pass writes when English is selected, and keeps it when no pass owns Latin', () => {
        const arabicLine = hocrLine(
            100,
            [
                ['مرحبا', 1300, 1500, 90],
                ['x', 1200, 1250, 70],
                ['PDF', 1000, 1150, 85],
            ],
            { direction: 'rtl', lang: 'ara' },
        );
        const withEnglish = fuseMultilingualHocrPages([
            hocrPass('ara', hocrPage([hocrParagraph([arabicLine])])),
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['PDF', 1000, 1150, 95]], eng)])])),
        ]);
        expect(lineTexts(withEnglish)).toEqual(['مرحبا PDF']);
        expect(words(withEnglish).find((word) => word.text === 'PDF')).toMatchObject({ lang: 'eng', confidence: 95 });

        const withHebrew = fuseMultilingualHocrPages([
            hocrPass('ara', hocrPage([hocrParagraph([arabicLine])])),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(300, [['שלום', 1300, 1500]], rtl)])])),
        ]);
        expect(lineTexts(withHebrew)).toEqual(['مرحبا x PDF', 'שלום']);
    });

    it('decides a wide misread and the several words read under it together', () => {
        const hebrewWords: TWordSpec[] = [
            ['שורה', 500, 700, 92],
            ['ראשונה', 300, 450, 90],
            ['כאן', 100, 250, 91],
        ];
        // A wide English garble over three clean Hebrew words.
        const overHebrew = fuseMultilingualHocrPages([
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['IIlIIlIlIl', 100, 700, 15]], eng)])])),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, hebrewWords, rtl)])])),
        ]);
        expect(lineTexts(overHebrew)).toEqual(['שורה ראשונה כאן']);

        // And a wide Hebrew garble over three clean English words.
        const overEnglish = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['one', 100, 250],
                                ['two', 300, 450],
                                ['three', 500, 700],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['סססססססס', 120, 690, 10]], rtl)])])),
        ]);
        expect(lineTexts(overEnglish)).toEqual(['one two three']);
        expect(words(overEnglish)).toHaveLength(3);
    });

    it('splits a token mixing two owned scripts and keeps each part once', () => {
        const fused = fuseMultilingualHocrPages([
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['שלוםPDF', 100, 450, 80]], rtl)])])),
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['PDF', 100, 230, 95]], eng)])])),
        ]);
        expect(lineTexts(fused)).toEqual(['שלום PDF']);
        // The Hebrew run is the token's first four of seven letters, read from the right.
        expect(words(fused).map((word) => [word.text, word.box[0], word.box[2], word.lang])).toEqual([
            ['שלום', 250, 450, 'heb'],
            ['PDF', 100, 230, 'eng'],
        ]);

        // A token's letters in a script no selected pass reads stay with it.
        const unselected = fuseMultilingualHocrPages([
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['Ωmega,', 100, 300]], eng)])])),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['מגה', 100, 300, 20]], rtl)])])),
        ]);
        expect(lineTexts(unselected)).toEqual(['Ωmega,']);
    });

    it('keeps a low-confidence Syriac word beside other Syriac words when the Latin pass has only weak lookalikes', () => {
        const syr = hocrPass(
            'syr',
            hocrPage([
                hocrParagraph([
                    hocrLine(
                        100,
                        [
                            ['ܠܘܐܬ', 720, 815, 24],
                            ['ܩܬܘܠܝܘܐ', 510, 680, 62],
                            ['ܐܝܘܐܠܠܢܝܣ.', 295, 465, 49],
                            ['ܘܐܬܟܠܫܘ', 80, 230, 30],
                        ],
                        { direction: 'rtl', lang: 'syr' },
                    ),
                ]),
            ]),
        );
        const lat = hocrPass(
            'lat',
            hocrPage([
                hocrParagraph([
                    hocrLine(
                        100,
                        [
                            ['aalo', 80, 230, 27],
                            ['mal', 295, 465, 48],
                            ['bal', 510, 680, 46],
                            ['Zi', 720, 815, 60],
                        ],
                        { lang: 'lat' },
                    ),
                ]),
            ]),
        );
        for (const order of [
            [syr, lat],
            [lat, syr],
        ]) {
            expect(lineTexts(fuseMultilingualHocrPages(order))).toEqual(['ܠܘܐܬ ܩܬܘܠܝܘܐ ܐܝܘܐܠܠܢܝܣ. ܘܐܬܟܠܫܘ']);
        }
    });

    it('keeps a confident isolated folio over the other script’s partial reading in either pass order', () => {
        const syr = hocrPass('syr', hocrPage([hocrParagraph([hocrLine(50, [['3', 100, 170, 7]], { direction: 'rtl', lang: 'syr' })])]));
        const lat = hocrPass('lat', hocrPage([hocrParagraph([hocrLine(50, [['301', 100, 170, 88]], { lang: 'lat' })])]));
        expect(lineTexts(fuseMultilingualHocrPages([syr, lat]))).toEqual(['301']);
        expect(lineTexts(fuseMultilingualHocrPages([lat, syr]))).toEqual(['301']);
    });

    it('keeps words below an overlapping running title at the start of the Latin column', () => {
        const syr = { direction: 'rtl', lang: 'syr' } as const;
        const primary = hocrPass(
            'syr',
            hocrPage(
                [hocrParagraph([hocrLine(20, [['ܐܗܠܐ', 490, 980, 0]], syr)])],
                [hocrParagraph([hocrLine(20, [['4', 1550, 1630, 22]], syr), hocrLine(220, [['ܐ', 900, 1630, 0]], syr)])],
            ),
        );
        const latin = hocrPass(
            'lat',
            hocrPage([
                hocrParagraph([
                    hocrLine(
                        150,
                        [
                            ['git', 900, 960, 95],
                            ['sex', 980, 1080, 96],
                        ],
                        { lang: 'lat' },
                    ),
                ]),
            ]),
        );
        expect(lineTexts(fuseMultilingualHocrPages([primary, latin]))).toContain('git sex');
    });

    it('gives digits and punctuation to the run they sit in, and to Primary on a line without letters', () => {
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'ara',
                hocrPage([
                    hocrParagraph([
                        // The engine's Arabic reading of "is on page 12" beside Arabic text: it lost the 1.
                        hocrLine(
                            313,
                            [
                                ['من', 1566, 1617, 96],
                                ['النص', 1450, 1546, 90],
                                ['2', 365, 420, 94],
                                ['8866', 222, 344, 60],
                                ['011', 141, 204, 56],
                                ['15', 81, 121, 93],
                            ],
                            { direction: 'rtl', lang: 'ara' },
                        ),
                        hocrLine(
                            400,
                            [
                                ['يوم', 1500, 1600, 92],
                                ['12.03.2024', 1300, 1480, 80],
                                ['—', 1250, 1280, 90],
                            ],
                            { direction: 'rtl', lang: 'ara' },
                        ),
                        hocrLine(900, [['17', 800, 840, 70]], { direction: 'rtl', lang: 'ara' }),
                    ]),
                ]),
            ),
            hocrPass(
                'eng',
                hocrPage(
                    [
                        hocrParagraph([
                            hocrLine(
                                313,
                                [
                                    ['is', 81, 121, 96],
                                    ['on', 141, 204, 96],
                                    ['page', 222, 344, 96],
                                    ['12', 365, 420, 96],
                                    ['sed', 1450, 1546, 14],
                                    ['oye', 1566, 1617, 41],
                                ],
                                eng,
                            ),
                            hocrLine(
                                400,
                                [
                                    ['Monday', 1000, 1200, 95],
                                    ['12.03.2024', 1300, 1480, 95],
                                ],
                                eng,
                            ),
                            hocrLine(900, [['17', 800, 840, 95]], eng),
                        ]),
                    ],
                    // A line only English read, digits and dashes alone.
                    [
                        hocrParagraph([
                            hocrLine(
                                950,
                                [
                                    ['—', 700, 730],
                                    ['42', 750, 800],
                                    ['—', 820, 850],
                                ],
                                eng,
                            ),
                        ]),
                    ],
                ),
            ),
        ]);

        expect(lineTexts(fused)).toEqual(['من النص is on page 12', 'يوم 12.03.2024 — Monday', '17', '— 42 —']);
        const fusedWords = words(fused);
        expect(fusedWords.find((word) => word.text === '12')).toMatchObject({ direction: 'ltr', lang: 'eng' });
        // The date is the Arabic pass's, nearer its Arabic neighbour; it reads in that neighbour's direction.
        expect(fusedWords.find((word) => word.text === '12.03.2024')).toMatchObject({ direction: 'rtl', lang: 'ara', confidence: 80 });
        expect(fusedWords.find((word) => word.text === '17')).toMatchObject({ lang: 'ara', confidence: 70 });
        expect(
            lines(fused)
                .at(-1)!
                .words.map((word) => word.lang),
        ).toEqual(['eng', 'eng', 'eng']);
    });

    it('returns a page only one pass read as that pass read it', () => {
        const english = hocrPage([hocrParagraph([hocrLine(100, [['Hello', 100, 300]], eng)])]);
        const hebrew = hocrPage([hocrParagraph([hocrLine(100, [['שלום', 100, 300]], rtl)])]);
        const empty = hocrPage();

        expect(fuseMultilingualHocrPages([])).toEqual([]);
        expect(fuseMultilingualHocrPages([hocrPass('eng', english)])[0]).toBe(english);
        expect(fuseMultilingualHocrPages([hocrPass('eng', english), hocrPass('heb', empty)])[0]).toBe(english);
        expect(fuseMultilingualHocrPages([hocrPass('eng', english), hocrPass('heb')])[0]).toBe(english);
        expect(fuseMultilingualHocrPages([hocrPass('eng', empty), hocrPass('heb', hebrew)])[0]).toBe(hebrew);
        expect(fuseMultilingualHocrPages([hocrPass('eng', empty), hocrPass('heb', empty)])[0]).toBe(empty);
        // Pages pair by position; a pass with fewer pages leaves the rest to the others.
        expect(lineTexts(fuseMultilingualHocrPages([hocrPass('eng', english), hocrPass('heb', empty, hebrew)]))).toEqual(['Hello', 'שלום']);

        // Alone on its page, a pass still loses letters another selected pass owns.
        const marked = hocrPage([
            hocrParagraph([
                hocrLine(
                    100,
                    [
                        ['שלום', 300, 400],
                        ['ABC', 100, 250],
                    ],
                    rtl,
                ),
            ]),
        ]);
        expect(lineTexts(fuseMultilingualHocrPages([hocrPass('heb', marked), hocrPass('eng', empty)]))).toEqual(['שלום']);
    });

    it('rebuilds boxes around the kept words and keeps the baseline on the same pixels', () => {
        const sloped = hocrLine(
            100,
            [
                ['IlI', 100, 300, 10],
                ['Hello', 400, 600],
            ],
            { ...eng, slope: 0.01 },
        );
        const fused = fuseMultilingualHocrPages([
            hocrPass('eng', hocrPage([hocrParagraph([sloped])])),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['שלום', 120, 280, 90]], rtl)])])),
        ]);
        const [line] = lines(fused);
        expect(line!.box).toEqual([120, 100, 600, 140]);
        // From x = 100 the baseline starts 8 pixels above the box's bottom and climbs 0.01 per pixel;
        // the box now starts at 120, where it is 7.8 pixels above.
        expect(line!.baseline!.slope).toBe(0.01);
        expect(line!.baseline!.intercept).toBeCloseTo(-7.8, 10);
        expect(fused[0]!.blocks[0]!.box).toEqual([120, 100, 600, 140]);
    });

    it('keeps a word that touches another pass’s word by a pixel', () => {
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Alpha', 100, 201, 90],
                                ['IlI', 200, 300, 10],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['שלום', 200, 300, 95]], rtl)])])),
        ]);
        expect(lineTexts(fused)).toEqual(['Alpha שלום']);
    });

    it('splits a row Primary missed at the gutter between Primary’s columns', () => {
        const primary = hocrPass(
            'eng',
            hocrPage(
                [hocrParagraph([hocrLine(100, [['Left', 80, 300]], eng)])],
                [hocrParagraph([hocrLine(100, [['Right', 600, 1000]], eng)])],
            ),
        );
        const split = fuseMultilingualHocrPages([
            primary,
            hocrPass(
                'heb',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            200,
                            [
                                ['עולם', 700, 900],
                                ['שלום', 100, 250],
                            ],
                            rtl,
                        ),
                    ]),
                ]),
            ),
        ]);
        // Each column's continuation follows its column.
        expect(blockLineTexts(split)).toEqual([['Left'], ['שלום'], ['Right'], ['עולם']]);
        for (const block of split[0]!.blocks) {
            expect(block.box[2] < 450 || block.box[0] > 450).toBe(true);
        }

        // One box across the gutter is a misread of both columns' rows, not a word of either.
        const bridged = fuseMultilingualHocrPages([
            primary,
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(200, [['שלוםעולם', 100, 900]], rtl)])])),
        ]);
        expect(blockLineTexts(bridged)).toEqual([['Left'], ['Right']]);
    });

    it('keeps a token both passes read whole, and sizes its parts by their spacing letters', () => {
        const exact = fuseMultilingualHocrPages([
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['β-decay', 100, 240, 90]], eng)])])),
            hocrPass('grc', hocrPage([hocrParagraph([hocrLine(100, [['β-decay', 100, 240, 92]], { lang: 'grc' })])])),
        ]);
        expect(words(exact).map((word) => [word.text, word.box[0], word.box[2]])).toEqual([['β-decay', 100, 240]]);

        // Decomposed ἄ: the two combining marks take no width, so the Greek part is 2 of 7 letters wide.
        const decomposed = 'α\u0313\u0301-decay';
        const marked = fuseMultilingualHocrPages([
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['decay', 130, 240, 90]], eng)])])),
            hocrPass('grc', hocrPage([hocrParagraph([hocrLine(100, [[decomposed, 100, 240, 95]], { lang: 'grc' })])])),
        ]);
        expect(lineTexts(marked)).toEqual([decomposed]);
        expect(words(marked)[0]!.box).toEqual([100, 100, 240, 140]);
    });

    it('decides the spans of a rotated line along its writing direction', () => {
        // Rotated 90°: the line reads bottom to top in one page column, x 100 to 140.
        const rotated = (angle: number, spec: [text: string, top: number, bottom: number, confidence: number][], label: ILineOptions) => {
            const lineWords = spec.map(([text, top, bottom, confidence]): IHocrTextWord => ({
                text,
                box: [100, top, 140, bottom],
                confidence,
                direction: label.direction ?? 'ltr',
                ...(label.lang === undefined ? {} : { lang: label.lang }),
            }));
            const line: THocrTextLine = {
                kind: 'line',
                box: [100, 100, 140, 700],
                textAngle: angle,
                direction: label.direction ?? 'ltr',
                ...(label.lang === undefined ? {} : { lang: label.lang }),
                words: lineWords,
            };
            return hocrPage([hocrParagraph([line])]);
        };
        const read = (angle: number) =>
            fuseMultilingualHocrPages([
                hocrPass(
                    'eng',
                    rotated(
                        angle,
                        angle === 90
                            ? [
                                  ['below', 500, 700, 95],
                                  ['IlI', 300, 450, 10],
                                  ['above', 100, 250, 95],
                              ]
                            : [
                                  ['above', 100, 250, 95],
                                  ['IlI', 300, 450, 10],
                                  ['below', 500, 700, 95],
                              ],
                        eng,
                    ),
                ),
                hocrPass(
                    'heb',
                    rotated(
                        angle,
                        [
                            ['ססס', 100, 250, 10],
                            ['שלום', 300, 450, 92],
                            ['ססס', 500, 700, 10],
                        ],
                        rtl,
                    ),
                ),
            ]);
        expect(lineTexts(read(90))).toEqual(['below שלום above']);
        expect(lineTexts(read(270))).toEqual(['above שלום below']);
        expect(lines(read(90))[0]!.box).toEqual([100, 100, 140, 700]);
    });

    it('splits and places unmatched secondary rows across column gutters on 90° and 270° rotated layouts', () => {
        const rotatedLine = (
            angle: 90 | 270,
            left: number,
            right: number,
            spec: [text: string, top: number, bottom: number, confidence?: number][],
            label: ILineOptions,
        ): THocrTextLine => {
            const lineWords = spec.map(([text, top, bottom, confidence = 95]): IHocrTextWord => ({
                text,
                box: [left, top, right, bottom],
                confidence,
                direction: label.direction ?? 'ltr',
                ...(label.lang === undefined ? {} : { lang: label.lang }),
            }));
            const top = Math.min(...spec.map(([, y0]) => y0));
            const bottom = Math.max(...spec.map(([, , y1]) => y1));
            return {
                kind: 'line',
                box: [left, top, right, bottom],
                textAngle: angle,
                direction: label.direction ?? 'ltr',
                ...(label.lang === undefined ? {} : { lang: label.lang }),
                words: lineWords,
            };
        };

        // 90° CCW (text reads bottom-to-top along -y, lines progress left-to-right along +x):
        // logical left column is physical bottom (y: 600..900), logical right column is physical top (y: 100..400).
        const primary90 = hocrPass(
            'eng',
            hocrPage(
                [hocrParagraph([rotatedLine(90, 100, 140, [['Left', 600, 900]], eng)])],
                [hocrParagraph([rotatedLine(90, 100, 140, [['Right', 100, 400]], eng)])],
            ),
        );
        const split90 = fuseMultilingualHocrPages([
            primary90,
            hocrPass(
                'heb',
                hocrPage([
                    hocrParagraph([
                        rotatedLine(
                            90,
                            200,
                            240,
                            [
                                ['עולם', 150, 350],
                                ['שלום', 650, 850],
                            ],
                            rtl,
                        ),
                        rotatedLine(
                            90,
                            260,
                            300,
                            [
                                ['רביעי', 150, 350],
                                ['שני', 650, 850],
                            ],
                            rtl,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(blockLineTexts(split90)).toEqual([['Left'], ['שלום', 'שני'], ['Right'], ['עולם', 'רביעי']]);
        for (const block of split90[0]!.blocks) {
            expect(block.box[3] < 500 || block.box[1] > 500).toBe(true);
        }
        const bridged90 = fuseMultilingualHocrPages([
            primary90,
            hocrPass('heb', hocrPage([hocrParagraph([rotatedLine(90, 200, 240, [['שלוםעולם', 150, 850]], rtl)])])),
        ]);
        expect(blockLineTexts(bridged90)).toEqual([['Left'], ['Right']]);

        // 90° CCW with RTL Primary: logical right column (physical top) comes before logical left column (physical bottom).
        const split90Rtl = fuseMultilingualHocrPages([
            hocrPass(
                'heb',
                hocrPage(
                    [hocrParagraph([rotatedLine(90, 100, 140, [['ימין', 100, 400]], rtl)])],
                    [hocrParagraph([rotatedLine(90, 100, 140, [['שמאל', 600, 900]], rtl)])],
                ),
            ),
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        rotatedLine(
                            90,
                            200,
                            240,
                            [
                                ['Left', 650, 850],
                                ['Right', 150, 350],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(blockLineTexts(split90Rtl)).toEqual([['ימין'], ['Right'], ['שמאל'], ['Left']]);

        // 270° CW (text reads top-to-bottom along +y, lines progress right-to-left along -x):
        // logical left column is physical top (y: 100..400), logical right column is physical bottom (y: 600..900).
        const primary270 = hocrPass(
            'eng',
            hocrPage(
                [hocrParagraph([rotatedLine(270, 860, 900, [['Left', 100, 400]], eng)])],
                [hocrParagraph([rotatedLine(270, 860, 900, [['Right', 600, 900]], eng)])],
            ),
        );
        const split270 = fuseMultilingualHocrPages([
            primary270,
            hocrPass(
                'heb',
                hocrPage([
                    hocrParagraph([
                        rotatedLine(
                            270,
                            760,
                            800,
                            [
                                ['עולם', 650, 850],
                                ['שלום', 150, 350],
                            ],
                            rtl,
                        ),
                        rotatedLine(
                            270,
                            700,
                            740,
                            [
                                ['רביעי', 650, 850],
                                ['שני', 150, 350],
                            ],
                            rtl,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(blockLineTexts(split270)).toEqual([['Left'], ['שלום', 'שני'], ['Right'], ['עולם', 'רביעי']]);
        for (const block of split270[0]!.blocks) {
            expect(block.box[3] < 500 || block.box[1] > 500).toBe(true);
        }
        const bridged270 = fuseMultilingualHocrPages([
            primary270,
            hocrPass('heb', hocrPage([hocrParagraph([rotatedLine(270, 760, 800, [['שלוםעולם', 150, 850]], rtl)])])),
        ]);
        expect(blockLineTexts(bridged270)).toEqual([['Left'], ['Right']]);
    });

    it('reads only letters as script evidence and keeps the labels of a script no pass owns', () => {
        // Arabic-Indic digits are digits: the English run's own 12 stays.
        const digits = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['page', 100, 200, 95],
                                ['12', 220, 270, 96],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'ara',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['١٣', 220, 270, 97],
                                ['صفحة', 100, 200, 20],
                            ],
                            { direction: 'rtl', lang: 'ara' },
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(digits)).toEqual(['page 12']);
        expect(words(digits)[1]).toMatchObject({ confidence: 96, lang: 'eng' });

        // Hebrew punctuation and a standalone Hebrew point are not Hebrew letters.
        const marks = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ["it's", 100, 200, 90],
                                ['ink', 300, 360, 90],
                                ['don\u05F3t', 400, 500, 90],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'heb',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['\u05B4', 300, 360, 95],
                                ['\u05F3', 150, 160, 95],
                            ],
                            rtl,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(marks)).toEqual(["it's ink don\u05F3t"]);

        // Latin on an Arabic and Hebrew page belongs to no selected pass: it keeps its own labels.
        const latin = (text: string, left: number, right: number): IHocrTextWord => ({
            text,
            box: [left, 100, right, 140],
            confidence: 90,
            direction: 'ltr',
        });
        const arabicLine = hocrLine(100, [['كتاب', 1300, 1500, 92]], { direction: 'rtl', lang: 'ara' });
        arabicLine.words.push(latin('al-Kitāb', 1000, 1250), latin('e.g.', 850, 950));
        const unselected = fuseMultilingualHocrPages([
            hocrPass('ara', hocrPage([hocrParagraph([arabicLine])])),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(300, [['שלום', 1300, 1500]], rtl)])])),
        ]);
        expect(lineTexts(unselected)).toEqual(['كتاب al-Kitāb e.g.', 'שלום']);
        expect(words(unselected).find((word) => word.text === 'al-Kitāb')).toEqual(latin('al-Kitāb', 1000, 1250));
        expect(words(unselected).find((word) => word.text === 'e.g.')).toEqual(latin('e.g.', 850, 950));
    });

    it('keeps a word label any model of its pass reads', () => {
        // Modern Greek's model loads Ancient Greek, and Tesseract labels the words it reads with it.
        const greekLine = hocrLine(
            300,
            [
                ['Καὶ', 100, 200],
                ['ὁ', 220, 250],
                ['λόγος', 270, 420],
                ['σὰρξ', 440, 560],
                ['ἐγένετο.', 580, 800],
            ],
            { lang: 'grc' },
        );
        const fused = fuseMultilingualHocrPages([
            hocrPass('eng', hocrPage([hocrParagraph([hocrLine(100, [['Gospel', 100, 300]], eng)])])),
            { script: 'greek', languages: ['ell'], pages: [hocrPage([hocrParagraph([greekLine])])] },
        ]);
        expect(lineTexts(fused)).toEqual(['Gospel', 'Καὶ ὁ λόγος σὰρξ ἐγένετο.']);
        expect(lines(fused)[1]!.words.map((word) => word.lang)).toEqual(['grc', 'grc', 'grc', 'grc', 'grc']);
        expect(fused[0]!.blocks[1]!.paragraphs[0]).toMatchObject({ direction: 'ltr', lang: 'grc' });
    });

    it('resolves flanked single-glyph cross-script homoglyphs to the surrounding script even against higher local confidence', () => {
        const rus = { lang: 'rus', direction: 'ltr' } as const;
        const ell = { lang: 'ell', direction: 'ltr' } as const;

        // Case 1: Line-initial Greek `Η` (as in `Η ελληνική γραμμή`) where Cyrillic `Н` scores higher locally.
        const lineStartFused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['H', 10, 40, 82],
                                ['eAAnvikn', 50, 220, 35],
                                ['ypauun', 230, 380, 30],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'rus',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Н', 10, 40, 95],
                                ['еллиники', 50, 220, 45],
                                ['грамми', 230, 380, 40],
                            ],
                            rus,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'ell',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Η', 10, 40, 88],
                                ['ελληνική', 50, 220, 96],
                                ['γραμμή', 230, 380, 96],
                            ],
                            ell,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(lineStartFused)).toEqual(['Η ελληνική γραμμή']);
        expect(words(lineStartFused)[0]!.text).toBe('\u0397'); // Greek capital Eta, not Cyrillic En (\u041D)
        expect(words(lineStartFused)[0]!.lang).toBe('ell');

        // Case 2: Mid-line Greek `Η` flanked by Greek on both sides, beating higher-confidence Cyrillic `Н`.
        const flankedFused = fuseMultilingualHocrPages([
            hocrPass(
                'rus',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['апо', 10, 80, 40],
                                ['Н', 90, 120, 96],
                                ['Эллада', 130, 260, 40],
                            ],
                            rus,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'ell',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['από', 10, 80, 95],
                                ['Η', 90, 120, 89],
                                ['Ελλάδα', 130, 260, 95],
                            ],
                            ell,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(flankedFused)).toEqual(['από Η Ελλάδα']);
        expect(words(flankedFused)[1]!.text).toBe('\u0397');
        expect(words(flankedFused)[1]!.lang).toBe('ell');
    });

    it('never overwrites genuine inline script switches or non-homoglyph single letters', () => {
        const rus = { lang: 'rus', direction: 'ltr' } as const;
        const ell = { lang: 'ell', direction: 'ltr' } as const;

        // Multi-letter English `Alpha` and Russian `дом` inside a Greek line must stay in their own scripts.
        const inlineWordsFused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ano', 10, 80, 35],
                                ['Alpha', 90, 190, 96],
                                ['xou', 200, 280, 30],
                                ['EAAa6a', 290, 420, 30],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'rus',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['апо', 10, 80, 35],
                                ['Аlрhа', 90, 190, 40],
                                ['дом', 200, 280, 96],
                                ['Эллада', 290, 420, 35],
                            ],
                            rus,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'ell',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['από', 10, 80, 95],
                                ['Αλφα', 90, 190, 60],
                                ['δομ', 200, 280, 55],
                                ['Ελλάδα', 290, 420, 95],
                            ],
                            ell,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(inlineWordsFused)).toEqual(['από Alpha дом Ελλάδα']);
        expect(words(inlineWordsFused).map((word) => word.lang)).toEqual(['ell', 'eng', 'rus', 'ell']);

        // Standalone non-homoglyph single letters: Hebrew `ו` and Greek `Ω` inside an English line stay intact.
        const nonHomoglyphFused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['See', 10, 70, 96],
                                ['O', 80, 110, 60],
                                ['and', 120, 180, 96],
                                ['I', 190, 210, 60],
                                ['here', 220, 300, 96],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'ell',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Σεε', 10, 70, 35],
                                ['Ω', 80, 110, 95],
                                ['ανδ', 120, 180, 35],
                                ['ηερε', 220, 300, 35],
                            ],
                            ell,
                        ),
                    ]),
                ]),
            ),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['ו', 190, 210, 95]], rtl)])])),
        ]);
        expect(lineTexts(nonHomoglyphFused)).toEqual(['See Ω and ו here']);
        expect(words(nonHomoglyphFused).map((word) => word.lang)).toEqual(['eng', 'ell', 'eng', 'heb', 'eng']);
    });

    it('reads Cyrillic a Latin reader spells in lookalike letters as Cyrillic, against its higher confidence', () => {
        const rus = { lang: 'rus' } as const;
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'rus',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Разумеется', 10, 200, 93],
                                ['не', 210, 250, 90],
                                ['все', 260, 320, 92],
                                ['грамматические', 330, 450, 94],
                            ],
                            rus,
                        ),
                        hocrLine(
                            160,
                            [
                                ['щука', 10, 100, 95],
                                ['вольт', 110, 220, 73],
                                ['актёр', 230, 340, 94],
                            ],
                            rus,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Pa3yMeeTCA', 10, 200, 41],
                                ['He', 210, 250, 96],
                                ['BCE', 260, 320, 95],
                                ['rpaMMaTH4ecKHe', 330, 450, 38],
                            ],
                            eng,
                        ),
                        hocrLine(
                            160,
                            [
                                ['LllyKa', 10, 100, 35],
                                // Л as JI and Ь as B, the Latin reader's spelling of вольт.
                                ['BOJIBT', 110, 220, 81],
                                ['aKTep', 230, 340, 52],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(fused)).toEqual(['Разумеется не все грамматические', 'щука вольт актёр']);
        expect(new Set(words(fused).map((word) => word.lang))).toEqual(new Set(['rus']));
    });

    it('keeps the lookalike reading that alone is a word in its dictionary, whatever its line', () => {
        const rus = { lang: 'rus' } as const;
        const russianLine = (withLexicons: boolean) =>
            fuseMultilingualHocrPages([
                {
                    ...hocrPass(
                        'rus',
                        hocrPage([
                            hocrParagraph([
                                hocrLine(
                                    100,
                                    [
                                        ['Слово', 10, 120, 95],
                                        ['ТЕХТ', 130, 230, 90],
                                        ['значит', 240, 380, 95],
                                    ],
                                    rus,
                                ),
                            ]),
                        ]),
                    ),
                    ...(withLexicons ? { lexicon: new Set(['слово', 'значит']) } : {}),
                },
                {
                    ...hocrPass(
                        'eng',
                        hocrPage([
                            hocrParagraph([
                                hocrLine(
                                    100,
                                    [
                                        ['Cnobo', 10, 120, 40],
                                        ['TEXT', 130, 230, 88],
                                        ['3HauHT', 240, 380, 35],
                                    ],
                                    eng,
                                ),
                            ]),
                        ]),
                    ),
                    ...(withLexicons ? { lexicon: new Set(['text']) } : {}),
                },
            ]);
        // Without dictionaries the Russian around it decides; with them, only `text` is a word.
        expect(lineTexts(russianLine(false))).toEqual(['Слово ТЕХТ значит']);
        expect(lineTexts(russianLine(true))).toEqual(['Слово TEXT значит']);
        expect(words(russianLine(true)).map((word) => word.lang)).toEqual(['rus', 'eng', 'rus']);

        const englishLine = fuseMultilingualHocrPages([
            {
                ...hocrPass(
                    'eng',
                    hocrPage([
                        hocrParagraph([
                            hocrLine(
                                100,
                                [
                                    ['Cook', 10, 100, 96],
                                    ['a', 110, 130, 95],
                                    ['copok', 140, 250, 90],
                                    ['and', 260, 330, 96],
                                ],
                                eng,
                            ),
                        ]),
                    ]),
                ),
                lexicon: new Set(['cook', 'a', 'and']),
            },
            {
                ...hocrPass(
                    'rus',
                    hocrPage([
                        hocrParagraph([
                            hocrLine(
                                100,
                                [
                                    ['Соок', 10, 100, 60],
                                    ['а', 110, 130, 90],
                                    ['сорок', 140, 250, 85],
                                    ['апд', 260, 330, 40],
                                ],
                                rus,
                            ),
                        ]),
                    ]),
                ),
                lexicon: new Set(['сорок', 'а']),
            },
        ]);
        expect(lineTexts(englishLine)).toEqual(['Cook a сорок and']);
        expect(words(englishLine).map((word) => word.lang)).toEqual(['eng', 'eng', 'rus', 'eng']);
    });

    it('reads a line of lookalike words in the script that dominates the page, and by confidence on a page none dominates', () => {
        const rus = { lang: 'rus' } as const;
        const lookalikeLine = (top: number, script: 'rus' | 'eng') =>
            script === 'rus'
                ? hocrLine(
                      top,
                      [
                          ['на', 10, 60, 90],
                          ['том', 70, 150, 91],
                      ],
                      rus,
                  )
                : hocrLine(
                      top,
                      [
                          ['Ha', 10, 60, 95],
                          ['TOM', 70, 150, 96],
                      ],
                      eng,
                  );
        const russianProse: [string, string][] = [
            ['Чтобы', 'Y4To6bI'],
            ['облегчить', '06JIer4uTb'],
            ['поиск', 'n0uck'],
            ['слова', 'cJI0Ba'],
            ['словаре', 'cJI0Bape'],
            ['принят', 'npuH9T'],
            ['обычный', '06bI4HbIu'],
            ['порядок', 'nop9g0K'],
            ['следования', 'cJIegoBaHu9'],
            ['инверсионный', 'uHBepcu0HHbIu'],
        ];
        const proseLine = (top: number, script: 'rus' | 'eng') =>
            hocrLine(
                top,
                russianProse.map(([russian, latin], index): TWordSpec => [
                    script === 'rus' ? russian : latin,
                    10 + index * 150,
                    140 + index * 150,
                    script === 'rus' ? 95 : 30,
                ]),
                script === 'rus' ? rus : eng,
            );
        const page = (withProse: boolean) =>
            fuseMultilingualHocrPages(
                (['rus', 'eng'] as const).map((script) =>
                    hocrPass(
                        script,
                        hocrPage([hocrParagraph([...(withProse ? [proseLine(100, script)] : []), lookalikeLine(160, script)])]),
                    ),
                ),
            );
        expect(lineTexts(page(true)).at(-1)).toBe('на том');
        expect(lineTexts(page(false))).toEqual(['Ha TOM']);

        // Greek neighbours say nothing between Latin and Cyrillic readings, so the page decides.
        const greekNeighbours = fuseMultilingualHocrPages([
            hocrPass('rus', hocrPage([hocrParagraph([proseLine(100, 'rus'), hocrLine(160, [['на', 200, 250, 90]], rus)])])),
            hocrPass('eng', hocrPage([hocrParagraph([proseLine(100, 'eng'), hocrLine(160, [['Ha', 200, 250, 95]], eng)])])),
            hocrPass(
                'ell',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            160,
                            [
                                ['λόγος', 10, 190, 96],
                                ['λέξη', 260, 400, 96],
                            ],
                            { lang: 'ell' },
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(greekNeighbours).at(-1)).toBe('λόγος на λέξη');
    });

    it('keeps a Roman numeral Latin inside a Cyrillic line', () => {
        const rus = { lang: 'rus' } as const;
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'rus',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Начало', 10, 150, 95],
                                ['ХХ', 160, 210, 90],
                                ['века', 220, 320, 95],
                            ],
                            rus,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Hayano', 10, 150, 30],
                                ['XX', 160, 210, 85],
                                ['BeKa', 220, 320, 60],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(fused)).toEqual(['Начало XX века']);
        expect(words(fused).map((word) => word.lang)).toEqual(['rus', 'eng', 'rus']);

        // `см.` would be CM, a numeral with C and M; it stays Cyrillic among Cyrillic words.
        const abbreviation = fuseMultilingualHocrPages([
            hocrPass(
                'rus',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Начало', 10, 150, 95],
                                ['СМ.', 160, 230, 88],
                                ['выше', 240, 340, 95],
                            ],
                            rus,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Hayano', 10, 150, 30],
                                ['CM.', 160, 230, 93],
                                ['Bbiwe', 240, 340, 40],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(abbreviation)).toEqual(['Начало СМ. выше']);
    });

    it('drops stray neutral tokens and uncontested low-confidence edge slivers from a non-winning pass', () => {
        const syr = { direction: 'rtl', lang: 'syr' } as const;
        const deu = { lang: 'deu' } as const;
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'deu',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['Tod', 423, 491, 96],
                                ['des', 508, 563, 93],
                                ['Perozes', 580, 712, 92],
                                ['werden’,', 730, 850, 0],
                                ['Die', 870, 930, 96],
                            ],
                            deu,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'syr',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ܘܙ', 870, 930, 20],
                                [',5', 730, 760, 42],
                                ['ܙܗܘܘܟܐ', 760, 850, 0],
                                ['7', 715, 725, 40],
                                ['ܘܐܘ', 580, 712, 0],
                                ['ܘ', 560, 569, 48],
                                ['ܧ4', 508, 563, 0],
                                ['163', 423, 491, 65],
                            ],
                            syr,
                        ),
                    ]),
                ]),
            ),
        ]);

        // Neutral `,5` must not inflate `ܙܗܘܘܟܐ` over `werden’,`, stray `7` between German words
        // must be dropped, and the low-confidence 9px sliver `ܘ` overlapping `des` must be dropped.
        expect(lineTexts(fused)).toEqual(['Tod des Perozes werden’, Die']);
    });

    it('suppresses isolated low-confidence cross-script intrusions and keeps RTL line direction intact', () => {
        const syr = { direction: 'rtl', lang: 'syr' } as const;
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['SATAN', 206, 319, 18],
                                ['AN', 347, 395, 18],
                                ['laa', 418, 555, 38],
                                ['KRAi=1', 575, 754, 0],
                                ['La', 778, 844, 61],
                                ['uh', 850, 898, 46],
                                ['Kor', 916, 1033, 51],
                                ['a1', 1050, 1126, 0],
                                ['Kaalsma', 1147, 1304, 0],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'syr',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ܘܡܠܦܢܐ', 1147, 1304, 91],
                                ['ܕܒ̈ܢܝ', 1050, 1126, 82],
                                ['ܐܢܫܐ', 916, 1033, 93],
                                ['ܗܢܘ', 850, 898, 42],
                                ['ܘܢ', 779, 841, 94],
                                ['ܕܒܪܓܬܐ', 575, 753, 64],
                                ['ܡܩܿܒܠܝܢ', 418, 560, 90],
                                ['ܠܗ', 347, 395, 95],
                                ['ܠܫܪܪ̈ܐ', 206, 319, 64],
                            ],
                            syr,
                        ),
                    ]),
                ]),
            ),
        ]);

        // Weak-pass `uh[46]` must not steal `ܗܢܘ[42]` or flip the pure Syriac line to LTR.
        expect(lineTexts(fused)).toEqual(['ܘܡܠܦܢܐ ܕܒ̈ܢܝ ܐܢܫܐ ܗܢܘ ܘܢ ܕܒܪܓܬܐ ܡܩܿܒܠܝܢ ܠܗ ܠܫܪܪ̈ܐ']);
        expect(lines(fused)[0]!.direction).toBe('rtl');
    });

    it('drops uncontested low-confidence weak-pass noise on lines with a strong pass in either direction', () => {
        const syr = { direction: 'rtl', lang: 'syr' } as const;
        const lat = { direction: 'ltr', lang: 'lat' } as const;

        // Latin Primary emits an uncontested c=20 noise speck `o` in the middle of a pure Syriac line.
        const syriacLine = fuseMultilingualHocrPages([
            hocrPass(
                'lat',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['foo', 100, 200, 15],
                                ['o', 260, 300, 20],
                                ['bar', 340, 480, 12],
                            ],
                            lat,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'syr',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ܕܐܠܗܐ', 340, 480, 88],
                                ['ܣܢܝܩ', 100, 200, 90],
                            ],
                            syr,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(syriacLine)).toEqual(['ܕܐܠܗܐ ܣܢܝܩ']);
        expect(lines(syriacLine)[0]).toMatchObject({ direction: 'rtl', lang: 'syr' });

        // Symmetric case: Syriac Primary emits an uncontested c=2 speck `ܬ` on a strong Latin line.
        const latinLine = fuseMultilingualHocrPages([
            hocrPass(
                'syr',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ܬ', 600, 625, 2],
                                ['ܢܢܢ', 260, 420, 10],
                                ['ܣܢ', 100, 220, 8],
                            ],
                            syr,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'lat',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['manus', 100, 220, 95],
                                ['dextera', 260, 420, 92],
                            ],
                            lat,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(latinLine)).toEqual(['manus dextera']);
        expect(lines(latinLine)[0]).toMatchObject({ direction: 'ltr', lang: 'lat' });
    });

    it('keeps RTL reading order when Primary only retains a weak fragment or tiny opposite-direction marker on a strong Syriac line', () => {
        const syr = { direction: 'rtl', lang: 'syr' } as const;
        const lat = { direction: 'ltr', lang: 'lat' } as const;

        // Weak Primary token `uo[60]` (no >=75 Primary word) on a strong Syriac line must not reverse the line to LTR.
        const weakAnchor = fuseMultilingualHocrPages([
            hocrPass(
                'lat',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['msh', 100, 240, 10],
                                ['ala', 260, 340, 10],
                                ['uo', 360, 420, 60],
                                ['mtl', 440, 560, 12],
                            ],
                            lat,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'syr',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ܡܛܠ', 440, 560, 88],
                                ['ܦܬܐ', 360, 420, 15],
                                ['ܐܠܐ', 260, 340, 82],
                                ['ܡܫܝܚܐ', 100, 240, 91],
                            ],
                            syr,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(weakAnchor)).toEqual(['ܡܛܠ uo ܐܠܐ ܡܫܝܚܐ']);
        expect(lines(weakAnchor)[0]).toMatchObject({ direction: 'rtl', lang: 'syr' });

        // A single high-confidence 1-letter Latin footnote marker `a[92]` on a long Syriac line also keeps RTL direction.
        const footnoteMarker = fuseMultilingualHocrPages([
            hocrPass(
                'lat',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['msh', 100, 240, 10],
                                ['a', 260, 285, 92],
                                ['mtl', 310, 460, 12],
                            ],
                            lat,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'syr',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['ܡܬܝܐܒܢܘܬܐ', 310, 460, 90],
                                ['ܡܫܝܚܐ', 100, 240, 91],
                            ],
                            syr,
                        ),
                    ]),
                ]),
            ),
        ]);
        expect(lineTexts(footnoteMarker)).toEqual(['ܡܬܝܐܒܢܘܬܐ a ܡܫܝܚܐ']);
        expect(lines(footnoteMarker)[0]).toMatchObject({ direction: 'rtl', lang: 'syr' });
    });

    it('preserves unselected-script letters read only by a non-flanking pass between flanking words', () => {
        const heb = { direction: 'rtl', lang: 'heb' } as const;
        const ara = { direction: 'rtl', lang: 'ara' } as const;
        const fused = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['See', 20, 80, 95],
                                ['here', 180, 250, 95],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['Ω', 110, 140, 92]], heb)])])),
        ]);

        expect(lineTexts(fused)).toEqual(['See Ω here']);

        // When competing non-flanking passes read punctuation (eng) vs an unselected-script letter (heb)
        // between Arabic words, the fallback must choose the pass that read the letter.
        const competing = fuseMultilingualHocrPages([
            hocrPass(
                'eng',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['x', 20, 80, 10],
                                ['.', 110, 140, 80],
                                ['y', 180, 250, 10],
                            ],
                            eng,
                        ),
                    ]),
                ]),
            ),
            hocrPass(
                'ara',
                hocrPage([
                    hocrParagraph([
                        hocrLine(
                            100,
                            [
                                ['كتاب', 180, 250, 95],
                                ['جديد', 20, 80, 95],
                            ],
                            ara,
                        ),
                    ]),
                ]),
            ),
            hocrPass('heb', hocrPage([hocrParagraph([hocrLine(100, [['Ω', 110, 140, 92]], heb)])])),
        ]);

        expect(lineTexts(competing)).toEqual(['كتاب Ω جديد']);
    });
});

describe('recognizeOcrPages multi-script streaming and fusion wiring', () => {
    const encoder = new TextEncoder();

    function encodeHocrLine(
        pageWords: Array<{ text: string; left: number; right: number; conf?: number; lang?: string; dir?: 'ltr' | 'rtl' }>,
        { dir = 'ltr', lang }: { dir?: 'ltr' | 'rtl'; lang?: string } = {},
    ) {
        const spans = pageWords
            .map((word, index) => {
                const attrs = [
                    `class='ocrx_word'`,
                    `id='word_1_${index + 1}'`,
                    `title='bbox ${word.left} 20 ${word.right} 60; x_wconf ${word.conf ?? 95}'`,
                    ...(word.lang ? [`lang='${word.lang}'`] : []),
                    ...(word.dir ? [`dir='${word.dir}'`] : []),
                ].join(' ');
                return `<span ${attrs}>${word.text}</span>`;
            })
            .join(' ');
        const langAttr = lang ? ` lang='${lang}'` : '';
        return encoder.encode(
            `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 800 100'><div class='ocr_carea' title='bbox 10 20 780 60'><p class='ocr_par' dir='${dir}'${langAttr} title='bbox 10 20 780 60'><span class='ocr_line' id='line_1_1' title='bbox 10 20 780 60'>${spans}</span></p></div></div></body></html>`,
        );
    }

    it.each([true, false])(
        'uses only aligned, stronger Syriac words and keeps the native page when reread succeeds=%s',
        async (succeeds) => {
            const reading = (reduced: boolean) => {
                const scale = reduced ? 0.8 : 1;
                const tokens = [
                    ['ܟܬܒܐ', 600, 94],
                    ['ܡܠܦܢܐ', 480, 93],
                    ['ܐܠܗܐ', 350, 87],
                    [reduced ? 'ܡܪ̈ܝ' : 'ܡܪ', 240, reduced ? 91 : 52],
                    [reduced ? 'ܒܝܬܐ' : 'ܗܘ', reduced ? 60 : 100, reduced ? 95 : 48],
                ] as const;
                const rows = [20, 100].map((y, i) => {
                    const spans = tokens.map(
                        ([text, x, confidence], j) =>
                            `<span class='ocrx_word' id='word_${i}_${j}' title='bbox ${x * scale} ${y * scale} ${(x + 80) * scale} ${(y + 40) * scale}; x_wconf ${confidence}'>${text}</span>`,
                    );
                    return `<span class='ocr_line' id='line_${i}' title='bbox 0 ${y * scale} ${800 * scale} ${(y + 40) * scale}'>${spans.join(' ')}</span>`;
                });
                const box = `bbox 0 0 ${800 * scale} ${160 * scale}`;
                return encoder.encode(
                    `<div class='ocr_page' title='${box}'><div class='ocr_carea' title='${box}'><p class='ocr_par' dir='rtl' lang='syr' title='${box}'>${rows.join('')}</p></div></div>`,
                );
            };
            const accepted: string[] = [];
            const rereads: number[] = [];
            await recognizeOcrPages({
                pages: [
                    { pageNumber: 1, languages: ['syr', 'eng'] },
                    { pageNumber: 2, languages: ['syr'] },
                    { pageNumber: 3, languages: ['syr', 'ara'] },
                ],
                extractionDpi: 300,
                sourceDpiByPage: new Map(),
                options: {},
                lanes: 1,
                signal: new AbortController().signal,
                renderPage: async (pageNumber) => ({ image: pageNumber, width: 800, height: 160 }),
                runEngine: async ({ image, passes }) => {
                    const pass = passes[0]!;
                    if (pass.runtime.reducedRaster) {
                        rereads.push(image);
                        if (!succeeds) {
                            throw new Error('Optional reread unavailable');
                        }
                    }
                    return {
                        passes: [
                            {
                                stderr: '',
                                outputs: [
                                    pass.languages[0] === 'syr'
                                        ? reading(Boolean(pass.runtime.reducedRaster))
                                        : encoder.encode('<div class="ocr_page" title="bbox 0 0 800 160"></div>'),
                                ],
                            },
                        ],
                    };
                },
                prepareEarlyPrintModels: async () => {},
                readModel: async () => new Uint8Array(),
                acceptPage: async ({ layer }) => {
                    accepted.push(ocrPageLayerText(layer).trim().replace(/\s+/gu, ' '));
                },
            });
            const native = 'ܟܬܒܐ ܡܠܦܢܐ ܐܠܗܐ ܡܪ ܗܘ';
            const corrected = 'ܟܬܒܐ ܡܠܦܢܐ ܐܠܗܐ ܡܪ̈ܝ ܗܘ';
            expect(rereads).toEqual([1]);
            expect(accepted).toEqual([succeeds ? corrected : native, native, native].map((line) => `${line} ${line}`));
        },
    );

    it.each([
        { warm: 'ell', firstPageText: 'ἄλφα', nextOrder: ['ell', 'eng', 'ara'] },
        { warm: 'ara', firstPageText: 'سلام', nextOrder: ['ara', 'ell', 'eng'] },
    ])('starts with warm $warm and preserves all three scripts in the accepted layer', async ({ warm, firstPageText, nextOrder }) => {
        const readings = new Map([
            ['eng', encodeHocrLine([{ text: 'LAT', left: 20, right: 80 }], { lang: 'eng' })],
            ['ell', encodeHocrLine([{ text: 'ἄλφα', left: 120, right: 190 }], { lang: 'ell' })],
            ['ara', encodeHocrLine([{ text: 'سلام', left: 240, right: 310 }], { dir: 'rtl', lang: 'ara' })],
        ]);
        const engineCalls: Array<[number, string]> = [];
        const accepted: Array<[number, string]> = [];

        const result = await recognizeOcrPages({
            pages: [
                { pageNumber: 1, languages: [warm] },
                { pageNumber: 2, languages: ['eng', 'ell', 'ara'] },
            ],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: pageNumber, width: 800, height: 100 }),
            runEngine: async ({ image, passes }) => ({
                passes: passes.map(({ languages: [language] }) => {
                    engineCalls.push([image, language!]);
                    return { stderr: '', outputs: [readings.get(language!)!] };
                }),
            }),
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async ({ pageNumber, layer }) => {
                accepted.push([pageNumber, ocrPageLayerText(layer)]);
            },
        });

        expect(result.acceptedPages).toEqual([1, 2]);
        expect(accepted).toEqual([
            [1, firstPageText],
            [2, 'LAT ἄλφα سلام'],
        ]);
        expect(engineCalls).toEqual([[1, warm], ...nextOrder.map((language) => [2, language])]);
    });

    it('streams multi-script pages in warm-engine ping-pong order after restorePage, calling acceptPage immediately once per page', async () => {
        const totalPages = 9; // 2 restored (2, 5), 7 un-restored (1, 3, 4, 6, 7, 8, 9)
        const restoredNumbers = new Set([2, 5]);
        const renderedPages: number[] = [];
        const releasedPages: number[] = [];
        const engineCalls: Array<{ pageNumber: number; languages: string[]; initKey: string }> = [];
        const accepted: IOcrRecognizedPage[] = [];
        const doneEvents: Array<{ pageNumber: number; processed: number }> = [];

        const restoredLayer: IOcrRecognizedPage['layer'] = {
            rasterWidthPx: 800,
            rasterHeightPx: 100,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [10, 20, 120, 60],
                            direction: 'ltr',
                            words: [{ text: 'Restored', bbox: [10, 20, 120, 60], direction: 'ltr', spaceAfter: false }],
                        },
                    ],
                },
            ],
        };

        const result = await recognizeOcrPages<{ pageNumber: number }>({
            pages: Array.from({ length: totalPages }, (_, index) => ({
                pageNumber: index + 1,
                languages: ['eng', 'heb'],
            })),
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            restorePage: async (pageNumber) =>
                restoredNumbers.has(pageNumber) ? { pageNumber, layer: restoredLayer, diagnostics: [] } : null,
            renderPage: async (pageNumber) => {
                renderedPages.push(pageNumber);
                return { image: { pageNumber }, width: 800, height: 100 };
            },
            releaseRaster: (pageNumber) => {
                releasedPages.push(pageNumber);
            },
            runEngine: async (request) => {
                const pass = request.passes[0]!;
                engineCalls.push({
                    pageNumber: request.image.pageNumber,
                    languages: [...pass.languages],
                    initKey: pass.initKey,
                });
                const bytes =
                    pass.languages[0] === 'eng'
                        ? encodeHocrLine(
                              [
                                  { text: `Page${request.image.pageNumber}`, left: 20, right: 180, conf: 96, lang: 'eng' },
                                  { text: 'IlI', left: 220, right: 360, conf: 12, lang: 'eng' },
                              ],
                              { dir: 'ltr', lang: 'eng' },
                          )
                        : encodeHocrLine(
                              [
                                  { text: 'שלום', left: 220, right: 360, conf: 94, lang: 'heb', dir: 'rtl' },
                                  { text: '111', left: 20, right: 180, conf: 10, lang: 'heb', dir: 'rtl' },
                              ],
                              { dir: 'rtl', lang: 'heb' },
                          );
                return { passes: [{ stderr: '', outputs: [bytes] }] };
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
            onPageDone: (pageNumber, _active, processed) => {
                doneEvents.push({ pageNumber, processed });
            },
        });

        expect(result.errors.items).toEqual([]);
        // Restored pages 2 and 5 are NEVER rasterized or passed to the engine.
        expect(renderedPages).toEqual([1, 3, 4, 6, 7, 8, 9]);
        expect(releasedPages).toEqual([1, 3, 4, 6, 7, 8, 9]);

        // Per-lane ping-pong reuses the last warm initKey across consecutive pages without cross-page barriers.
        expect(engineCalls.map((call) => `${call.pageNumber}:${call.languages.join('+')}`)).toEqual([
            '1:eng',
            '1:heb',
            '3:heb',
            '3:eng',
            '4:eng',
            '4:heb',
            '6:heb',
            '6:eng',
            '7:eng',
            '7:heb',
            '8:heb',
            '8:eng',
            '9:eng',
            '9:heb',
        ]);
        // Every page boundary keeps the warm initKey from the previous page's final pass.
        for (let i = 1; i < engineCalls.length - 1; i += 2) {
            expect(engineCalls[i]!.initKey).toBe(engineCalls[i + 1]!.initKey);
        }

        // acceptPage is called ONCE per newly recognized page in canonical Primary-first fused order, and progress ticks page-by-page.
        expect(accepted.map((page) => page.pageNumber)).toEqual([1, 3, 4, 6, 7, 8, 9]);
        expect(accepted.map((page) => ocrPageLayerText(page.layer))).toEqual([
            'Page1 שלום',
            'Page3 שלום',
            'Page4 שלום',
            'Page6 שלום',
            'Page7 שלום',
            'Page8 שלום',
            'Page9 שלום',
        ]);
        expect(doneEvents.map((event) => event.pageNumber)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9]);
        expect(result.acceptedPages.toSorted((a, b) => a - b)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9]);
    });

    it('re-renders a sub-100-DPI scan once when its first pass measures tiny glyphs, without touching legible 72-PPI scans', async () => {
        const makeWordLine = (count: number, wordHeight: number): IHocrPage[] => [
            {
                box: [0, 0, 1262, 1036],
                width: 1262,
                height: 1036,
                blocks: [
                    {
                        box: [10, 20, 10 + count * 60, 20 + wordHeight],
                        paragraphs: [
                            {
                                box: [10, 20, 10 + count * 60, 20 + wordHeight],
                                direction: 'ltr',
                                lang: 'eng',
                                lines: [
                                    {
                                        kind: 'line',
                                        box: [10, 20, 10 + count * 60, 20 + wordHeight],
                                        direction: 'ltr',
                                        lang: 'eng',
                                        baseline: { slope: 0, intercept: 0 },
                                        words: Array.from({ length: count }, (_, index) => ({
                                            text: `word${index}`,
                                            box: [10 + index * 60, 20, 60 + index * 60, 20 + wordHeight] as [
                                                number,
                                                number,
                                                number,
                                                number,
                                            ],
                                            confidence: 85,
                                            direction: 'ltr' as const,
                                            lang: 'eng',
                                        })),
                                    },
                                ],
                            },
                        ],
                    },
                ],
            },
        ];

        // 15 px median word height on a 1262x1036 72-PPI spread triggers a lift to 200 DPI.
        expect(resolveSmallTextUpsampleDpi(72, { width: 1262, height: 1036 }, makeWordLine(12, 15))).toBe(200);
        // 27 px median word height on an 880x960 72-PPI plate (already legible) stays at native DPI.
        expect(resolveSmallTextUpsampleDpi(72, { width: 880, height: 960 }, makeWordLine(12, 27))).toBeNull();
        // >= 100 DPI scans never trigger upsampling.
        expect(resolveSmallTextUpsampleDpi(150, { width: 1262, height: 1036 }, makeWordLine(12, 14))).toBeNull();
        // Huge 72-PPI rasters respect the 20 MP / 6000 px cap.
        expect(resolveSmallTextUpsampleDpi(72, { width: 4500, height: 4500 }, makeWordLine(12, 14))).toBeNull();

        const renderCalls: Array<{ pageNumber: number; dpi: number }> = [];
        const releasedDpis: number[] = [];
        const engineCalls: Array<{ dpi: number; lang: string }> = [];
        const encodeTinyOrCrispHocr = (dpi: number, lang: string) => {
            const top = 20;
            const bottom = dpi < 100 ? 35 : 58;
            const spans = Array.from({ length: 12 }, (_, index) => {
                const left = 10 + index * 60;
                const right = left + 45;
                const text = lang === 'eng' ? (dpi < 100 ? `thse${index}` : `three${index}`) : `مرحبا${index}`;
                return `<span class='ocrx_word' id='w_${index}' title='bbox ${left} ${top} ${right} ${bottom}; x_wconf 92' lang='${lang}'>${text}</span>`;
            }).join(' ');
            return encoder.encode(
                `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 1262 1036'><div class='ocr_carea' title='bbox 10 ${top} 780 ${bottom}'><p class='ocr_par' dir='ltr' lang='${lang}' title='bbox 10 ${top} 780 ${bottom}'><span class='ocr_line' id='l_1' title='bbox 10 ${top} 780 ${bottom}'>${spans}</span></p></div></div></body></html>`,
            );
        };

        const accepted: IOcrRecognizedPage[] = [];
        const result = await recognizeOcrPages<{ dpi: number }>({
            pages: [{ pageNumber: 1, languages: ['eng', 'ara'] }],
            extractionDpi: 72,
            sourceDpiByPage: new Map([[1, 72]]),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber, dpi) => {
                renderCalls.push({ pageNumber, dpi });
                const scale = dpi / 72;
                return { image: { dpi }, width: Math.round(1262 * scale), height: Math.round(1036 * scale) };
            },
            releaseRaster: (_pageNumber, raster) => {
                releasedDpis.push(raster.image.dpi);
            },
            runEngine: async (request) => {
                const lang = request.passes[0]!.languages[0]!;
                engineCalls.push({ dpi: request.image.dpi, lang });
                return { passes: [{ stderr: '', outputs: [encodeTinyOrCrispHocr(request.image.dpi, lang)] }] };
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(result.errors.items).toEqual([]);
        expect(renderCalls).toEqual([
            { pageNumber: 1, dpi: 72 },
            { pageNumber: 1, dpi: 200 },
        ]);
        expect(releasedDpis).toEqual([72, 200]);
        // Pass 1 at 72 DPI detects 15 px words and upgrades immediately before running pass 2.
        expect(engineCalls).toEqual([
            { dpi: 72, lang: 'eng' },
            { dpi: 200, lang: 'eng' },
            { dpi: 200, lang: 'ara' },
        ]);
        expect(ocrPageLayerText(accepted[0]!.layer)).toContain('three0');
    });

    it('applies Greek-only micro-sign normalization on fused layers and discards in-flight pages cleanly on cancel', async () => {
        // First verify Greek micro-sign normalization on a fused Latin+Greek page (`µ` -> `μ` in Greek only, kept in `10 µm`).
        const accepted: IOcrRecognizedPage[] = [];
        await recognizeOcrPages<{ pageNumber: number }>({
            pages: [{ pageNumber: 1, languages: ['eng', 'grc'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: { pageNumber }, width: 800, height: 100 }),
            runEngine: async (request) => {
                const lang = request.passes[0]!.languages[0]!;
                const bytes =
                    lang === 'eng'
                        ? encodeHocrLine(
                              [
                                  { text: '10', left: 20, right: 60, conf: 95, lang: 'eng' },
                                  { text: 'µm', left: 70, right: 120, conf: 95, lang: 'eng' },
                                  { text: 'xxy', left: 200, right: 320, conf: 15, lang: 'eng' },
                              ],
                              { dir: 'ltr', lang: 'eng' },
                          )
                        : encodeHocrLine(
                              [
                                  { text: '10', left: 20, right: 60, conf: 80, lang: 'grc' },
                                  { text: 'µοίρα', left: 200, right: 320, conf: 96, lang: 'grc' },
                              ],
                              { dir: 'ltr', lang: 'grc' },
                          );
                return { passes: [{ stderr: '', outputs: [bytes] }] };
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });
        expect(ocrPageLayerText(accepted[0]!.layer)).toBe('10 µm μοίρα');

        // Now verify aborting during page 2's second pass keeps already-completed page 1 accepted,
        // never accepts partial page 2 or unstarted page 3, and releases every rendered raster.
        const controller = new AbortController();
        const rendered: number[] = [];
        const released: number[] = [];
        const acceptedOnCancel: number[] = [];
        let passCalls = 0;

        await expect(
            recognizeOcrPages<{ pageNumber: number }>({
                pages: [
                    { pageNumber: 1, languages: ['eng', 'heb'] },
                    { pageNumber: 2, languages: ['eng', 'heb'] },
                    { pageNumber: 3, languages: ['eng', 'heb'] },
                ],
                extractionDpi: 300,
                sourceDpiByPage: new Map(),
                options: {},
                lanes: 1,
                signal: controller.signal,
                renderPage: async (pageNumber) => {
                    rendered.push(pageNumber);
                    return { image: { pageNumber }, width: 800, height: 100 };
                },
                releaseRaster: (pageNumber) => {
                    released.push(pageNumber);
                },
                runEngine: async (request) => {
                    passCalls += 1;
                    // On page 2 (ping-pong order: heb then eng), abort during its second pass (`eng`).
                    if (request.passes[0]!.languages[0] === 'eng' && request.image.pageNumber === 2) {
                        controller.abort(new DOMException('User canceled OCR', 'AbortError'));
                        throw controller.signal.reason;
                    }
                    return {
                        passes: [
                            {
                                stderr: '',
                                outputs: [
                                    encodeHocrLine([
                                        { text: 'word', left: 20, right: 120, conf: 95, lang: request.passes[0]!.languages[0]! },
                                    ]),
                                ],
                            },
                        ],
                    };
                },
                prepareEarlyPrintModels: async () => {},
                readModel: async () => new Uint8Array(),
                acceptPage: async (page) => {
                    acceptedOnCancel.push(page.pageNumber);
                },
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });

        expect(rendered).toEqual([1, 2]);
        expect(passCalls).toBe(4); // page 1 (eng, heb) + page 2 (heb, aborted eng)
        expect(acceptedOnCancel).toEqual([1]);
        expect(released).toEqual([1, 2]);
    });

    it('gates early-print rereads off for mixed-script selections and keeps them enabled for all-Latin selections', async () => {
        const longSWords = Array.from({ length: 18 }, (_, index) => ({
            text: 'fefto',
            left: 10 + index * 35,
            right: 40 + index * 35,
            conf: 95,
            lang: 'lat',
        }));

        // Mixed-script `['lat', 'grc']` must NEVER prepare or run `ita_old`, even with a strong long-s signature.
        const mixedEarlyPrintPrep: string[][] = [];
        const mixedEngineLangs: string[][] = [];
        await recognizeOcrPages<{ pageNumber: number }>({
            pages: [{ pageNumber: 1, languages: ['lat', 'grc'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: { pageNumber }, width: 800, height: 100 }),
            runEngine: async (request) => {
                mixedEngineLangs.push([...request.passes[0]!.languages]);
                return { passes: [{ stderr: '', outputs: [encodeHocrLine(longSWords, { lang: request.passes[0]!.languages[0]! })] }] };
            },
            prepareEarlyPrintModels: async (codes) => {
                mixedEarlyPrintPrep.push([...codes]);
            },
            readModel: async () => new Uint8Array(),
            acceptPage: async () => {},
        });
        expect(mixedEarlyPrintPrep).toEqual([]);
        expect(mixedEngineLangs).toEqual([['lat'], ['grc']]);

        // All-Latin `['lat', 'fra']` runs a single combined Latin pass and still triggers `ita_old` early-print confirmation.
        const latinEarlyPrintPrep: string[][] = [];
        const latinEngineLangs: string[][] = [];
        await recognizeOcrPages<{ pageNumber: number }>({
            pages: [{ pageNumber: 1, languages: ['lat', 'fra'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: { pageNumber }, width: 800, height: 100 }),
            runEngine: async (request) => {
                latinEngineLangs.push([...request.passes[0]!.languages]);
                return { passes: [{ stderr: '', outputs: [encodeHocrLine(longSWords, { lang: 'lat' })] }] };
            },
            prepareEarlyPrintModels: async (codes) => {
                latinEarlyPrintPrep.push([...codes]);
            },
            readModel: async () => new Uint8Array(),
            acceptPage: async () => {},
        });
        expect(latinEngineLangs).toEqual([['lat', 'fra'], ['ita_old']]);
        expect(latinEarlyPrintPrep).toEqual([['ita_old']]);
    });

    it('runs multi-script passes in parallel when spare engine lanes exist and waits for sibling passes before releasing the raster on failure', async () => {
        // Happy path: both script passes enter `runEngine` concurrently and fuse in Primary-first order.
        const bothEntered = Promise.withResolvers<void>();
        let inFlight = 0;
        let peakInFlight = 0;
        const accepted: string[] = [];
        const parallelResult = await recognizeOcrPages<{ pageNumber: number }>({
            pages: [{ pageNumber: 1, languages: ['eng', 'heb'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            enginePoolLanes: 4,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: { pageNumber }, width: 800, height: 100 }),
            runEngine: async (request) => {
                inFlight += 1;
                peakInFlight = Math.max(peakInFlight, inFlight);
                if (inFlight === 2) {
                    bothEntered.resolve();
                }
                await bothEntered.promise;
                inFlight -= 1;
                const lang = request.passes[0]!.languages[0]!;
                const bytes =
                    lang === 'eng'
                        ? encodeHocrLine(
                              [
                                  { text: 'Hello', left: 20, right: 160, conf: 95, lang: 'eng' },
                                  { text: 'IlI', left: 220, right: 360, conf: 12, lang: 'eng' },
                              ],
                              { dir: 'ltr', lang: 'eng' },
                          )
                        : encodeHocrLine(
                              [
                                  { text: 'שלום', left: 220, right: 360, conf: 94, lang: 'heb', dir: 'rtl' },
                                  { text: '111', left: 20, right: 160, conf: 10, lang: 'heb', dir: 'rtl' },
                              ],
                              { dir: 'rtl', lang: 'heb' },
                          );
                return { passes: [{ stderr: '', outputs: [bytes] }] };
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async ({ layer }) => {
                accepted.push(ocrPageLayerText(layer));
            },
        });
        expect(parallelResult.errors.items).toEqual([]);
        expect(peakInFlight).toBe(2);
        expect(accepted).toEqual(['Hello שלום']);

        // Failure path: sibling pass receives abort and finishes before `releaseRaster` runs.
        const events: string[] = [];
        const siblingStarted = Promise.withResolvers<void>();
        const releaseSibling = Promise.withResolvers<void>();
        const failedResult = await recognizeOcrPages<{ pageNumber: number }>({
            pages: [{ pageNumber: 1, languages: ['eng', 'heb'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            enginePoolLanes: 4,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: { pageNumber }, width: 800, height: 100 }),
            releaseRaster: () => {
                events.push('release-raster');
            },
            runEngine: async (request, engineSignal) => {
                const lang = request.passes[0]!.languages[0]!;
                if (lang === 'heb') {
                    siblingStarted.resolve();
                    engineSignal.addEventListener('abort', () => {
                        events.push('sibling-aborted');
                        releaseSibling.resolve();
                    });
                    await releaseSibling.promise;
                    events.push('sibling-settled');
                    throw new Error('Sibling aborted');
                }
                await siblingStarted.promise;
                events.push('primary-failed');
                throw new Error('Primary pass failed');
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async () => {},
        });
        expect(failedResult.acceptedPages).toEqual([]);
        expect(failedResult.errors.items).toHaveLength(1);
        expect(events).toEqual(['primary-failed', 'sibling-aborted', 'sibling-settled', 'release-raster']);
    });

    it('crops Syriac reread to the padded Syriac body-lines box when cropRaster is available and maps cropped word coordinates back', async () => {
        // Two-column 2000x1000 page: Syriac lines live in the left column [100..800, 100..800] (~30% of page).
        const makeNativeSyr = () => {
            const tokens = [
                ['ܟܬܒܐ', 620, 94],
                ['ܡܠܦܢܐ', 480, 93],
                ['ܐܠܗܐ', 340, 87],
                ['ܡܪ', 200, 48],
            ] as const;
            const rows = [160, 260, 360].map((y, rowIndex) => {
                const spans = tokens.map(
                    ([text, x, conf], wordIndex) =>
                        `<span class='ocrx_word' id='w_${rowIndex}_${wordIndex}' title='bbox ${x} ${y} ${x + 100} ${y + 40}; x_wconf ${conf}'>${text}</span>`,
                );
                return `<span class='ocr_line' id='l_${rowIndex}' title='bbox 180 ${y} 740 ${y + 40}'>${spans.join(' ')}</span>`;
            });
            return encoder.encode(
                `<div class='ocr_page' title='bbox 0 0 2000 1000'><div class='ocr_carea' title='bbox 180 160 740 400'><p class='ocr_par' dir='rtl' lang='syr' title='bbox 180 160 740 400'>${rows.join('')}</p></div></div>`,
            );
        };

        const cropBoxes: Array<readonly [number, number, number, number]> = [];
        let cropReleased = false;
        const accepted: string[] = [];
        await recognizeOcrPages<{ tag: string; cropBox?: readonly [number, number, number, number] }>({
            pages: [{ pageNumber: 1, languages: ['syr', 'lat'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            enginePoolLanes: 4,
            signal: new AbortController().signal,
            renderPage: async () => ({ image: { tag: 'full' }, width: 2000, height: 1000 }),
            cropRaster: async (_pageNumber, _raster, cropPx) => {
                cropBoxes.push(cropPx);
                return {
                    image: { tag: 'crop', cropBox: cropPx },
                    left: cropPx[0],
                    top: cropPx[1],
                    width: cropPx[2] - cropPx[0],
                    height: cropPx[3] - cropPx[1],
                    release: () => {
                        cropReleased = true;
                    },
                };
            },
            runEngine: async ({ image, passes }) => {
                const pass = passes[0]!;
                if (pass.languages[0] === 'lat') {
                    return {
                        passes: [{ stderr: '', outputs: [encoder.encode('<div class="ocr_page" title="bbox 0 0 2000 1000"></div>')] }],
                    };
                }
                if (pass.runtime.reducedRaster) {
                    expect(image.tag).toBe('crop');
                    const [left, top, right, bottom] = image.cropBox!;
                    const scale = 0.8;
                    const cropW = Math.round((right - left) * scale);
                    const cropH = Math.round((bottom - top) * scale);
                    const rows = [160, 260, 360].map((y, rowIndex) => {
                        const x = 200;
                        const rx1 = Math.round((x - left) * scale);
                        const ry1 = Math.round((y - top) * scale);
                        const rx2 = Math.round((x + 100 - left) * scale);
                        const ry2 = Math.round((y + 40 - top) * scale);
                        return `<span class='ocr_line' id='cl_${rowIndex}' title='bbox ${rx1} ${ry1} ${rx2} ${ry2}'><span class='ocrx_word' id='cw_${rowIndex}' title='bbox ${rx1} ${ry1} ${rx2} ${ry2}; x_wconf 92'>ܡܪ̈ܝ</span></span>`;
                    });
                    return {
                        passes: [
                            {
                                stderr: '',
                                outputs: [
                                    encoder.encode(
                                        `<div class='ocr_page' title='bbox 0 0 ${cropW} ${cropH}'><div class='ocr_carea' title='bbox 0 0 ${cropW} ${cropH}'><p class='ocr_par' dir='rtl' lang='syr' title='bbox 0 0 ${cropW} ${cropH}'>${rows.join('')}</p></div></div>`,
                                    ),
                                ],
                            },
                        ],
                    };
                }
                return { passes: [{ stderr: '', outputs: [makeNativeSyr()] }] };
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async ({ layer }) => {
                accepted.push(ocrPageLayerText(layer).trim().replace(/\s+/gu, ' '));
            },
        });

        expect(cropBoxes).toHaveLength(1);
        const [left, top, right, bottom] = cropBoxes[0]!;
        expect(right).toBeLessThan(1000);
        expect(left).toBeLessThan(180);
        expect(top).toBeLessThan(160);
        expect(bottom).toBeGreaterThan(400);
        expect(cropReleased).toBe(true);
        expect(accepted).toEqual(['ܟܬܒܐ ܡܠܦܢܐ ܐܠܗܐ ܡܪ̈ܝ ܟܬܒܐ ܡܠܦܢܐ ܐܠܗܐ ܡܪ̈ܝ ܟܬܒܐ ܡܠܦܢܐ ܐܠܗܐ ܡܪ̈ܝ']);
    });

    it('overlaps analyzeLayout with Tesseract passes when overlapLayoutAnalysis is true and settles it before releasing the raster on failure', async () => {
        const bothRunning = Promise.withResolvers<void>();
        let engineRunning = false;
        let layoutRunning = false;
        let overlapped = false;
        const okResult = await recognizeOcrPages<{ pageNumber: number }>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            overlapLayoutAnalysis: true,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: { pageNumber }, width: 800, height: 100 }),
            analyzeLayout: async () => {
                layoutRunning = true;
                if (engineRunning) {
                    overlapped = true;
                    bothRunning.resolve();
                }
                await bothRunning.promise;
                layoutRunning = false;
                return null;
            },
            runEngine: async () => {
                engineRunning = true;
                if (layoutRunning) {
                    overlapped = true;
                    bothRunning.resolve();
                }
                await bothRunning.promise;
                engineRunning = false;
                return {
                    passes: [
                        { stderr: '', outputs: [encodeHocrLine([{ text: 'Hello', left: 20, right: 120, lang: 'eng' }], { lang: 'eng' })] },
                    ],
                };
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async () => {},
        });
        expect(okResult.acceptedPages).toEqual([1]);
        expect(overlapped).toBe(true);

        // On engine failure, the overlapped layout promise is aborted and awaited before `releaseRaster`.
        const events: string[] = [];
        const layoutStarted = Promise.withResolvers<void>();
        const finishLayout = Promise.withResolvers<void>();
        await recognizeOcrPages<{ pageNumber: number }>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            overlapLayoutAnalysis: true,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({ image: { pageNumber }, width: 800, height: 100 }),
            releaseRaster: () => {
                events.push('release-raster');
            },
            analyzeLayout: async (_pageNumber, _raster, layoutSignal) => {
                layoutStarted.resolve();
                layoutSignal.addEventListener('abort', () => {
                    events.push('layout-aborted');
                    finishLayout.resolve();
                });
                await finishLayout.promise;
                events.push('layout-settled');
                return null;
            },
            runEngine: async () => {
                await layoutStarted.promise;
                events.push('engine-failed');
                throw new Error('Engine failed');
            },
            prepareEarlyPrintModels: async () => {},
            readModel: async () => new Uint8Array(),
            acceptPage: async () => {},
        });
        expect(events).toEqual(['engine-failed', 'layout-aborted', 'layout-settled', 'release-raster']);
    });
});

// The shipped engine pair (scripts/build-tesseract-wasm.sh) and the pinned models.
const ENGINE_DIR = join(process.cwd(), 'public/wasm');
const TESSDATA = join(process.cwd(), 'resources/tesseract/tessdata');
const FONTS = join(process.cwd(), 'scripts/fixtures/ocr-language-fonts');
const FONT_FILES = {
    serif: 'NotoSerif-Regular.ttf',
    naskh: 'NotoNaskhArabic-Regular.ttf',
    hebrew: 'NotoSerifHebrew-Regular.ttf',
} as const;
type TFont = keyof typeof FONT_FILES;
/** A run of text in one font; a line's runs follow its column's direction. */
type TRun = [text: string, font: TFont];

interface IColumn {
    left: number;
    right: number;
    rtl: boolean;
    lines: TRun[][];
}

interface IFusionPage {
    name: string;
    languages: TOcrLanguageCode[];
    columns: IColumn[];
    /** The words, line by line in logical order, the fused page reads. */
    fusedLines: string[];
}

const PAGE_WIDTH = 1700;
const FONT_SIZE = 56;
const LINE_PITCH = 110;
const MARGIN = 80;
const RUN_GAP = 28;
const WIDE = { left: MARGIN, right: PAGE_WIDTH - MARGIN };

const HEBREW_COLUMN: TRun[][] = [
    [
        ['שורה ראשונה', 'hebrew'],
        ['API', 'serif'],
    ],
    [['שורה שנייה כאן', 'hebrew']],
    [
        ['המונח', 'hebrew'],
        ['ION', 'serif'],
        ['לו', 'hebrew'],
    ],
    [['שורה רביעית כאן', 'hebrew']],
    [['שורה חמישית', 'hebrew']],
    [
        ['ויהי ערב', 'hebrew'],
        ['1:5', 'serif'],
    ],
];
const ENGLISH_COLUMN: TRun[][] = [
    [
        ['Read the note', 'serif'],
        ['כאן', 'hebrew'],
    ],
    [
        ['This is the', 'serif'],
        ['עברית', 'hebrew'],
    ],
    [['and IN the end', 'serif']],
    [['the last line here', 'serif']],
    [['one more line now', 'serif']],
    [['and the final one', 'serif']],
];

const FUSION_PAGES: IFusionPage[] = [
    {
        name: 'Hebrew with English runs',
        languages: ['heb', 'eng'],
        columns: [
            {
                ...WIDE,
                rtl: true,
                lines: [
                    [
                        ['שלום', 'hebrew'],
                        ['PDF Viewer', 'serif'],
                        ['עולם', 'hebrew'],
                    ],
                    [
                        ['This is', 'serif'],
                        ['עברית', 'hebrew'],
                        ['text 2024', 'serif'],
                    ],
                ],
            },
        ],
        fusedLines: ['שלום PDF Viewer עולם', 'This is עברית text 2024'],
    },
    {
        name: 'English with Hebrew words',
        languages: ['eng', 'heb'],
        columns: [
            {
                ...WIDE,
                rtl: false,
                lines: [
                    [
                        ['The word', 'serif'],
                        ['שלום', 'hebrew'],
                        ['means peace', 'serif'],
                    ],
                    [
                        ['Version 3.1 of', 'serif'],
                        ['עברית', 'hebrew'],
                    ],
                ],
            },
        ],
        fusedLines: ['The word שלום means peace', 'Version 3.1 of עברית'],
    },
    {
        name: 'English with Russian and Greek words',
        languages: ['eng', 'rus', 'grc'],
        columns: [
            {
                ...WIDE,
                rtl: false,
                lines: [
                    [
                        ['The Greek', 'serif'],
                        ['λόγος', 'serif'],
                        ['and Russian', 'serif'],
                        ['слово', 'serif'],
                    ],
                    [
                        ['Москва', 'serif'],
                        ['and', 'serif'],
                        ['Ἀθῆναι', 'serif'],
                        ['are cities', 'serif'],
                    ],
                    [
                        ['Он сказал', 'serif'],
                        ['hello', 'serif'],
                        ['καὶ', 'serif'],
                        ['ушёл домой', 'serif'],
                    ],
                    [
                        ['Cook a', 'serif'],
                        ['сорок', 'serif'],
                        ['and', 'serif'],
                        ['ἄνθρωπος', 'serif'],
                    ],
                ],
            },
        ],
        fusedLines: [
            'The Greek λόγος and Russian слово',
            'Москва and Ἀθῆναι are cities',
            'Он сказал hello καὶ ушёл домой',
            'Cook a сорок and ἄνθρωπος',
        ],
    },
    {
        name: 'Russian with lookalike words and an English one',
        languages: ['rus', 'eng'],
        columns: [
            {
                ...WIDE,
                rtl: false,
                lines: [
                    [['Он не ответил на все вопросы', 'serif']],
                    [['тот вольт в основе к тому же', 'serif']],
                    [
                        ['Слово', 'serif'],
                        ['TEXT', 'serif'],
                        ['значит текст', 'serif'],
                    ],
                ],
            },
        ],
        fusedLines: ['Он не ответил на все вопросы', 'тот вольт в основе к тому же', 'Слово TEXT значит текст'],
    },
    {
        name: 'Arabic with English runs, page numbers among them',
        languages: ['ara', 'eng'],
        columns: [
            {
                left: MARGIN,
                right: 600,
                rtl: false,
                lines: [
                    [
                        ['Hello', 'serif'],
                        ['مرحبا', 'naskh'],
                        ['friend', 'serif'],
                    ],
                    [
                        ['The book', 'serif'],
                        ['كتاب', 'naskh'],
                    ],
                    [['is on page 12', 'serif']],
                ],
            },
            {
                left: 1100,
                right: PAGE_WIDTH - MARGIN,
                rtl: true,
                lines: [
                    [
                        ['هذا كتاب', 'naskh'],
                        ['PDF', 'serif'],
                    ],
                    [
                        ['في الصفحة', 'naskh'],
                        ['12', 'serif'],
                    ],
                    [['من النص', 'naskh']],
                ],
            },
        ],
        // Tesseract's layout reads both columns' rows as one line each.
        fusedLines: ['هذا كتاب friend PDF مرحبا Hello', 'في الصفحة 12 كتاب The book', 'من النص is on page 12'],
    },
    {
        name: 'two columns, English left and Hebrew right',
        languages: ['heb', 'eng'],
        columns: [
            { left: MARGIN, right: 600, rtl: false, lines: ENGLISH_COLUMN },
            { left: 1100, right: PAGE_WIDTH - MARGIN, rtl: true, lines: HEBREW_COLUMN },
        ],
        // Primary reads right to left: the Hebrew column first. Its paragraph over the English
        // column's first lines holds Hebrew words and keeps its direction, so those lines read
        // right to left, each English run in its own order.
        fusedLines: [
            'שורה ראשונה API',
            'שורה שנייה כאן',
            'המונח ION לו',
            'שורה רביעית כאן',
            'שורה חמישית',
            'ויהי ערב 1:5',
            'כאן Read the note',
            'עברית This is the',
            'and IN the end',
            'the last line here',
            'one more line now',
            'and the final one',
        ],
    },
];

const hasEngine = ['evb-tesseract.mjs', 'evb-tesseract.wasm'].every((name) => existsSync(join(ENGINE_DIR, name)));
const hasModels = (languages: readonly string[]) => languages.every((language) => existsSync(join(TESSDATA, `${language}.traineddata`)));

/** The page as the grayscale PGM raster the engine reads. */
function renderPage(spec: IFusionPage) {
    let rows = 0;
    for (const column of spec.columns) {
        rows = Math.max(rows, column.lines.length);
    }
    const height = MARGIN * 2 + rows * LINE_PITCH;
    const canvas = createCanvas(PAGE_WIDTH, height);
    const context = canvas.getContext('2d');
    context.fillStyle = '#fff';
    context.fillRect(0, 0, PAGE_WIDTH, height);
    context.fillStyle = '#000';
    for (const column of spec.columns) {
        column.lines.forEach((runs, row) => {
            let x = column.rtl ? column.right : column.left;
            for (const [text, font] of runs) {
                context.font = `${FONT_SIZE}px EvbFusion-${font}`;
                context.direction = font === 'serif' ? 'ltr' : 'rtl';
                context.textAlign = column.rtl ? 'right' : 'left';
                context.fillText(text, x, MARGIN + FONT_SIZE + row * LINE_PITCH);
                const advance = context.measureText(text).width + RUN_GAP;
                x += column.rtl ? -advance : advance;
            }
        });
    }
    const pixels = context.getImageData(0, 0, PAGE_WIDTH, height).data;
    const header = new TextEncoder().encode(`P5\n${PAGE_WIDTH} ${height}\n255\n`);
    const page = new Uint8Array(header.byteLength + PAGE_WIDTH * height);
    page.set(header);
    for (let pixel = 0; pixel < PAGE_WIDTH * height; pixel += 1) {
        page[header.byteLength + pixel] = pixels[pixel * 4]!;
    }
    return page;
}

/**
 * The page's words as they stand on it, row by row from the left: how both
 * readings are scored, whatever logical order each gives a mixed line.
 */
function expectedVisualText(spec: IFusionPage) {
    let rows = 0;
    for (const column of spec.columns) {
        rows = Math.max(rows, column.lines.length);
    }
    return Array.from({ length: rows }, (_, row) =>
        spec.columns
            .toSorted((a, b) => a.left - b.left)
            .flatMap((column) => {
                const runs = (column.lines[row] ?? []).map(([text, font]) => {
                    const runWords = text.split(' ');
                    return font === 'serif' ? runWords : runWords.toReversed();
                });
                return (column.rtl ? runs.toReversed() : runs).flat();
            })
            .join(' '),
    ).join('\n');
}

function visualText(pages: readonly IHocrPage[]) {
    const rows = new Map<number, IHocrTextWord[]>();
    for (const word of words(pages)) {
        const row = Math.floor(((word.box[1] + word.box[3]) / 2 - MARGIN) / LINE_PITCH);
        rows.set(row, [...(rows.get(row) ?? []), word]);
    }
    return [...rows]
        .sort(([a], [b]) => a - b)
        .map(([, rowWords]) =>
            rowWords
                .toSorted((a, b) => a.box[0] - b.box[0])
                .map((word) => word.text)
                .join(' '),
        )
        .join('\n');
}

/** Character error rate: the edit distance between the texts, in code points, per expected code point. */
function characterErrorRate(expected: string, actual: string) {
    const a = [...expected];
    const b = [...actual];
    let previous = Array.from({ length: b.length + 1 }, (_, index) => index);
    for (let i = 1; i <= a.length; i += 1) {
        const current = [i];
        for (let j = 1; j <= b.length; j += 1) {
            current[j] = Math.min(previous[j]! + 1, current[j - 1]! + 1, previous[j - 1]! + (a[i - 1] === b[j - 1] ? 0 : 1));
        }
        previous = current;
    }
    return previous[b.length]! / a.length;
}

describe.runIf(hasEngine)('multi-language fusion on the shipped Tesseract WASM engine', () => {
    let engine: Promise<ITesseractEngine> | undefined;
    const images = new Map<string, Uint8Array>();
    const readings = new Map<string, Promise<IHocrPage[]>>();

    /** The engine, loaded once by whichever test needs it first. */
    function loadEngine() {
        engine ??= (async () => {
            for (const [font, file] of Object.entries(FONT_FILES)) {
                expect(GlobalFonts.registerFromPath(join(FONTS, file), `EvbFusion-${font}`)).toBeTruthy();
            }
            const [imported, module] = await Promise.all([
                import(pathToFileURL(join(ENGINE_DIR, 'evb-tesseract.mjs')).href) as Promise<{ default: TTesseractModuleFactory }>,
                readFile(join(ENGINE_DIR, 'evb-tesseract.wasm')).then((bytes) => WebAssembly.compile(bytes)),
            ]);
            return createTesseractEngine({
                loadEngine: async () => ({ factory: imported.default, module }),
                loadModel: async (code) => new Uint8Array(await readFile(join(TESSDATA, `${code}.traineddata`))),
            });
        })();
        return engine;
    }

    /**
     * One production pass over the page, writing word hOCR. Each reading is
     * made once, by whichever test asks first, so every test runs alone or in
     * any order.
     */
    function readPage(spec: IFusionPage, languages: readonly string[]) {
        const key = `${spec.name}:${languages.join('+')}`;
        let reading = readings.get(key);
        if (!reading) {
            reading = (async () => {
                const recognize = await loadEngine();
                let image = images.get(spec.name);
                if (!image) {
                    image = renderPage(spec);
                    images.set(spec.name, image);
                }
                const plan = createTesseractPassPlan({ outputBase: '/work/out', languages, dpi: 300 });
                const result = await recognize({ image, passes: [plan] });
                return readHocrPages(new TextDecoder().decode(result.passes[0]!.outputs[0]));
            })();
            readings.set(key, reading);
        }
        return reading;
    }

    /** As the app fuses: each pass with its models' dictionaries. */
    async function fusePage(spec: IFusionPage) {
        const passes: IMultilingualHocrPass[] = [];
        for (const pass of planMultilingualScriptPasses(spec.languages).passes) {
            const lexicons = await Promise.all(
                pass.models.map(async (code) =>
                    openTraineddataLexicon(new Uint8Array(await readFile(join(TESSDATA, `${code}.traineddata`)))),
                ),
            );
            const lexicon = combinePassLexicons(lexicons);
            passes.push({ ...pass, pages: await readPage(spec, pass.languages), ...(lexicon === undefined ? {} : { lexicon }) });
        }
        return fuseMultilingualHocrPages(passes);
    }

    for (const spec of FUSION_PAGES) {
        describe.runIf(hasModels(spec.languages))(`the ${spec.name} page`, () => {
            it('fuses its script passes into the page’s exact text, each word in its script’s direction', async () => {
                const fused = await fusePage(spec);
                expect(characterErrorRate(expectedVisualText(spec), visualText(fused))).toBe(0);
                expect(lineTexts(fused)).toEqual(spec.fusedLines);
                for (const word of words(fused)) {
                    const direction = /[\p{Script=Hebrew}\p{Script=Arabic}]/u.test(word.text)
                        ? 'rtl'
                        : /[\p{Script=Latin}\p{Script=Cyrillic}\p{Script=Greek}]/u.test(word.text)
                          ? 'ltr'
                          : null;
                    if (direction) {
                        expect(word.direction, word.text).toBe(direction);
                    }
                }
            });
        });
    }
});
