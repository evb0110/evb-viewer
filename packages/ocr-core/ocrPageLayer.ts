import { isGreekOcrLanguage } from '@contracts/ocrLanguages';
import {
    encodeOcrStructuredPageLayer,
    type IOcrStructuredLine,
    type IOcrStructuredPageLayer,
    type IOcrStructuredWord,
    type TOcrAffine,
} from '@contracts/ocrStructuredPageLayer';
import type { TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import type { IHocrPage, THocrBox } from '@ocr-core/hocrReading';
import { filterOcrLayerPaintedWords } from '@ocr-core/paintedTextBoxes';

const LETTER_RUN = /[\p{L}\p{M}]+/gu;
const GREEK_LETTER = /^\p{Script=Greek}$/u;
const MARK = /^\p{M}$/u;
const CONTROL_CHARACTERS = /\p{Cc}/gu;

/**
 * Tesseract's Greek models read μ (U+03BC) as the micro sign µ (U+00B5),
 * which looks the same and which search and copied text then miss. A micro
 * sign is μ when the run of letters it stands in is Greek: its other letters,
 * marks aside, are all Greek, or it has none and a Greek model read the word.
 * A sign beside any other letter, as in "10 µm" or "3Ω/µm", is the micro sign.
 */
export function normalizeGreekMicroSign(word: { text: string; lang?: string | undefined }) {
    if (!word.text.includes('µ')) {
        return word.text;
    }
    const greekModel = word.lang !== undefined && isGreekOcrLanguage(word.lang);
    return word.text.replace(LETTER_RUN, (run) => {
        if (!run.includes('µ')) {
            return run;
        }
        const letters = [...run].filter((character) => character !== 'µ' && !MARK.test(character));
        const greek = letters.length === 0 ? greekModel : letters.every((letter) => GREEK_LETTER.test(letter));
        return greek ? run.replaceAll('µ', 'μ') : run;
    });
}

/** The raster recognition read: its size, and how its pixels map back to the rendered page. */
export interface IOcrLayerRaster {
    width: number;
    height: number;
    renderedWidthPx?: number;
    renderedHeightPx?: number;
    preprocessInverse?: TOcrAffine;
}

/** `box` within the raster, or null when nothing of it is left. */
function clampBox(box: THocrBox, raster: IOcrLayerRaster): [number, number, number, number] | null {
    const left = Math.max(0, box[0]);
    const top = Math.max(0, box[1]);
    const right = Math.min(raster.width, box[2]);
    const bottom = Math.min(raster.height, box[3]);
    return left < right && top < bottom ? [left, top, right, bottom] : null;
}

/**
 * The structured layer of one recognized page: hOCR's blocks, with the lines
 * of their paragraphs in order, and every word with its box, direction and
 * text. `edits` replace the text of words by their place among the page's
 * words in hOCR order. A word whose box has no extent in the raster is left
 * out, as Tesseract leaves it out of its own page PDF, and so is a line or
 * block left without words. Every word but the page's last is followed by a
 * space, as Tesseract writes them.
 */
export function buildOcrPageLayer(
    pages: readonly IHocrPage[],
    raster: IOcrLayerRaster,
    edits: ReadonlyMap<number, string> = new Map(),
    excludeBoxes?: readonly TPdfOcrNormalizedBox[],
): IOcrStructuredPageLayer {
    let ordinal = 0;
    const blocks = pages.flatMap((page) =>
        page.blocks.flatMap((block) => {
            const lines: IOcrStructuredLine[] = [];
            const lineKinds: string[] = [];
            let emittedParagraphs = 0;
            for (const paragraph of block.paragraphs) {
                let emittedInParagraph = 0;
                for (const line of paragraph.lines) {
                    const words = line.words.flatMap((word): IOcrStructuredWord[] => {
                        const text = normalizeGreekMicroSign({ text: edits.get(ordinal) ?? word.text, lang: word.lang })
                            .replace(CONTROL_CHARACTERS, '')
                            .trim();
                        ordinal += 1;
                        const bbox = clampBox(word.box, raster);
                        return text && bbox ? [{ text, bbox, direction: word.direction, spaceAfter: true }] : [];
                    });
                    if (words.length === 0) {
                        continue;
                    }
                    // A line box Tesseract wrote outside the raster gives way to its words'.
                    const bbox = clampBox(line.box, raster) ?? clampBox(unionOf(words.map((word) => word.bbox)), raster)!;
                    const paragraphBreak = emittedParagraphs > 0 && emittedInParagraph === 0 ? true : undefined;
                    lines.push({
                        bbox,
                        direction: line.direction,
                        ...(line.baseline ? { baseline: { slope: line.baseline.slope, intercept: line.baseline.intercept } } : {}),
                        ...(line.textAngle === undefined ? {} : { textAngle: line.textAngle }),
                        ...(paragraphBreak ? { paragraphBreak } : {}),
                        words,
                    });
                    lineKinds.push(line.kind);
                    emittedInParagraph += 1;
                }
                if (emittedInParagraph > 0) {
                    emittedParagraphs += 1;
                }
            }
            if (lines.length === 0) {
                return [];
            }
            const role = lineKinds.every((kind) => kind === 'header')
                ? ('heading' as const)
                : lineKinds.every((kind) => kind === 'caption')
                  ? ('caption' as const)
                  : undefined;
            return [{ ...(role === undefined ? {} : { role }), lines }];
        }),
    );
    const last = blocks.at(-1)?.lines.at(-1)?.words.at(-1);
    if (last) {
        last.spaceAfter = false;
    }
    const layer: IOcrStructuredPageLayer = {
        rasterWidthPx: raster.width,
        rasterHeightPx: raster.height,
        ...(raster.renderedWidthPx !== undefined && raster.renderedHeightPx !== undefined
            ? { renderedWidthPx: raster.renderedWidthPx, renderedHeightPx: raster.renderedHeightPx }
            : {}),
        ...(raster.preprocessInverse ? { preprocessInverse: raster.preprocessInverse } : {}),
        blocks,
    };
    return filterOcrLayerPaintedWords(layer, excludeBoxes);
}

/** Builds a page layer, drops words overlapping painted text, and enforces the serialized byte ceiling. */
export function buildValidatedOcrPageLayer(
    pages: readonly IHocrPage[],
    raster: IOcrLayerRaster,
    edits?: ReadonlyMap<number, string>,
    excludeBoxes?: readonly TPdfOcrNormalizedBox[],
): IOcrStructuredPageLayer {
    const layer = buildOcrPageLayer(pages, raster, edits, excludeBoxes);
    encodeOcrStructuredPageLayer(layer);
    return layer;
}

function unionOf(boxes: readonly THocrBox[]): THocrBox {
    return boxes.reduce<THocrBox>(
        (union, box) => [Math.min(union[0], box[0]), Math.min(union[1], box[1]), Math.max(union[2], box[2]), Math.max(union[3], box[3])],
        [Infinity, Infinity, -Infinity, -Infinity],
    );
}

/** Every word of the layer, in recognition order. */
export function ocrPageLayerWords(layer: IOcrStructuredPageLayer) {
    return layer.blocks.flatMap((block) => block.lines.flatMap((line) => line.words));
}

/** The layer's text: each line's words with spaces where `spaceAfter` holds, separated by line breaks. */
export function ocrPageLayerText(layer: IOcrStructuredPageLayer) {
    return layer.blocks
        .flatMap((block) =>
            block.lines.map((line) =>
                line.words
                    .map((word) => (word.spaceAfter ? `${word.text} ` : word.text))
                    .join('')
                    .trimEnd(),
            ),
        )
        .join('\n');
}
