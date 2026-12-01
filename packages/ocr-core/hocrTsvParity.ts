import type {IOcrPassPlan} from '@contracts/browserOcrEngine';
import {readHocrPages, stripTrailingBidiMarks, type THocrBox} from '@ocr-core/hocrReading';
import type {IOcrEngineRequest, IOcrEngineResult} from '@ocr-core/tesseractEngine';
import {findTesseractPassOutput} from '@ocr-core/tesseractRecipe';
import {parseTsvOcrData, readTesseractWords} from '@ocr-core/tesseractTsv';

/**
 * Proof that Tesseract's hOCR, read by `readHocrPages`, holds the words its
 * TSV holds: the same text, in the same order, on the same boxes, grouped into
 * the same blocks, paragraphs and lines, and as confident. Both outputs spell a
 * word from the same characters, so the TSV's words lose the trailing bidi
 * marks the hOCR reader drops, and nothing else.
 */

interface IParityWord {
    text: string;
    box: THocrBox;
    block: string;
    paragraph: string;
    line: string;
    /** Whether the overlay keeps the word: confidence `CONFIDENT_WORD` or more. */
    confident: boolean;
}

/** Mismatches reported before the rest are counted. */
const REPORTED_MISMATCHES = 10;
/** The overlay's confidence floor (`parseTsvOcrData`), the threshold both outputs must agree on. */
const CONFIDENT_WORD = 20;

function readHocrParityWords(hocr: string) {
    const words: IParityWord[] = [];
    readHocrPages(hocr).forEach((page, pageIndex) =>
        page.blocks.forEach((block, blockIndex) =>
            block.paragraphs.forEach((paragraph, paragraphIndex) =>
                paragraph.lines.forEach((line, lineIndex) =>
                    line.words.forEach((word) => {
                        const blockKey = `${pageIndex}-${blockIndex}`;
                        const paragraphKey = `${blockKey}-${paragraphIndex}`;
                        words.push({
                            text: word.text,
                            box: word.box,
                            block: blockKey,
                            paragraph: paragraphKey,
                            line: `${paragraphKey}-${lineIndex}`,
                            confident: word.confidence >= CONFIDENT_WORD,
                        });
                    }),
                ),
            ),
        ),
    );
    return words;
}

function readTsvParityWords(tsv: string, mismatches: string[]) {
    const tesseractWords = readTesseractWords(tsv);
    const {inkWords} = parseTsvOcrData(tsv);
    if (inkWords.length !== tesseractWords.length) {
        mismatches.push(`${tesseractWords.length - inkWords.length} TSV words have no usable box`);
        return [];
    }
    return tesseractWords.flatMap((word, index): IParityWord[] => {
        const text = stripTrailingBidiMarks(word.text);
        if (!text.trim()) {
            return [];
        }
        const ink = inkWords[index]!;
        const [page, block, paragraph] = word.lineKey.split('-');
        return [
            {
                text,
                box: [ink.x, ink.y, ink.x + ink.width, ink.y + ink.height],
                block: `${page}-${block}`,
                paragraph: `${page}-${block}-${paragraph}`,
                line: word.lineKey,
                confident: (word.confidence ?? 0) >= CONFIDENT_WORD,
            },
        ];
    });
}

function describeWord(word: IParityWord | undefined) {
    return word ? `${JSON.stringify(word.text)} [${word.box.join(' ')}]` : 'nothing';
}

/** Whether two neighbouring words share a group in one output exactly when they do in the other. */
function sameGrouping(hocr: readonly IParityWord[], tsv: readonly IParityWord[], index: number, group: 'block' | 'paragraph' | 'line') {
    return (hocr[index - 1]![group] === hocr[index]![group]) === (tsv[index - 1]![group] === tsv[index]![group]);
}

