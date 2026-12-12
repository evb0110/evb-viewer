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

/**
 * The native pass owns layout. Only use one-to-one agreements on word
 * position, never a reduced line's segmentation, ordering or baseline.
 */
export function applySyriacReread(page: IHocrPage, alternate: IHocrPage) {
    const sx = page.width / alternate.width;
    const sy = page.height / alternate.height;
    const candidates = alternate.blocks
        .flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines.flatMap((line) => line.words)))
        .filter((word) => word.confidence >= 75 && SYRIAC_LETTER.test(word.text))
        .map((word): IHocrTextWord => {
            const [x, y, end, bottom] = word.box;
            return { ...word, box: [x * sx, y * sy, end * sx, bottom * sy] };
        });
    for (const line of bodyLines(page)) {
        const row = candidates.filter(({ box }) => box[1] < line.box[3] && box[3] > line.box[1]);
        line.words = line.words.map((_, index, words) => rereadWord(words, index, row));
    }
}
