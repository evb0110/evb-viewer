import { LTR_STRONG_CHARACTER_RE, RTL_STRONG_CHARACTER_RE, strongTextDirection } from '@ocr-core/readOcrLayerLayout';

export type TDocxParagraphDirection = boolean | ((text: string) => boolean);

/** Resolve each paragraph independently so one RTL paragraph does not relabel a mixed document. */
export function resolveDocxParagraphDirection(text: string, fallbackRtl = false) {
    // Short Latin sigla at the start of a Semitic paragraph are inline labels.
    // Count letters, not marks or digits. Keep ordinary prose and citations
    // in their initial direction when the evidence is mixed.
    const direction = strongTextDirection(text);
    if (direction === 'ltr' && /^\s*\p{Script=Latin}{1,3}\s+\p{Script=Syriac}/u.test(text)) {
        const syriac = text.match(/(?=\p{L})\p{Script=Syriac}/gu)?.length ?? 0;
        if (syriac >= 12 && syriac > 3 * (text.match(/\p{Script=Latin}/gu)?.length ?? 0)) {
            return true;
        }
    }
    if (direction === 'ltr' && RTL_STRONG_CHARACTER_RE.test(text) && /^\s*\p{Lu}{1,4}[.)\]:]?\s+/u.test(text)) {
        let balance = 0;
        for (const letter of text) {
            if (RTL_STRONG_CHARACTER_RE.test(letter)) {
                balance++;
            } else if (LTR_STRONG_CHARACTER_RE.test(letter)) {
                balance--;
            }
        }
        return balance > 0;
    }
    return direction === null ? fallbackRtl && /\p{L}/u.test(text) : direction === 'rtl';
}
