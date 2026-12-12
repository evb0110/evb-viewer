const WORD_PATTERN = /[\p{L}\p{N}](?:[\p{L}\p{M}\p{N}]|[-./](?=[\p{L}\p{M}\p{N}]))*/gu;

/** @param {string} text */
export function ocrWordTokens(text) {
    return text.match(WORD_PATTERN) ?? [];
}

/** Numeric identifiers have the same boundaries as the exact retention check.
 * @param {string} text
 */
export function numericOcrTokens(text) {
    return [...new Set(ocrWordTokens(text.normalize('NFC')).filter((word) => /\p{Nd}/u.test(word)))];
}
