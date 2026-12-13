import type { IHocrPage, IHocrTextWord, THocrBox } from '@ocr-core/hocrReading';

const SYRIAC_LETTER = /(?=\p{L})\p{Script=Syriac}/u;

function bodyLines(page: IHocrPage) {
    return page.blocks
        .flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines))
        .filter(
            (line) =>
                line.direction === 'rtl' &&
                !line.textAngle &&
                (line.letterHeight ?? line.box[3] - line.box[1]) >= 28 &&
                line.words.filter((word) => word.confidence >= 75 && SYRIAC_LETTER.test(word.text)).length >= 3,
        );
}

/** Reserve the extra pass for substantial, uncertain text large enough to reduce. */
export function needsSyriacReread(page: IHocrPage) {
    // Bound the additional worker allocation, including for RGB input.
    if (page.width * page.height > 20_000_000) {
        return false;
    }
    const lines = bodyLines(page);
    return lines.length >= 2 && lines.some((line) => line.words.some((word) => word.confidence < 75));
}

function aligned(a: THocrBox, b: THocrBox) {
    const tolerance = Math.min(a[3] - a[1], b[3] - b[1], a[2] - a[0], b[2] - b[0]) / 3;
    return Math.abs(a[0] - b[0]) <= tolerance && Math.abs(a[2] - b[2]) <= tolerance && Math.abs(a[1] + a[3] - b[1] - b[3]) <= 2 * tolerance;
}

function rereadWord(words: readonly IHocrTextWord[], index: number, candidates: readonly IHocrTextWord[]) {
    const word = words[index]!;
    // Avoid overwriting numbers, apparatus or a well-read original.
    const weakLatin =
        word.confidence < 75 &&
        /^\p{Script=Latin}{2,}$/u.test(word.text) &&
        words[index - 1]?.direction !== 'ltr' &&
        words[index + 1]?.direction !== 'ltr';
    if (word.confidence >= 85 || (!SYRIAC_LETTER.test(word.text) && !weakLatin)) {
        return word;
    }
    const matches = candidates.filter((candidate) => aligned(word.box, candidate.box));
    const match = matches[0];
    if (!match || matches.length !== 1 || match.confidence < word.confidence + (weakLatin ? 5 : 10)) {
        return word;
    }
    return { ...match, box: word.box };
}

const SYRIAC_REREAD_MIN_PAD_PX = 32;
const SYRIAC_REREAD_MAX_CROP_AREA_RATIO = 0.85;

/** The full-page region a cropped Syriac reread covers, in native page pixels. */
export interface ISyriacRereadRegion {
    left: number;
    top: number;
    width: number;
    height: number;
}

/**
 * Padded bounding box around the Syriac body lines that `applySyriacReread`
 * inspects, so bilingual pages reread only the Syriac column instead of running
 * a second pass over the Latin column and discarding its words. Returns `null`
 * when cropping would keep nearly the whole page or no body lines qualify.
 */
export function resolveSyriacRereadCropBox(page: IHocrPage): [number, number, number, number] | null {
    if (page.width <= 0 || page.height <= 0) {
        return null;
    }
    const lines = bodyLines(page);
    if (lines.length < 2) {
        return null;
    }
    let minX = page.width;
    let minY = page.height;
    let maxX = 0;
    let maxY = 0;
    const heights: number[] = [];
    for (const line of lines) {
        minX = Math.min(minX, line.box[0]);
        minY = Math.min(minY, line.box[1]);
        maxX = Math.max(maxX, line.box[2]);
        maxY = Math.max(maxY, line.box[3]);
        const lineHeight = line.letterHeight ?? line.box[3] - line.box[1];
        if (lineHeight > 0) {
            heights.push(lineHeight);
        }
    }
    heights.sort((a, b) => a - b);
    const medianHeight = heights.length > 0 ? heights[Math.floor(heights.length / 2)]! : SYRIAC_REREAD_MIN_PAD_PX;
    const pad = Math.max(SYRIAC_REREAD_MIN_PAD_PX, Math.round(medianHeight * 1.5));
    const left = Math.max(0, Math.floor(minX) - pad);
    const top = Math.max(0, Math.floor(minY) - pad);
    const right = Math.min(page.width, Math.ceil(maxX) + pad);
    const bottom = Math.min(page.height, Math.ceil(maxY) + pad);
    const cropWidth = right - left;
    const cropHeight = bottom - top;
    if (cropWidth <= 0 || cropHeight <= 0) {
        return null;
    }
    if (cropWidth * cropHeight >= page.width * page.height * SYRIAC_REREAD_MAX_CROP_AREA_RATIO) {
        return null;
    }
    return [left, top, right, bottom];
}

/**
 * The native pass owns layout. Only use one-to-one agreements on word
 * position, never a reduced line's segmentation, ordering or baseline.
 */
export function applySyriacReread(page: IHocrPage, alternate: IHocrPage, region?: ISyriacRereadRegion) {
    if (alternate.width <= 0 || alternate.height <= 0) {
        return;
    }
    const leftOffset = region?.left ?? 0;
    const topOffset = region?.top ?? 0;
    const regionWidth = region?.width ?? page.width;
    const regionHeight = region?.height ?? page.height;
    const sx = regionWidth / alternate.width;
    const sy = regionHeight / alternate.height;
    const candidates = alternate.blocks
        .flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines.flatMap((line) => line.words)))
        .filter((word) => word.confidence >= 75 && SYRIAC_LETTER.test(word.text))
        .map((word): IHocrTextWord => {
            const [x, y, end, bottom] = word.box;
            return {
                ...word,
                box: [leftOffset + x * sx, topOffset + y * sy, leftOffset + end * sx, topOffset + bottom * sy],
            };
        });
    for (const line of bodyLines(page)) {
        const row = candidates.filter(({ box }) => box[1] < line.box[3] && box[3] > line.box[1]);
        line.words = line.words.map((_, index, words) => rereadWord(words, index, row));
    }
}
