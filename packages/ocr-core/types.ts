/**
 * Replaces the text of a recognized word, named by its place among the
 * page's words in hOCR order; the new text may be longer or hold spaces.
 */
export interface IOcrWordEdit {
    word: number;
    from: string;
    to: string;
}
