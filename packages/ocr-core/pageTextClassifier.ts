import type { TOcrPageTextClassification, TOcrTextSupersessionPolicy } from '@contracts/electronApiOcr';
import type { IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';
import { getOcrLanguageScript, type TOcrLanguageScript } from '@contracts/ocrLanguages';

// Combining marks belong to the word they sit in: Hebrew points, Arabic
// harakat and Syriac vowels would otherwise split a vocalized word into
// single letters that read as fragments.
const OCR_TEXT_WORD_RE = /[\p{L}\p{N}\p{M}]+/gu;
const OCR_TEXT_BASE_CHARACTER_RE = /[\p{L}\p{N}]/gu;
const OCR_TEXT_SINGLE_CHARACTER_TOKEN_MAX_FRACTION = 0.6;
const OCR_TEXT_MINIMUM_LONG_TOKEN_COUNT = 2;
const OCR_TEXT_SHORT_PHRASE_MAX_TOKEN_COUNT = 2;
// Hybrid scanned pages that carry only a visible page number, running header,
// Bates stamp, or sparse patched footnote/formula alongside a raster body.
// Low-coverage (<45%) cropped scans require 1-bit monochrome scan evidence
// (`bitonalImageCoverage`) so ordinary born-digital pages with small or medium
// captioned photos stay `native-text`. Pages dominated by a large raster
// (>=45% coverage) with only sparse painted text (<=300 non-whitespace chars)
// are treated as OCR candidates (covering color/grayscale scans and full-page
// figure plates while keeping their painted caption/folio untouched); dense
// born-digital text (>300 chars) stays `native-text`.
const OCR_HYBRID_MINIMAL_TEXT_MIN_BITONAL_COVERAGE = 0.15;
const OCR_HYBRID_MINIMAL_TEXT_MAX_NON_WHITESPACE_CHARS = 40;
const OCR_HYBRID_SPARSE_TEXT_MIN_IMAGE_COVERAGE = 0.45;
const OCR_HYBRID_SPARSE_TEXT_MAX_NON_WHITESPACE_CHARS = 300;

// A letter written in the script: digits, marks and letters several scripts
// share, such as the Arabic tatweel, belong to none of them.
const OCR_SCRIPT_LETTER_PATTERNS: Record<TOcrLanguageScript, RegExp> = {
    latin: /(?=\p{L})\p{Script=Latin}/u,
    cyrillic: /(?=\p{L})\p{Script=Cyrillic}/u,
    greek: /(?=\p{L})\p{Script=Greek}/u,
    georgian: /(?=\p{L})\p{Script=Georgian}/u,
    hebrew: /(?=\p{L})\p{Script=Hebrew}/u,
    arabic: /(?=\p{L})\p{Script=Arabic}/u,
    syriac: /(?=\p{L})\p{Script=Syriac}/u,
};

/** Whether `text` holds a letter of `script`. */
export function hasOcrScriptLetter(text: string, script: TOcrLanguageScript) {
    return OCR_SCRIPT_LETTER_PATTERNS[script].test(text);
}

/**
 * Whether the text is written in a script OCR reads. A layer does not record
 * the language it was recognized in, so readable text in any offered script is
 * the layer's own: running Arabic over a document keeps its Hebrew pages.
 */
function isInOcrScript(text: string, languages: readonly string[] | undefined) {
    // Digits are script-neutral. A page containing only a page number, date,
    // or other numeric label is still valid selectable OCR regardless of the
    // selected language model.
    if (!/\p{L}/u.test(text)) {
        return true;
    }
    // An unrecognized model must not make the classifier reject otherwise
    // valid OCR in a script it does not know about yet.
    if (languages === undefined || !languages.some((code) => getOcrLanguageScript(code) !== undefined)) {
        return true;
    }
    return Object.values(OCR_SCRIPT_LETTER_PATTERNS).some((pattern) => pattern.test(text));
}

/**
 * Existing EVB generations are normally safe to retain, but a previous OCR
 * run can have produced only isolated glyph fragments. Presence of text is
 * not enough to call that layer selectable. Keep this conservative and apply
 * it only to EVB-owned OCR, so native authored text is never replaced by a
 * heuristic.
 */
function isLikelyUsableOcrText(text: string, languages?: readonly string[]) {
    const tokens = text.match(OCR_TEXT_WORD_RE) ?? [];
    if (tokens.length === 0 || !isInOcrScript(text, languages)) {
        return false;
    }
    // A token's length counts its letters and digits, not the marks on them,
    // so a mark with no letter under it is a fragment like a lone glyph.
    const baseLengths = tokens.map((token) => token.match(OCR_TEXT_BASE_CHARACTER_RE)?.length ?? 0);
    const singleCharacterTokens = baseLengths.filter((length) => length <= 1).length;
    const longTokens = baseLengths.filter((length) => length >= 3).length;
    // A numeric label stays usable beside loose marks; marks alone are not one.
    const numericOnly = baseLengths.some((length) => length > 0) && tokens.every((token) => /^[\p{N}\p{M}]+$/u.test(token));
    if (numericOnly) {
        return true;
    }
    const singleTokenIsMixedAlphaNumeric = tokens.length === 1 && /\p{L}/u.test(tokens[0]) && /\p{N}/u.test(tokens[0]);
    const shortPhraseHasMeaningfulWord = tokens.length <= OCR_TEXT_SHORT_PHRASE_MAX_TOKEN_COUNT && longTokens > 0;
    return (
        singleCharacterTokens / tokens.length < OCR_TEXT_SINGLE_CHARACTER_TOKEN_MAX_FRACTION &&
        !singleTokenIsMixedAlphaNumeric &&
        // A page can legitimately contain one isolated word, a short heading
        // such as “Глава 1”, or a numeric-only label. The two-long-token guard
        // is still useful for the multi-fragment garbage produced by a broken
        // OCR layer, but must not reject those valid short results.
        (longTokens >= OCR_TEXT_MINIMUM_LONG_TOKEN_COUNT || tokens.length === 1 || shortPhraseHasMeaningfulWord)
    );
}

function isScannedPageWithSparsePaintedText(extractedText: string, visibility: IPdfOcrPageTextVisibility | undefined) {
    if (visibility === undefined || !visibility.paintedText || visibility.hiddenText || visibility.uncertain !== null) {
        return false;
    }
    const nonWhitespaceLength = extractedText.replace(/\s+/gu, '').length;
    if (nonWhitespaceLength === 0) {
        return false;
    }
    return (
        (visibility.bitonalImageCoverage >= OCR_HYBRID_MINIMAL_TEXT_MIN_BITONAL_COVERAGE &&
            nonWhitespaceLength <= OCR_HYBRID_MINIMAL_TEXT_MAX_NON_WHITESPACE_CHARS) ||
        (visibility.imageCoverage >= OCR_HYBRID_SPARSE_TEXT_MIN_IMAGE_COVERAGE &&
            nonWhitespaceLength <= OCR_HYBRID_SPARSE_TEXT_MAX_NON_WHITESPACE_CHARS)
    );
}

/** The writer can identify a foreign hidden layer without decoding its glyphs. */
export function isForeignHiddenOnlyVisibility(visibility: IPdfOcrPageTextVisibility | undefined): boolean {
    return (
        visibility !== undefined &&
        !visibility.evbOcrLayer &&
        visibility.hiddenText &&
        !visibility.paintedText &&
        visibility.uncertain === null
    );
}

export function classifyOcrPageText(input: {
    extractedText: string;
    visibility?: IPdfOcrPageTextVisibility;
    languages?: readonly string[];
}): TOcrPageTextClassification {
    if (input.visibility?.evbOcrLayer) {
        // The writer reports legacy line-wide ActualText as hidden text to
        // repair, even when its Unicode reads well: its selection boxes do not.
        return !input.visibility.hiddenText && isLikelyUsableOcrText(input.extractedText, input.languages)
            ? 'evb-current-generation'
            : 'foreign-hidden-ocr';
    }
    if (input.extractedText.trim().length === 0) {
        return 'no-text';
    }
    const visibility = input.visibility;
    // Only hidden text the writer removes, and nothing else, is a foreign layer
    // OCR may replace; a scanned page carrying only sparse visible text (such
    // as a vector page number or footnote beside a body scan) still lacks text
    // for its scan and keeps its painted text untouched.
    if (isForeignHiddenOnlyVisibility(visibility)) {
        return 'foreign-hidden-ocr';
    }
    if (isScannedPageWithSparsePaintedText(input.extractedText, visibility)) {
        return 'no-text';
    }
    return 'native-text';
}

export function shouldOcrClassifiedPage(classification: TOcrPageTextClassification, policy: TOcrTextSupersessionPolicy) {
    if (classification === 'no-text') {
        return true;
    }
    if (classification === 'evb-current-generation') {
        return policy === 'replace-evb' || policy === 'replace-all';
    }
    if (classification === 'foreign-hidden-ocr') {
        // A hidden-only text layer is not a usable selectable layer in the
        // viewer. Treat it like missing text so the default OCR flows can
        // repair documents that were given an unusable foreign OCR layer.
        return true;
    }
    return false;
}
