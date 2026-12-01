/**
 * A recognized word in Tesseract's own numbering: `ordinal` counts the page's
 * non-empty words, which is also the order of their text in Tesseract's PDF.
 */
export interface ITesseractWord {
    ordinal: number;
    /** `page-block-paragraph-line`, the same for every word of a line. */
    lineKey: string;
    text: string;
    /** Tesseract's `conf`, 0 to 100, truncated as the overlay reads it; null when the row has none. */
    confidence: number | null;
}

/** Replaces a word's text in Tesseract's PDF; the new text may be longer or hold spaces. */
export interface IOcrWordEdit {
    word: number;
    from: string;
    to: string;
}
