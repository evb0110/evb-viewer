// Firefox 115 ESR, the last Firefox for Windows 7, 8 and 8.1, has no
// Intl.Segmenter. Its fallback keeps combining marks, variation selectors,
// emoji modifiers, tag sequences, ZWJ emoji and flag pairs together. It does
// not join Indic conjuncts or decomposed Hangul jamo; Intl.Segmenter does.
const EXTEND = String.raw`[\p{M}\p{Emoji_Modifier}\uFE0E\uFE0F\u{E0020}-\u{E007F}]`;
const BASE = String.raw`[^\p{M}\p{Emoji_Modifier}\uFE0E\uFE0F\u{E0020}-\u{E007F}\u200D]`;
const FALLBACK_GRAPHEME = new RegExp(String.raw`\r\n|\p{RI}{2}|${BASE}${EXTEND}*(?:\u200D${BASE}${EXTEND}*)*|${EXTEND}+|\u200D`, 'gu');

const segmenter = typeof Intl.Segmenter === 'function' ? new Intl.Segmenter(undefined, { granularity: 'grapheme' }) : undefined;

/** User-perceived characters of `text`, in order; joined they equal `text`. */
export function splitGraphemes(text: string): string[] {
    if (segmenter) {
        return Array.from(segmenter.segment(text), ({ segment }) => segment);
    }
    return text.match(FALLBACK_GRAPHEME) ?? [];
}
