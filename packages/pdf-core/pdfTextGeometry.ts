import type { IOcrWord } from '@contracts/shared';
import type { TOcrIndexRotation } from '@contracts/ocrIndex';

export interface IPdfPageViewBox {
    xMin: number;
    yMin: number;
    xMax: number;
    yMax: number;
    pageWidth: number;
    pageHeight: number;
    rotation: TOcrIndexRotation;
}

function finiteNumber(value: unknown, fallback = 0) {
    return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

function normalizePageRotation(value: unknown): TOcrIndexRotation {
    const finiteValue = finiteNumber(value, 0);
    const normalized = ((finiteValue % 360) + 360) % 360;
    return normalized === 90 || normalized === 180 || normalized === 270 ? normalized : 0;
}

export function getPdfPageViewBox(page: { view?: unknown; rotate?: unknown }): IPdfPageViewBox {
    const view = Array.isArray(page.view) || ArrayBuffer.isView(page.view) ? Array.from(page.view as ArrayLike<unknown>) : [];
    const xMin = finiteNumber(view[0], 0);
    const yMin = finiteNumber(view[1], 0);
    const xMax = finiteNumber(view[2], 0);
    const yMax = finiteNumber(view[3], 0);
    const pageWidth = Math.max(0, xMax - xMin);
    const pageHeight = Math.max(0, yMax - yMin);

    return {
        xMin,
        yMin,
        xMax,
        yMax,
        pageWidth,
        pageHeight,
        rotation: normalizePageRotation(page.rotate),
    };
}

/** Use a word's box only when the ordered words cover the full visible text, allowing whitespace. */
export function canAttachWordsToCanonicalText(canonicalText: string, words: readonly IOcrWord[]): boolean {
    if (words.length === 0 || canonicalText.length === 0) {
        return false;
    }
    let cursor = 0;
    const skipWhitespace = () => {
        while (cursor < canonicalText.length && /\s/u.test(canonicalText[cursor]!)) {
            cursor += 1;
        }
    };
    skipWhitespace();
    if (cursor >= canonicalText.length) {
        return false;
    }
    for (const word of words) {
        skipWhitespace();
        const wordText = word.text;
        if (wordText.length === 0 || !canonicalText.startsWith(wordText, cursor)) {
            return false;
        }
        cursor += wordText.length;
    }
    skipWhitespace();
    return cursor === canonicalText.length;
}
