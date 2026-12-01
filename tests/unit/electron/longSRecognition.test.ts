import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {gunzipSync} from 'node:zlib';
import {describe, expect, it} from 'vitest';
import {canReadEarlyPrint, createEarlyPrintDictionary, hasLongSSignature, planEarlyPrintWordEdits} from '@ocr-core/earlyPrintReading';
import {hocrWordText, readHocrLines, type IHocrLine} from '@ocr-core/hocrReading';
import {ocrPageLayerWords} from '@ocr-core/ocrPageLayer';
import {readTraineddataWordList} from '@ocr-core/readTraineddataWordList';
import {recognizeOcrPages, type IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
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
        const rereadLigatures = encoder.encode(buildCharBoxHocr('fefto'));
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
            runEngine: async (request) =>
                request.passes.length === 1
                    ? {passes: [{stderr: '', outputs: [firstPassHocr]}]}
                    : {
                          passes: [
                              {stderr: '', outputs: [rereadBase]},
                              {stderr: '', outputs: [rereadLongS]},
                              {stderr: '', outputs: [rereadLigatures]},
                          ],
                      },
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
