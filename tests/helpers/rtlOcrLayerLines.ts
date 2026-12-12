import type { IPdfOcrLayerLine } from '@contracts/pdfOcrTextVisibility';

/**
 * A layer line as evb-pdf-page-ops reads it: `left` is the origin of the
 * line's first word and `right` that of its last. The writer mirrors a
 * right-to-left word and puts its origin at the word's right edge, so a
 * Hebrew line has `left > right`, and a one-word line `left === right`.
 */
function line(block: number, text: string, left: number, right: number, baseline: number): IPdfOcrLayerLine {
    return { block, text, left, right, baseline, size: 30 };
}

/**
 * A Hebrew page as Tesseract reads it: a title across the page, then the
 * right column, then the left. The right column holds three paragraphs: the
 * first ends with a short one-word line, the third is indented from the
 * right, and the first quotes a Latin catalogue code.
 */
export const RTL_TWO_COLUMN_PAGE: IPdfOcrLayerLine[] = [
    line(0, 'כותרת ראשית של העמוד כולו', 900, 150, 980),
    line(1, 'שורה ראשונה של הפסקה', 950, 600, 900),
    line(1, 'הפסקה ממשיכה (ABC-123) כאן', 950, 580, 860),
    line(1, 'וגומרת', 950, 950, 820),
    line(1, 'פסקה שנייה מתחילה כאן', 950, 600, 780),
    line(1, 'וממשיכה עד הסוף', 950, 620, 740),
    line(1, 'פסקה שלישית מוזחת', 900, 600, 700),
    line(2, 'טור שמאלי שורה אחת', 450, 100, 900),
    line(2, 'טור שמאלי שורה שתיים', 450, 110, 860),
    line(2, 'טור שמאלי שורה שלוש', 450, 120, 820),
];

export const RTL_TWO_COLUMN_PARAGRAPHS = {
    title: 'כותרת ראשית של העמוד כולו',
    right: ['שורה ראשונה של הפסקה הפסקה ממשיכה (ABC-123) כאן וגומרת', 'פסקה שנייה מתחילה כאן וממשיכה עד הסוף', 'פסקה שלישית מוזחת'],
    left: ['טור שמאלי שורה אחת טור שמאלי שורה שתיים טור שמאלי שורה שלוש'],
};

/** A bilingual page: an English column on the left and a shorter Hebrew one on the right. */
export const MIXED_COLUMN_PAGE: IPdfOcrLayerLine[] = [
    line(0, 'The English translation runs down', 50, 400, 900),
    line(0, 'the left column of the page and', 50, 410, 860),
    line(0, 'keeps going for a while longer.', 50, 380, 820),
    line(1, 'הטקסט העברי בטור הימני', 950, 620, 900),
    line(1, 'ממשיך בשורה השנייה', 950, 640, 860),
    line(1, 'ומסתיים בשלישית', 950, 680, 820),
];

export const MIXED_COLUMN_PARAGRAPHS = {
    english: ['The English translation runs down the left column of the page and keeps going for a while longer.'],
    hebrew: ['הטקסט העברי בטור הימני ממשיך בשורה השנייה ומסתיים בשלישית'],
};
