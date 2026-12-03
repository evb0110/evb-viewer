import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {gunzipSync} from 'node:zlib';
import {describe, expect, it, vi} from 'vitest';
import type {TOcrModelCode} from '@contracts/ocrLanguages';
import {
    canReadEarlyPrint,
    confirmsEarlyPrintLongS,
    createEarlyPrintDictionary,
    hasAlignedLongSUnderBaseF,
    hasLongSSignature,
    planEarlyPrintWordEdits,
} from '@ocr-core/earlyPrintReading';
import {hocrPagesToLines, hocrWordText, readHocrLines, readHocrPages, type IHocrLine} from '@ocr-core/hocrReading';
import {ocrPageLayerText, ocrPageLayerWords} from '@ocr-core/ocrPageLayer';
import {readTraineddataWordList} from '@ocr-core/readTraineddataWordList';
import {recognizeOcrPages, type IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';
import type {IOcrWordEdit} from '@ocr-core/types';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';

const FIXTURES = join(process.cwd(), 'tests/fixtures/electron/early-print');

function readReading(model: string) {
    return readHocrLines(gunzipSync(readFileSync(join(FIXTURES, `breviary-1677-rubrics.${model}.hocr.gz`))).toString('utf8'));
}

function pageText(lines: readonly IHocrLine[], edits: readonly IOcrWordEdit[] = []) {
    const edited = new Map(edits.map((edit) => [edit.word, edit.to]));
    let ordinal = 0;
    return lines.map((line) => line.words.map((word) => edited.get(ordinal++) ?? hocrWordText(word)).join(' ')).join('\n');
}

const words = (text: string) => text.replace(/-\n/gu, '').match(/[\p{L}&]+/gu) ?? [];

/** Share of the transcription's words a reading has, in order. */
function wordsReadRight(transcription: string, reading: string) {
    const expected = words(transcription);
    const read = words(reading);
    let previous = new Array<number>(read.length + 1).fill(0);
    for (const word of expected) {
        const current = [0];
        read.forEach((candidate, index) => {
            current.push(candidate === word ? previous[index]! + 1 : Math.max(previous[index + 1]!, current[index]!));
        });
        previous = current;
    }
    return previous[read.length]! / expected.length;
}

describe('early-print reading', () => {
    // The 1677 breviary a user reported, read by `lat`, `ita_old` and `fra`.
    // The dictionary is the part of `lat`'s that these readings look up.
    const transcription = readFileSync(join(FIXTURES, 'breviary-1677-rubrics.gt.txt'), 'utf8');
    const dictionary = createEarlyPrintDictionary(
        readFileSync(join(FIXTURES, 'breviary-1677-rubrics.dictionary.txt'), 'utf8').split('\n'),
        true,
    );
    const readings = () => ({
        base: readReading('lat'),
        longS: readReading('ita_old'),
        ligatures: readReading('fra'),
    });

    it('reads the long s, æ, œ and the ct ligature as the page prints them', () => {
        const {base, ...others} = readings();
        expect(hasLongSSignature(base.flatMap((line) => line.words.map(hocrWordText)))).toBe(true);
        const before = pageText(base);
        const after = pageText(
            base,
            planEarlyPrintWordEdits(
                {
                    base,
                    ...others,
                },
                dictionary,
                {latin: true},
            ),
        );

        for (const word of [
            'uſque',
            'Paſchæ',
            'Cœna',
            'Chriſti',
            'feſto',
            'Eccleſiæ',
            'hæc',
            'Sanctorum',
            'Defunctorum',
            'depoſitionis',
            'prædicta',
        ]) {
            expect(before).not.toContain(word);
            expect(after).toContain(word);
        }
        expect(after).not.toMatch(/ufque|Pafchz|Ecclefix|Defun&torum|San&torum/u);
        // "Officium fit Duplex" and "Officium fit de Duplici" print a real f.
        expect(after.match(/\bOfficium fit\b/gu)).toHaveLength(2);
        // `lat` alone reads 72% of the transcription's words; the three models 94%.
        expect(wordsReadRight(transcription, before)).toBeLessThan(0.75);
        expect(wordsReadRight(transcription, after)).toBeGreaterThan(0.92);
    });

    it('keeps the page as its own model read it when the early-print model finds no long s', () => {
        const {base, ligatures} = readings();
        expect(
            planEarlyPrintWordEdits(
                {
                    base,
                    longS: base,
                    ligatures,
                },
                dictionary,
                {latin: true},
            ),
        ).toEqual([]);
    });

    it('sees long-s print only where f outnumbers s inside words', () => {
        expect(hasLongSSignature('The first of these is so set as to suffer the least stress of us all'.repeat(3).split(' '))).toBe(false);
        expect(hasLongSSignature('ufque fefto Chrifti feftum eft nifi fint fed'.repeat(4).split(' '))).toBe(true);
    });

    it('reads early print in Latin-script languages only', () => {
        expect(canReadEarlyPrint(['lat'])).toBe(true);
        expect(canReadEarlyPrint(['lat', 'eng'])).toBe(true);
        expect(canReadEarlyPrint(['lat', 'ell'])).toBe(false);
        expect(canReadEarlyPrint([])).toBe(false);
    });

    it('matches character-derived and hierarchy words in early-print reread when decomposed characters span ocrx_cinfo spans', async () => {
        const encoder = new TextEncoder();
        const wordChars = (chars: readonly string[], left: number) =>
            chars
                .map(
                    (char, index) =>
                        `<span class='ocrx_cinfo' title='x_bboxes ${left + index * 5} 10 ${left + (index + 1) * 5} 30; x_conf 95'>${char}</span>`,
                )
                .join('');
        const buildCharBoxHocr = (feftoSpelling: string) => {
            const wordsXml = Array.from({length: 20}, (_, index) => {
                const left = 10 + index * 30;
                return `      <span class='ocrx_word' id='word_1_${index + 1}' title='bbox ${left} 10 ${left + 25} 30; x_wconf 95'>${wordChars([...feftoSpelling], left)}</span>`;
            });
            // A decomposed word ("e" + combining acute U+0301) split across two separate ocrx_cinfo spans.
            wordsXml.push(
                `      <span class='ocrx_word' id='word_1_21' title='bbox 620 10 640 30; x_wconf 95'>${wordChars(['e', '\u0301'], 620)}</span>`,
            );
            return `<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head></head><body>
  <div class='ocr_page' id='page_1' title='bbox 0 0 700 100'>
   <div class='ocr_carea' id='block_1_1' title='bbox 10 10 640 30'>
    <p class='ocr_par' id='par_1_1' lang='lat' title='bbox 10 10 640 30'>
     <span class='ocr_line' id='line_1_1' title="bbox 10 10 640 30; x_size 20">
${wordsXml.join('\n')}
     </span>
    </p>
   </div>
  </div>
</body></html>`;
        };
        const firstPassHocr = encoder.encode(
            tesseractHocr(700, 100, [
                {
                    lang: 'lat',
                    lines: [
                        {
                            box: [10, 10, 640, 30],
                            words: [
                                ...Array.from({length: 20}, (_, index) => ({
                                    text: 'fefto',
                                    box: [10 + index * 30, 10, 35 + index * 30, 30] as const,
                                })),
                                {text: 'e\u0301', box: [620, 10, 640, 30] as const},
                            ],
                        },
                    ],
                },
            ]),
        );
        const rereadBase = encoder.encode(buildCharBoxHocr('fefto'));
        const rereadLongS = encoder.encode(buildCharBoxHocr('feſto'));
        const traineddata = readFileSync(join(FIXTURES, 'eight-latin-words.traineddata'));
        const accepted: IOcrRecognizedPage[] = [];

        const result = await recognizeOcrPages({
            pages: [{pageNumber: 1, languages: ['lat']}],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({image: new Uint8Array([1]), width: 700, height: 100}),
            runEngine: async (request) => ({
                passes: request.passes.map((pass) => {
                    if (pass.languages[0] === 'ita_old') {
                        return {stderr: '', outputs: [rereadLongS]};
                    }
                    if (pass.languages[0] === 'fra') {
                        return {stderr: '', outputs: [firstPassHocr]};
                    }
                    return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? rereadBase : firstPassHocr]};
                }),
            }),
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => traineddata,
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(result.acceptedPages).toEqual([1]);
        expect(result.errors.items).toEqual([]);
        expect(result.diagnostics.items).not.toContainEqual(expect.objectContaining({code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
        const words = ocrPageLayerWords(accepted[0]!.layer).map((word) => word.text);
        expect(words[0]).toBe('feſto');
        expect(words.at(-1)?.normalize('NFC')).toBe('é');
    });

    it('confirms early print only when ita_old places ſ geometrically aligned under base in-word f', () => {
        const breviaryBasePages = readHocrPages(
            gunzipSync(readFileSync(join(FIXTURES, 'breviary-1677-rubrics.lat.hocr.gz'))).toString('utf8'),
        );
        const breviaryLongS = readReading('ita_old');
        expect(hasAlignedLongSUnderBaseF(breviaryBasePages, breviaryLongS)).toBe(true);
        expect(confirmsEarlyPrintLongS(breviaryBasePages, breviaryLongS)).toBe(true);

        const buildCharLine = (wordsList: ReadonlyArray<{text: string; left: number; right: number}>, lineBox = [10, 10, 500, 30]) => {
            const wordSpans = wordsList
                .map(({text, left, right}, wIdx) => {
                    const letters = [...text];
                    const step = Math.max(1, Math.floor((right - left) / Math.max(1, letters.length)));
                    const charSpans = letters
                        .map((ch, cIdx) => {
                            const cLeft = left + cIdx * step;
                            const cRight = cIdx === letters.length - 1 ? right : cLeft + step;
                            return `<span class='ocrx_cinfo' title='x_bboxes ${cLeft} ${lineBox[1]} ${cRight} ${lineBox[3]}; x_conf 95'>${ch}</span>`;
                        })
                        .join('');
                    return `<span class='ocrx_word' id='word_1_${wIdx + 1}' title='bbox ${left} ${lineBox[1]} ${right} ${lineBox[3]}; x_wconf 95'>${charSpans}</span>`;
                })
                .join(' ');
            return `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 600 100'><span class='ocr_line' id='line_1_1' title="bbox ${lineBox.join(' ')}; x_size 20">${wordSpans}</span></div></body></html>`;
        };

        const baseModern = readHocrPages(
            buildCharLine([
                {text: 'coffee', left: 10, right: 90},
                {text: 'office', left: 100, right: 180},
                {text: 'effect', left: 190, right: 270},
            ]),
        );
        const itaModern = readHocrLines(
            buildCharLine([
                {text: 'coffee', left: 10, right: 90},
                {text: 'office', left: 100, right: 180},
                {text: 'effect', left: 190, right: 270},
            ]),
        );
        expect(hasAlignedLongSUnderBaseF(baseModern, itaModern)).toBe(false);
        expect(confirmsEarlyPrintLongS(baseModern, itaModern)).toBe(false);

        // Unaligned line box: ſ exists in ita_old, but on a completely separate vertical line.
        const itaOtherLine = readHocrLines(
            buildCharLine(
                [
                    {text: 'coſfee', left: 10, right: 90},
                    {text: 'oſfice', left: 100, right: 180},
                    {text: 'eſfect', left: 190, right: 270},
                ],
                [10, 60, 500, 80],
            ),
        );
        expect(hasAlignedLongSUnderBaseF(baseModern, itaOtherLine)).toBe(false);
        expect(confirmsEarlyPrintLongS(baseModern, itaOtherLine)).toBe(false);

        // Same line, but ſ is horizontally outside the base word box.
        const itaShiftedX = readHocrLines(
            buildCharLine([
                {text: 'coſfee', left: 320, right: 390},
                {text: 'oſfice', left: 400, right: 450},
                {text: 'eſfect', left: 460, right: 500},
            ]),
        );
        expect(hasAlignedLongSUnderBaseF(baseModern, itaShiftedX)).toBe(false);

        // Same line and overlapping word box, but ſ is under a non-f letter ('o') or final 'f'.
        const baseFinalF = readHocrPages(
            buildCharLine([
                {text: 'of', left: 10, right: 40},
                {text: 'staff', left: 50, right: 120},
            ]),
        );
        const itaUnderNonInWordF = readHocrLines(
            buildCharLine([
                {text: 'oſ', left: 10, right: 40},
                {text: 'ſtaff', left: 50, right: 120},
            ]),
        );
        expect(hasAlignedLongSUnderBaseF(baseFinalF, itaUnderNonInWordF)).toBe(false);

        // Inserted ſ attached to a preceding f (`coffee` -> `cofſfee`) is not a 1-to-1 f -> ſ substitution.
        const eighteenCoffee = Array.from({length: 18}, (_, index) => ({
            text: 'coffee',
            left: 10 + index * 45,
            right: 50 + index * 45,
        }));
        const eightInsertedLongS = eighteenCoffee.map((word, index) => ({
            ...word,
            text: index < 8 ? 'cofſfee' : 'coffee',
        }));
        const baseEighteenCoffee = readHocrPages(buildCharLine(eighteenCoffee, [10, 10, 900, 30]));
        const itaInsertedLongS = readHocrLines(buildCharLine(eightInsertedLongS, [10, 10, 900, 30]));
        expect(hasAlignedLongSUnderBaseF(baseEighteenCoffee, itaInsertedLongS)).toBe(false);
        expect(confirmsEarlyPrintLongS(baseEighteenCoffee, itaInsertedLongS)).toBe(false);

        // Zero-width touching boundary (`char.right === wordBox[0]`) is not positive horizontal overlap.
        const baseTouching = readHocrPages(buildCharLine([{text: 'fefto', left: 100, right: 150}], [10, 10, 500, 30]));
        const itaTouching = readHocrLines(
            `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 600 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 500 30; x_size 20"><span class='ocrx_word' id='word_1_1' title='bbox 60 10 100 30; x_wconf 95'><span class='ocrx_cinfo' title='x_bboxes 60 10 70 30; x_conf 95'>f</span><span class='ocrx_cinfo' title='x_bboxes 70 10 80 30; x_conf 95'>e</span><span class='ocrx_cinfo' title='x_bboxes 80 10 100 30; x_conf 95'>ſ</span><span class='ocrx_cinfo' title='x_bboxes 100 10 100 30; x_conf 95'>t</span><span class='ocrx_cinfo' title='x_bboxes 100 10 100 30; x_conf 95'>o</span></span></span></div></body></html>`,
        );
        expect(hasAlignedLongSUnderBaseF(baseTouching, itaTouching)).toBe(false);
    });

    it('aligns every overlapping ita_old line candidate when a two-column base line is split across columns', () => {
        const buildWordSpan = (word: string, left: number, right: number, id: number) => {
            const letters = [...word];
            const step = Math.max(1, Math.floor((right - left) / Math.max(1, letters.length)));
            const charSpans = letters
                .map((ch, cIdx) => {
                    const cLeft = left + cIdx * step;
                    const cRight = cIdx === letters.length - 1 ? right : cLeft + step;
                    return `<span class='ocrx_cinfo' title='x_bboxes ${cLeft} 10 ${cRight} 30; x_conf 95'>${ch}</span>`;
                })
                .join('');
            return `<span class='ocrx_word' id='word_1_${id}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${charSpans}</span>`;
        };
        const leftWords = Array.from({length: 9}, (_, idx) => ({left: 10 + idx * 45, right: 50 + idx * 45}));
        const rightWords = Array.from({length: 9}, (_, idx) => ({left: 500 + idx * 45, right: 540 + idx * 45}));

        const baseTwoColHocr = `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 1000 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 905 30; x_size 20">${[
            ...leftWords.map((pos, idx) => buildWordSpan('fefto', pos.left, pos.right, idx + 1)),
            ...rightWords.map((pos, idx) => buildWordSpan('fefto', pos.left, pos.right, idx + 10)),
        ].join(' ')}</span></div></body></html>`;
        // ita_old splits the wide base line into two contained column lines; only the right column reads `ſeſto`.
        const itaSplitHocr = `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 1000 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 410 30; x_size 20">${leftWords
            .map((pos, idx) => buildWordSpan('fefto', pos.left, pos.right, idx + 1))
            .join(' ')}</span><span class='ocr_line' id='line_1_2' title="bbox 500 10 905 30; x_size 20">${rightWords
            .map((pos, idx) => buildWordSpan('ſeſto', pos.left, pos.right, idx + 10))
            .join(' ')}</span></div></body></html>`;

        const basePages = readHocrPages(baseTwoColHocr);
        const itaLines = readHocrLines(itaSplitHocr);
        expect(hasAlignedLongSUnderBaseF(basePages, itaLines)).toBe(true);
        expect(confirmsEarlyPrintLongS(basePages, itaLines)).toBe(true);
    });

    it('produces identical NFC edits on decomposed combining marks for both char-box and projected fra paths', () => {
        const buildWordCharSpans = (chars: readonly string[], left: number, right: number, id: number) => {
            const step = Math.max(1, Math.floor((right - left) / Math.max(1, chars.length)));
            const spans = chars
                .map((ch, cIdx) => {
                    const cLeft = left + cIdx * step;
                    const cRight = cIdx === chars.length - 1 ? right : cLeft + step;
                    return `<span class='ocrx_cinfo' title='x_bboxes ${cLeft} 10 ${cRight} 30; x_conf 95'>${ch}</span>`;
                })
                .join('');
            return `<span class='ocrx_word' id='word_1_${id}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${spans}</span>`;
        };
        const wrapLine = (wordSpans: readonly string[]) =>
            `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 600 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 400 30; x_size 20">${wordSpans.join(' ')}</span></div></body></html>`;

        const baseHocr = wrapLine([
            buildWordCharSpans(['c', 'a', 'r', 'e'], 10, 60, 1),
            buildWordCharSpans(['f', 'e', 'f', 't', 'o'], 70, 120, 2),
        ]);
        const itaDecomposedHocr = wrapLine([
            buildWordCharSpans(['c', 'a', 'f', 'e', '\u0301'], 10, 60, 1),
            buildWordCharSpans(['f', 'e', 'ſ', 't', 'o'], 70, 120, 2),
        ]);
        const fraCharBoxDecomposedHocr = wrapLine([
            buildWordCharSpans(['c', 'a', 'f', 'e', '\u0301'], 10, 60, 1),
            buildWordCharSpans(['f', 'e', 'f', 't', 'o'], 70, 120, 2),
        ]);
        const fraPlainDecomposedHocr = wrapLine([
            `<span class='ocrx_word' id='word_1_1' title='bbox 10 10 60 30; x_wconf 95'>cafe\u0301</span>`,
            `<span class='ocrx_word' id='word_1_2' title='bbox 70 10 120 30; x_wconf 95'>fefto</span>`,
        ]);

        const baseLines = readHocrLines(baseHocr);
        const itaLines = readHocrLines(itaDecomposedHocr);
        const fraCharBoxLines = readHocrLines(fraCharBoxDecomposedHocr);
        const fraProjectedLines = hocrPagesToLines(readHocrPages(fraPlainDecomposedHocr));
        const emptyDict = createEarlyPrintDictionary([], false);

        const charBoxEdits = planEarlyPrintWordEdits({base: baseLines, longS: itaLines, ligatures: fraCharBoxLines}, emptyDict, {
            latin: false,
        });
        const projectedEdits = planEarlyPrintWordEdits({base: baseLines, longS: itaLines, ligatures: fraProjectedLines}, emptyDict, {
            latin: false,
        });

        expect(charBoxEdits.find((edit) => edit.word === 0)?.to).toBe('café');
        expect(projectedEdits.find((edit) => edit.word === 0)?.to).toBe('café');
        expect(projectedEdits).toEqual(charBoxEdits);
    });
});

describe('early-print gating in recognizeOcrPages', () => {
    const encoder = new TextEncoder();
    const eightWordsTraineddata = new Uint8Array(readFileSync(join(FIXTURES, 'eight-latin-words.traineddata')));

    function buildWordCharHocr(wordsList: readonly string[], withCharBoxes = true) {
        const wordSpans = wordsList
            .map((word, wIdx) => {
                const left = 10 + wIdx * 50;
                const right = left + 40;
                if (!withCharBoxes) {
                    return `<span class='ocrx_word' id='word_1_${wIdx + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${word}</span>`;
                }
                const chars = [...word];
                const step = Math.max(1, Math.floor(40 / Math.max(1, chars.length)));
                const charSpans = chars
                    .map((ch, cIdx) => {
                        const cLeft = left + cIdx * step;
                        const cRight = cIdx === chars.length - 1 ? right : cLeft + step;
                        return `<span class='ocrx_cinfo' title='x_bboxes ${cLeft} 10 ${cRight} 30; x_conf 95'>${ch}</span>`;
                    })
                    .join('');
                return `<span class='ocrx_word' id='word_1_${wIdx + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${charSpans}</span>`;
            })
            .join(' ');
        const lineRight = 10 + wordsList.length * 50;
        return encoder.encode(
            `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 ${lineRight + 20} 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 ${lineRight} 30; x_size 20">${wordSpans}</span></div></body></html>`,
        );
    }

    it('runs ita_old first and skips fra, lat_dictionary, and character-box reread when ita_old finds no aligned ſ', async () => {
        const modernWords = Array.from({length: 18}, () => 'coffee');
        const baseHocr = buildWordCharHocr(modernWords, false);
        const itaOldHocr = buildWordCharHocr(modernWords, true);
        const preparedCalls: Array<readonly TOcrModelCode[]> = [];
        const enginePassBatches: string[][] = [];
        const readModel = vi.fn(async () => eightWordsTraineddata);

        const result = await recognizeOcrPages({
            pages: [{pageNumber: 1, languages: ['lat']}],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({image: new Uint8Array([1]), width: 1000, height: 100}),
            runEngine: async (request) => {
                enginePassBatches.push(request.passes.map((pass) => pass.languages.join('+')));
                if (request.passes[0]!.languages[0] === 'ita_old') {
                    return {passes: [{stderr: '', outputs: [itaOldHocr]}]};
                }
                return {passes: [{stderr: '', outputs: [baseHocr]}]};
            },
            prepareEarlyPrintModels: async (codes) => {
                preparedCalls.push([...codes]);
            },
            readModel,
            acceptPage: async () => undefined,
        });

        expect(result.acceptedPages).toEqual([1]);
        expect(result.errors.items).toEqual([]);
        expect(preparedCalls).toEqual([['ita_old']]);
        expect(enginePassBatches).toEqual([['lat'], ['ita_old']]);
        expect(readModel).not.toHaveBeenCalled();
    });

    it('gates in fra without lstm_choice_mode=2 (sharing standard initKey) when ita_old confirms aligned ſ', async () => {
        const baseWords = ['Pafchz', ...Array.from({length: 17}, () => 'fefto')];
        const itaOldWords = ['Paſchz', ...Array.from({length: 17}, () => 'feſto')];
        const fraWords = ['Pafchæ', ...Array.from({length: 17}, () => 'fefto')];
        const basePlain = buildWordCharHocr(baseWords, false);
        const baseChars = buildWordCharHocr(baseWords, true);
        const itaOldChars = buildWordCharHocr(itaOldWords, true);
        const fraPlain = buildWordCharHocr(fraWords, false);
        const preparedCalls: Array<readonly TOcrModelCode[]> = [];
        const recordedPlans: Array<ReturnType<typeof createTesseractPassPlan>> = [];
        let accepted: IOcrRecognizedPage | undefined;

        await recognizeOcrPages({
            pages: [{pageNumber: 1, languages: ['lat']}],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({image: new Uint8Array([1]), width: 1000, height: 100}),
            runEngine: async (request) => {
                recordedPlans.push(...request.passes);
                return {
                    passes: request.passes.map((pass) => {
                        if (pass.languages[0] === 'ita_old') {
                            return {stderr: '', outputs: [itaOldChars]};
                        }
                        if (pass.languages[0] === 'fra') {
                            return {stderr: '', outputs: [fraPlain]};
                        }
                        return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseChars : basePlain]};
                    }),
                };
            },
            prepareEarlyPrintModels: async (codes) => {
                preparedCalls.push([...codes]);
            },
            readModel: async () => eightWordsTraineddata,
            acceptPage: async (page) => {
                accepted = page;
            },
        });

        expect(preparedCalls).toEqual([['ita_old'], ['fra'], ['lat_dictionary']]);
        expect(recordedPlans.map((plan) => plan.languages)).toEqual([['lat'], ['ita_old'], ['lat'], ['fra']]);
        const itaOldPlan = recordedPlans[1]!;
        expect(itaOldPlan.runtime.hocrCharBoxes).toBe(true);
        expect(itaOldPlan.initVariables).toContainEqual(['lstm_choice_mode', '2']);

        const fraPlan = recordedPlans[3]!;
        const standardFraPlan = createTesseractPassPlan({outputBase: '/work/fra', languages: ['fra'], dpi: 300});
        expect(fraPlan.initVariables.some(([name]) => name === 'lstm_choice_mode')).toBe(false);
        expect(fraPlan.runtime.hocrCharBoxes).toBe(false);
        expect(fraPlan.initKey).toBe(standardFraPlan.initKey);
        const text = ocrPageLayerText(accepted!.layer);
        expect(text).toContain('Paſchæ');
        expect(text).toContain('feſto');
    });

    it('skips the redundant fra pass and reuses base hOCR when the selected language is already fra', async () => {
        const baseWords = ['Pafchæ', ...Array.from({length: 17}, () => 'fefto')];
        const itaOldWords = ['Paſchz', ...Array.from({length: 17}, () => 'ſeſto')];
        const basePlain = buildWordCharHocr(baseWords, false);
        const baseChars = buildWordCharHocr(baseWords, true);
        const itaOldChars = buildWordCharHocr(itaOldWords, true);
        const preparedCalls: Array<readonly TOcrModelCode[]> = [];
        const enginePassBatches: string[][] = [];
        let accepted: IOcrRecognizedPage | undefined;

        await recognizeOcrPages({
            pages: [{pageNumber: 1, languages: ['fra']}],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({image: new Uint8Array([1]), width: 1000, height: 100}),
            runEngine: async (request) => {
                enginePassBatches.push(request.passes.map((pass) => pass.languages.join('+')));
                return {
                    passes: request.passes.map((pass) => {
                        if (pass.languages[0] === 'ita_old') {
                            return {stderr: '', outputs: [itaOldChars]};
                        }
                        return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseChars : basePlain]};
                    }),
                };
            },
            prepareEarlyPrintModels: async (codes) => {
                preparedCalls.push([...codes]);
            },
            readModel: async () => eightWordsTraineddata,
            acceptPage: async (page) => {
                accepted = page;
            },
        });

        // Only ita_old is prepared; fra is never redundantly prepared or run a second time.
        expect(preparedCalls).toEqual([['ita_old']]);
        expect(enginePassBatches).toEqual([['fra'], ['ita_old'], ['fra']]);
        const text = ocrPageLayerText(accepted!.layer);
        expect(text).toContain('Paſchæ');
        expect(text).toContain('ſeſto');
    });

    it('shares a caller-supplied earlyPrintDictionaries cache across batches so readModel runs once per language', async () => {
        const baseWords = Array.from({length: 18}, () => 'fefto');
        const itaOldWords = Array.from({length: 18}, () => 'ſeſto');
        const basePlain = buildWordCharHocr(baseWords, false);
        const baseChars = buildWordCharHocr(baseWords, true);
        const itaOldChars = buildWordCharHocr(itaOldWords, true);
        const readModel = vi.fn(async () => eightWordsTraineddata);
        const earlyPrintDictionaries = new Map<string, Promise<ReadonlySet<string>>>();

        const runBatch = (pageNumber: number) =>
            recognizeOcrPages({
                pages: [{pageNumber, languages: ['lat']}],
                extractionDpi: 300,
                sourceDpiByPage: new Map(),
                options: {},
                lanes: 1,
                signal: new AbortController().signal,
                renderPage: async () => ({image: new Uint8Array([1]), width: 1000, height: 100}),
                runEngine: async (request) => ({
                    passes: request.passes.map((pass) => {
                        if (pass.languages[0] === 'ita_old') {
                            return {stderr: '', outputs: [itaOldChars]};
                        }
                        if (pass.languages[0] === 'fra') {
                            return {stderr: '', outputs: [basePlain]};
                        }
                        return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseChars : basePlain]};
                    }),
                }),
                prepareEarlyPrintModels: async () => undefined,
                readModel,
                earlyPrintDictionaries,
                acceptPage: async () => undefined,
            });

        await runBatch(1);
        await runBatch(5001);
        expect(readModel).toHaveBeenCalledTimes(1);
        expect(readModel).toHaveBeenCalledWith('lat_dictionary');
    });

    it('tracks early-print model preparation per model code so a lat_dictionary failure does not poison fra for an eng page', async () => {
        const baseWords = ['Pafchz', ...Array.from({length: 17}, () => 'fefto')];
        const itaOldWords = ['Paſchz', ...Array.from({length: 17}, () => 'feſto')];
        const fraWords = ['Pafchæ', ...Array.from({length: 17}, () => 'fefto')];
        const basePlain = buildWordCharHocr(baseWords, false);
        const baseChars = buildWordCharHocr(baseWords, true);
        const itaOldChars = buildWordCharHocr(itaOldWords, true);
        const fraPlain = buildWordCharHocr(fraWords, false);
        const latPrepStarted = Promise.withResolvers<void>();
        const releaseEngIta = Promise.withResolvers<void>();
        const acceptedByPage = new Map<number, IOcrRecognizedPage>();

        const result = await recognizeOcrPages({
            pages: [
                {pageNumber: 1, languages: ['lat']},
                {pageNumber: 2, languages: ['eng']},
            ],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 2,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => ({image: new Uint8Array([pageNumber]), width: 1000, height: 100}),
            runEngine: async (request) => {
                const pageNumber = (request.image as Uint8Array)[0]!;
                return {
                    passes: await Promise.all(
                        request.passes.map(async (pass) => {
                            if (pass.languages[0] === 'ita_old') {
                                if (pageNumber === 2) {
                                    await releaseEngIta.promise;
                                }
                                return {stderr: '', outputs: [itaOldChars]};
                            }
                            if (pass.languages[0] === 'fra') {
                                return {stderr: '', outputs: [fraPlain]};
                            }
                            return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseChars : basePlain]};
                        }),
                    ),
                };
            },
            prepareEarlyPrintModels: async (codes) => {
                if (codes.includes('lat_dictionary')) {
                    latPrepStarted.resolve();
                    releaseEngIta.resolve();
                    throw new Error('lat_dictionary download failed');
                }
                if (codes.includes('fra')) {
                    await latPrepStarted.promise;
                }
            },
            readModel: async () => eightWordsTraineddata,
            acceptPage: async (page) => {
                acceptedByPage.set(page.pageNumber, page);
            },
        });

        expect(result.acceptedPages.sort((a, b) => a - b)).toEqual([1, 2]);
        expect(result.errors.items).toEqual([]);
        expect(result.diagnostics.items).toContainEqual(expect.objectContaining({pageNumber: 1, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
        expect(result.diagnostics.items).not.toContainEqual(expect.objectContaining({pageNumber: 2, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
        const engText = ocrPageLayerText(acceptedByPage.get(2)!.layer);
        expect(engText).toContain('Paſchæ');
        expect(engText).toContain('feſto');
    });

    it('evicts rejected preparedEarlyPrintModels entries so later pages in the same batch retry and succeed', async () => {
        const baseWords = ['Pafchz', ...Array.from({length: 17}, () => 'fefto')];
        const itaOldWords = ['Paſchz', ...Array.from({length: 17}, () => 'feſto')];
        const fraWords = ['Pafchæ', ...Array.from({length: 17}, () => 'fefto')];
        const basePlain = buildWordCharHocr(baseWords, false);
        const baseChars = buildWordCharHocr(baseWords, true);
        const itaOldChars = buildWordCharHocr(itaOldWords, true);
        const fraPlain = buildWordCharHocr(fraWords, false);
        const acceptedByPage = new Map<number, IOcrRecognizedPage>();
        let fraAttempts = 0;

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
            renderPage: async (pageNumber) => ({image: new Uint8Array([pageNumber]), width: 1000, height: 100}),
            runEngine: async (request) => ({
                passes: request.passes.map((pass) => {
                    if (pass.languages[0] === 'ita_old') {
                        return {stderr: '', outputs: [itaOldChars]};
                    }
                    if (pass.languages[0] === 'fra') {
                        return {stderr: '', outputs: [fraPlain]};
                    }
                    return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseChars : basePlain]};
                }),
            }),
            prepareEarlyPrintModels: async (codes) => {
                if (codes.includes('fra')) {
                    fraAttempts += 1;
                    if (fraAttempts === 1) {
                        throw new Error('transient fra download failure');
                    }
                }
            },
            readModel: async () => eightWordsTraineddata,
            acceptPage: async (page) => {
                acceptedByPage.set(page.pageNumber, page);
            },
        });

        expect(result.acceptedPages).toEqual([1, 2]);
        expect(result.errors.items).toEqual([]);
        expect(fraAttempts).toBe(2);
        expect(result.diagnostics.items).toContainEqual(expect.objectContaining({pageNumber: 1, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
        expect(result.diagnostics.items).not.toContainEqual(expect.objectContaining({pageNumber: 2, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
        expect(ocrPageLayerText(acceptedByPage.get(1)!.layer)).not.toContain('ſ');
        const page2Text = ocrPageLayerText(acceptedByPage.get(2)!.layer);
        expect(page2Text).toContain('Paſchæ');
        expect(page2Text).toContain('feſto');
    });

    it('checks abort immediately after ita_old and skips dictionary reads and confirmation passes', async () => {
        const baseWords = Array.from({length: 18}, () => 'fefto');
        const itaOldWords = Array.from({length: 18}, () => 'ſeſto');
        const basePlain = buildWordCharHocr(baseWords, false);
        const itaOldChars = buildWordCharHocr(itaOldWords, true);

        for (const languages of [['lat'], ['fra']] as const) {
            const controller = new AbortController();
            const readModel = vi.fn(async () => eightWordsTraineddata);
            const engineBatches: string[][] = [];
            const preparedCodes: TOcrModelCode[][] = [];

            await expect(
                recognizeOcrPages({
                    pages: [{pageNumber: 1, languages: [...languages]}],
                    extractionDpi: 300,
                    sourceDpiByPage: new Map(),
                    options: {},
                    lanes: 1,
                    signal: controller.signal,
                    renderPage: async () => ({image: new Uint8Array([1]), width: 1000, height: 100}),
                    runEngine: async (request) => {
                        engineBatches.push(request.passes.map((pass) => pass.languages.join('+')));
                        if (request.passes[0]!.languages[0] === 'ita_old') {
                            controller.abort(new DOMException('OCR canceled during ita_old', 'AbortError'));
                            return {passes: [{stderr: '', outputs: [itaOldChars]}]};
                        }
                        return {passes: [{stderr: '', outputs: [basePlain]}]};
                    },
                    prepareEarlyPrintModels: async (codes) => {
                        preparedCodes.push([...codes]);
                    },
                    readModel,
                    acceptPage: async () => undefined,
                }),
            ).rejects.toMatchObject({name: 'AbortError'});

            expect(engineBatches).toEqual([[languages[0]], ['ita_old']]);
            expect(preparedCodes).toEqual([['ita_old']]);
            expect(readModel).not.toHaveBeenCalled();
        }
    });

    it('repairs arched ct ligatures misread as 6t (San6torum) and ćt (prædićta, Defunćti) in Latin early print', () => {
        const makeLine = (wordList: readonly string[]): IHocrLine[] =>
            readHocrLines(
                `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 800 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 790 30; x_size 20">${wordList
                    .map((word, wIdx) => {
                        const left = 10 + wIdx * 100;
                        const chars = [...word]
                            .map(
                                (ch, cIdx) =>
                                    `<span class='ocrx_cinfo' title='x_bboxes ${left + cIdx * 8} 10 ${left + (cIdx + 1) * 8} 30; x_conf 90'>${ch}</span>`,
                            )
                            .join('');
                        return `<span class='ocrx_word' id='word_1_${wIdx + 1}' title='bbox ${left} 10 ${left + 90} 30; x_wconf 90'>${chars}</span>`;
                    })
                    .join(' ')}</span></div></body></html>`,
            );
        const base = makeLine(['fefto', 'San6torum', 'prædićta', 'Defunćti']);
        const longS = makeLine(['feſto', 'San6torum', 'prædićta', 'Defunćti']);
        const ligatures = makeLine(['fefto', 'San6torum', 'prædićta', 'Defunćti']);
        const latinDict = createEarlyPrintDictionary(['festo', 'Sanctorum', 'praedicta', 'Defuncti'], true);
        const after = pageText(base, planEarlyPrintWordEdits({base, longS, ligatures}, latinDict, {latin: true}));
        expect(after).toBe('feſto Sanctorum prædicta Defuncti');
    });
});

describe('traineddata word lists', () => {
    it('reads the dictionary Tesseract packed into a model', async () => {
        // Built with wordlist2dawg and combine_tessdata from eight words.
        expect(readTraineddataWordList(readFileSync(join(FIXTURES, 'eight-latin-words.traineddata')))?.sort()).toEqual([
            'Domini',
            'Dominica',
            'Octava',
            'Octavam',
            'Paschae',
            'eodem',
            'festo',
            'à',
        ]);
    });
});