/** How the hOCR's words differ from the TSV's; empty when they match. */
export function findHocrTsvMismatches(hocr: string, tsv: string): string[] {
    const mismatches: string[] = [];
    const fromHocr = readHocrParityWords(hocr);
    const fromTsv = readTsvParityWords(tsv, mismatches);
    if (mismatches.length > 0) {
        return mismatches;
    }
    if (fromHocr.length !== fromTsv.length) {
        mismatches.push(`hOCR has ${fromHocr.length} words, TSV has ${fromTsv.length}`);
    }
    const count = Math.max(fromHocr.length, fromTsv.length);
    for (let index = 0; index < count; index += 1) {
        const hocrWord = fromHocr[index];
        const tsvWord = fromTsv[index];
        if (!hocrWord || !tsvWord || hocrWord.text !== tsvWord.text || hocrWord.box.some((value, side) => value !== tsvWord.box[side])) {
            mismatches.push(`word ${index}: hOCR ${describeWord(hocrWord)}, TSV ${describeWord(tsvWord)}`);
            continue;
        }
        if (hocrWord.confident !== tsvWord.confident) {
            mismatches.push(
                `word ${index} (${JSON.stringify(hocrWord.text)}) has confidence ${CONFIDENT_WORD} or more in ${hocrWord.confident ? 'hOCR' : 'TSV'} only`,
            );
        }
        if (index === 0) {
            continue;
        }
        for (const group of ['block', 'paragraph', 'line'] as const) {
            if (!sameGrouping(fromHocr, fromTsv, index, group)) {
                mismatches.push(`word ${index} (${JSON.stringify(hocrWord.text)}) starts a ${group} in only one output`);
            }
        }
    }
    return mismatches;
}

/** Throws unless the hOCR holds the TSV's words (`findHocrTsvMismatches`). */
export function assertHocrMatchesTsv(hocr: string, tsv: string) {
    const mismatches = findHocrTsvMismatches(hocr, tsv);
    if (mismatches.length > 0) {
        const more = mismatches.length > REPORTED_MISMATCHES ? [`and ${mismatches.length - REPORTED_MISMATCHES} more`] : [];
        throw new Error(`hOCR words differ from TSV words:\n${[...mismatches.slice(0, REPORTED_MISMATCHES), ...more].join('\n')}`);
    }
}

/**
 * The pass writing hOCR down to its words as well. The hOCR switch is set on
 * each call, so the pass keeps its `initKey` and warm instance.
 */
function withWordHocr(pass: IOcrPassPlan): IOcrPassPlan {
    return {...pass, runtime: {...pass.runtime, outputs: {...pass.runtime.outputs, hocr: true}}};
}

/**
 * Runs `recognize` with each pass that writes a TSV also writing hOCR, asserts
 * the two hold the same words, and returns the results the caller asked for.
 * A pass that asks for hOCR itself is checked against that hOCR and keeps it;
 * any other gets hOCR without character boxes, which it does not return.
 */
export function withHocrTsvParityCheck<TImage>(
    recognize: (request: IOcrEngineRequest<TImage>) => Promise<IOcrEngineResult>,
): (request: IOcrEngineRequest<TImage>) => Promise<IOcrEngineResult> {
    return async (request) => {
        const passes = request.passes.map((pass) => (pass.runtime.outputs.tsv && !pass.runtime.outputs.hocr ? withWordHocr(pass) : pass));
        const result = await recognize({...request, passes});
        const decoder = new TextDecoder();
        return {
            ...result,
            passes: result.passes.map((passResult, index) => {
                const pass = passes[index]!;
                if (!pass.runtime.outputs.tsv) {
                    return passResult;
                }
                const hocrIndex = findTesseractPassOutput(pass, 'hocr');
                assertHocrMatchesTsv(
                    decoder.decode(passResult.outputs[hocrIndex]),
                    decoder.decode(passResult.outputs[findTesseractPassOutput(pass, 'tsv')]),
                );
                return pass === request.passes[index]
                    ? passResult
                    : {...passResult, outputs: passResult.outputs.filter((_, output) => output !== hocrIndex)};
            }),
        };
    };
}
