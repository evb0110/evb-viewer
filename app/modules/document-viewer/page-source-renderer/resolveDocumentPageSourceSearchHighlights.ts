import type { IOcrWord } from '@contracts/shared';
import type { TOcrIndexRotation } from '@contracts/ocrIndex';
import type { IDocumentSearchMatch } from '@app/modules/document-viewer/search/documentSearch';

export interface IDocumentPageSourceSearchHighlight {
    current: boolean;
    key: string;
    matchIndex: number;
    resultIndex: number;
    word: IOcrWord;
    rect: {
        left: number;
        top: number;
        width: number;
        height: number;
    };
}

function isFinitePositive(value: number | undefined): value is number {
    return typeof value === 'number' && Number.isFinite(value) && value > 0;
}

function clampUnit(value: number) {
    return Math.min(1, Math.max(0, value));
}

function normalizeWordRect(word: IOcrWord, pageWidth: number, pageHeight: number, rotation: TOcrIndexRotation) {
    const rawLeft = word.x / pageWidth;
    const rawTop = word.y / pageHeight;
    const rawRight = (word.x + word.width) / pageWidth;
    const rawBottom = (word.y + word.height) / pageHeight;
    if (![rawLeft, rawTop, rawRight, rawBottom].every(Number.isFinite)) {
        return null;
    }

    const left = clampUnit(Math.min(rawLeft, rawRight));
    const top = clampUnit(Math.min(rawTop, rawBottom));
    const right = clampUnit(Math.max(rawLeft, rawRight));
    const bottom = clampUnit(Math.max(rawTop, rawBottom));
    const width = right - left;
    const height = bottom - top;
    if (width <= 0 || height <= 0) {
        return null;
    }

    switch (rotation) {
        case 90:
            return {
                left: 1 - bottom,
                top: left,
                width: height,
                height: width,
            };
        case 180:
            return {
                left: 1 - right,
                top: 1 - bottom,
                width,
                height,
            };
        case 270:
            return {
                left: top,
                top: 1 - right,
                width: height,
                height: width,
            };
        case 0:
            return {
                left,
                top,
                width,
                height,
            };
    }
}

export interface IDocumentPageSourceSearchMatchEntry {
    readonly result: IDocumentSearchMatch;
    readonly resultIndex: number;
}

function appendDocumentPageSourceSearchHighlights(
    highlights: IDocumentPageSourceSearchHighlight[],
    result: IDocumentSearchMatch,
    resultIndex: number,
    pageIndex: number,
    currentResultIndex: number,
) {
    const pageWidth = result.pageWidth;
    const pageHeight = result.pageHeight;
    const words = result.words;
    if (result.pageIndex !== pageIndex || !words || words.length === 0 || !isFinitePositive(pageWidth) || !isFinitePositive(pageHeight)) {
        return;
    }

    words.forEach((word, wordIndex) => {
        const rect = normalizeWordRect(word, pageWidth, pageHeight, result.rotation ?? 0);
        if (!rect) {
            return;
        }
        highlights.push({
            current: resultIndex === currentResultIndex,
            key: `${String(result.matchIndex)}:${String(wordIndex)}`,
            matchIndex: result.matchIndex,
            resultIndex,
            word,
            rect,
        });
    });
}

/** Builds scale-independent page overlays from pre-indexed search matches for a single page. */
export function resolveDocumentPageSourceSearchHighlightsForEntries(options: {
    currentResultIndex: number;
    pageNumber: number;
    entries: readonly IDocumentPageSourceSearchMatchEntry[];
}): IDocumentPageSourceSearchHighlight[] {
    const highlights: IDocumentPageSourceSearchHighlight[] = [];
    const pageIndex = options.pageNumber - 1;

    for (const entry of options.entries) {
        appendDocumentPageSourceSearchHighlights(highlights, entry.result, entry.resultIndex, pageIndex, options.currentResultIndex);
    }

    return highlights;
}

/** Builds scale-independent page overlays from search geometry owned by the workspace session. */
export function resolveDocumentPageSourceSearchHighlights(options: {
    currentResultIndex: number;
    pageNumber: number;
    results: readonly IDocumentSearchMatch[];
}): IDocumentPageSourceSearchHighlight[] {
    const highlights: IDocumentPageSourceSearchHighlight[] = [];
    const pageIndex = options.pageNumber - 1;

    options.results.forEach((result, resultIndex) => {
        appendDocumentPageSourceSearchHighlights(highlights, result, resultIndex, pageIndex, options.currentResultIndex);
    });

    return highlights;
}
