import {
    SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES,
    SEARCH_QUERY_MAX_LENGTH,
    SEARCH_REGEX_QUERY_MAX_LENGTH,
    SEARCH_REGEX_MAX_EXECUTION_MS,
} from '@contracts/search';
import { getErrorMessage } from '@contracts/getErrorMessage';
import type {
    IAssembledSearchablePageText,
    IPdfSearchUtf16Range,
    IResolvedSearchMatchOptions,
    ISearchMatchOptions,
    ISearchablePageTextItem,
    TPdfSearchUtf16Offset,
} from '@contracts/search';
import type { IOcrWord } from '@contracts/shared';
import { buildOcrTextLayerItemText, isLastOcrWordInLine } from '@contracts/ocrText';

const SEARCH_LINE_HYPHENATION = /\u00AD|-[\p{Zs}\t]*(?:\r\n?|\n)[\p{Zs}\t]*/gu;

function joinSearchLineHyphenation(text: string) {
    return text.replace(SEARCH_LINE_HYPHENATION, '');
}

/**
 * The text `assembleSearchablePageText` produces for a page read as one item,
 * without the per-character offset maps a caller that indexes only the text
 * would otherwise build and discard.
 */
export function normalizeSearchablePageText(text: string) {
    return collapseRepeatedPdfSearchPageText(joinSearchLineHyphenation(text));
}

const BIDI_FORMATTING_CONTROLS = /[\u200E\u200F\u202A-\u202E\u2066-\u2069]/gu;

/** A page's extracted text as search, the text catalog and export read it. */
export function normalizeExtractedPageText(text: string) {
    return normalizeSearchablePageText(text.replace(BIDI_FORMATTING_CONTROLS, '').trim());
}

export interface ISearchablePageTextSerializer {
    appendItem(item: Pick<ISearchablePageTextItem, 'text' | 'separatorAfter'>): {
        rawStart: number;
        leadingSpace: 0 | 1;
        rawEnd: number;
    };
    readonly rawLength: number;
    finishRaw(): string;
    finishNormalized(): string;
}

const SERIALIZER_CHUNK_FLUSH_SIZE = 256;

/**
 * Shared item-to-raw-text serializer used by both mapped assembly
 * (`assembleSearchablePageText` / `assembleSearchablePageTextItems`) and
 * bounded text-only streaming readers so separator insertion, combining-mark
 * attachment, and post-assembly normalization share one implementation.
 */
export function createSearchablePageTextSerializer(): ISearchablePageTextSerializer {
    const chunkParts: string[] = [];
    let rawText = '';
    let rawLength = 0;
    let last = '';

    const append = (value: string) => {
        if (value.length === 0) {
            return;
        }
        chunkParts.push(value);
        rawLength += value.length;
        last = value.at(-1) ?? '';
        if (chunkParts.length >= SERIALIZER_CHUNK_FLUSH_SIZE) {
            rawText += chunkParts.join('');
            chunkParts.length = 0;
        }
    };

    const flush = () => {
        if (chunkParts.length > 0) {
            rawText += chunkParts.join('');
            chunkParts.length = 0;
        }
        return rawText;
    };

    return {
        appendItem(item) {
            const rawStart = rawLength;
            let leadingSpace: 0 | 1 = 0;
            const first = item.text.at(0) ?? '';
            // A combining mark drawn as its own item belongs to the letter before it.
            if (last && first && !/\s/u.test(last) && !/^[\s\p{M}]/u.test(item.text)) {
                append(' ');
                leadingSpace = 1;
            }
            append(item.text);
            const separator = item.separatorAfter ?? 'none';
            if (separator === 'line' && (last !== '\n' || item.text.length === 0)) {
                append('\n');
            } else if (separator === 'space' && last && !/\s/u.test(last)) {
                append(' ');
            }
            return {
                rawStart,
                leadingSpace,
                rawEnd: rawLength,
            };
        },
        get rawLength() {
            return rawLength;
        },
        finishRaw() {
            return flush();
        },
        finishNormalized() {
            return normalizeSearchablePageText(flush());
        },
    };
}

/**
 * Joins the items into page text and finds the span each item owns in it,
 * from per-item boundaries rather than per-character maps. Both assembly
 * variants share it, so they apply one set of joining, hyphenation and
 * repeated-text rules.
 */
function assembleSearchablePageSpans(items: readonly ISearchablePageTextItem[]) {
    const serializer = createSearchablePageTextSerializer();
    // Item i starts at rawBoundaries[i] of the raw text; the last entry is its length.
    const rawBoundaries = new Int32Array(items.length + 1);
    const leadingSpaces = new Uint8Array(items.length);

    items.forEach((item, itemIndex) => {
        const { rawStart, leadingSpace } = serializer.appendItem(item);
        rawBoundaries[itemIndex] = rawStart;
        leadingSpaces[itemIndex] = leadingSpace;
    });
    rawBoundaries[items.length] = serializer.rawLength;

    const rawText = serializer.finishRaw();
    const joinedText = joinSearchLineHyphenation(rawText);
    // [start, end) pairs of the raw text that hyphenation joining removes.
    const removed: number[] = [];
    for (const match of rawText.matchAll(SEARCH_LINE_HYPHENATION)) {
        removed.push(match.index, match.index + match[0].length);
    }
    // Item i owns [boundaries[i], boundaries[i + 1]) of the joined text.
    const boundaries = new Int32Array(items.length + 1);
    let span = 0;
    let removedBefore = 0;
    for (let index = 0; index <= items.length; index += 1) {
        const rawOffset = rawBoundaries[index]!;
        while (span < removed.length && removed[span + 1]! <= rawOffset) {
            removedBefore += removed[span + 1]! - removed[span]!;
            span += 2;
        }
        const removedPartly = span < removed.length && removed[span]! < rawOffset ? rawOffset - removed[span]! : 0;
        boundaries[index] = rawOffset - removedBefore - removedPartly;
    }
    const ownerAt = (offset: number) => {
        let low = 0;
        let high = items.length - 1;
        while (low < high) {
            const middle = (low + high + 1) >> 1;
            if (boundaries[middle]! <= offset) {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        return low;
    };

    // A text layer drawn again in place repeats its first item's origin; an
    // identical line further down the page does not, and stays searchable.
    const firstOrigin = joinedText.length > 0 ? items[ownerAt(0)]?.origin : undefined;
    const text = collapseRepeatedPdfSearchPageText(joinedText, (copyStart) => {
        const copyOrigin = items[ownerAt(copyStart)]?.origin;
        return !firstOrigin || !copyOrigin || (copyOrigin.x === firstOrigin.x && copyOrigin.y === firstOrigin.y);
    });
    const itemOffsets = items.map((_item, itemIndex) => {
        const startOffset = boundaries[itemIndex]!;
        const endOffset = Math.min(boundaries[itemIndex + 1]!, text.length);
        return startOffset < endOffset
            ? {
                  itemIndex,
                  startOffset,
                  endOffset,
              }
            : {
                  itemIndex,
                  startOffset: 0,
                  endOffset: 0,
              };
    });

    return {
        text,
        itemOffsets,
        leadingSpaces,
        rawBoundaries,
        removed,
    };
}

/**
 * The page text and each item's span in it, for callers that never map a
 * character back to its item text: no per-character map is built.
 */
export function assembleSearchablePageTextItems(
    items: readonly ISearchablePageTextItem[],
): Pick<IAssembledSearchablePageText, 'text' | 'itemOffsets'> {
    const { text, itemOffsets } = assembleSearchablePageSpans(items);
    return {
        text,
        itemOffsets,
    };
}

/** The page text with each character's range in the concatenated item texts. */
export function assembleSearchablePageText(items: readonly ISearchablePageTextItem[]): IAssembledSearchablePageText {
    const assembled = assembleSearchablePageSpans(items);
    const { leadingSpaces, rawBoundaries, removed, text } = assembled;
    const sourceOffsets: IPdfSearchUtf16Range[] = [];
    let span = 0;
    let sourceCursor = 0;
    for (let itemIndex = 0; itemIndex < items.length && sourceOffsets.length < text.length; itemIndex += 1) {
        const textStart = rawBoundaries[itemIndex]! + leadingSpaces[itemIndex]!;
        const textLength = items[itemIndex]!.text.length;
        for (
            let rawOffset = rawBoundaries[itemIndex]!;
            rawOffset < rawBoundaries[itemIndex + 1]! && sourceOffsets.length < text.length;
            rawOffset += 1
        ) {
            while (span < removed.length && removed[span + 1]! <= rawOffset) {
                span += 2;
            }
            if (span < removed.length && removed[span]! <= rawOffset) {
                continue;
            }
            // A generated separator maps to the empty range where it was inserted.
            const textOffset = Math.min(Math.max(rawOffset - textStart, 0), textLength);
            const isItemText = rawOffset >= textStart && rawOffset < textStart + textLength;
            sourceOffsets.push({
                startOffset: sourceCursor + textOffset,
                endOffset: sourceCursor + textOffset + (isItemText ? 1 : 0),
            });
        }
        sourceCursor += textLength;
    }

    return {
        text,
        itemOffsets: assembled.itemOffsets,
        sourceOffsets,
    };
}

const MIN_REPEATED_PAGE_TEXT_SEGMENT_LENGTH = 48;
const MIN_TWO_COPY_PAGE_TEXT_SEGMENT_LENGTH = 160;
const MAX_REPEATED_PAGE_TEXT_COPIES = 16;

export function collapseRepeatedPdfSearchPageText(text: string, isCopyInPlace: (copyStart: number) => boolean = () => true) {
    const maxRepeatCount = Math.min(MAX_REPEATED_PAGE_TEXT_COPIES, Math.floor(text.length / MIN_REPEATED_PAGE_TEXT_SEGMENT_LENGTH));

    for (let repeatCount = maxRepeatCount; repeatCount >= 2; repeatCount -= 1) {
        if (text.length % repeatCount !== 0) {
            continue;
        }

        const segmentLength = text.length / repeatCount;
        const minSegmentLength = repeatCount === 2 ? MIN_TWO_COPY_PAGE_TEXT_SEGMENT_LENGTH : MIN_REPEATED_PAGE_TEXT_SEGMENT_LENGTH;
        if (segmentLength < minSegmentLength) {
            continue;
        }

        const firstSegment = text.slice(0, segmentLength);
        let copyStart = segmentLength;
        while (copyStart < text.length && text.startsWith(firstSegment, copyStart) && isCopyInPlace(copyStart)) {
            copyStart += segmentLength;
        }
        if (copyStart === text.length) {
            return firstSegment;
        }
    }

    return text;
}

export function buildOcrTextLayerIndexText(words: readonly IOcrWord[]) {
    return assembleSearchablePageTextItems(
        words.map((word, index) => ({
            text: buildOcrTextLayerItemText(word),
            separatorAfter: isLastOcrWordInLine(words, index) ? 'line' : 'none',
            origin: word,
        })),
    ).text;
}

// Each run of whitespace in a literal query matches any run of page whitespace.
function literalSearchPattern(query: string) {
    return query
        .split(/\p{White_Space}+/u)
        .map((part) => part.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
        .join(String.raw`\p{White_Space}+`);
}

export class SearchRegexLimitError extends Error {
    readonly code = 'SEARCH_REGEX_LIMIT';

    constructor(message: string) {
        super(message);
        this.name = 'SearchRegexLimitError';
    }
}

const SEARCH_WORD_CHARACTER_CLASS = "\\p{L}\\p{N}\\p{M}_'’";
// The regex dialect every shell searches with is the desktop matcher's
// (Rust `regex`) default: Unicode \d, \w, \s and \b, and . for any
// character but a line feed. JavaScript gives \d, \w and \b ASCII meanings
// and keeps . from \r, \u2028 and \u2029, so a query is translated first.
const UNICODE_REGEX_WORD = String.raw`\p{Alphabetic}\p{M}\p{Nd}\p{Pc}\p{Join_Control}`;
const UNICODE_REGEX_ESCAPES: Readonly<Record<string, string>> = {
    d: String.raw`\p{Nd}`,
    D: String.raw`\P{Nd}`,
    s: String.raw`\p{White_Space}`,
    S: String.raw`\P{White_Space}`,
    w: `[${UNICODE_REGEX_WORD}]`,
    W: `[^${UNICODE_REGEX_WORD}]`,
    b: `(?:(?<=[${UNICODE_REGEX_WORD}])(?![${UNICODE_REGEX_WORD}])|(?<![${UNICODE_REGEX_WORD}])(?=[${UNICODE_REGEX_WORD}]))`,
    B: `(?:(?<=[${UNICODE_REGEX_WORD}])(?=[${UNICODE_REGEX_WORD}])|(?<![${UNICODE_REGEX_WORD}])(?![${UNICODE_REGEX_WORD}]))`,
};

function toUnicodeSearchRegex(pattern: string) {
    let output = '';
    // A complemented member cannot be nested in a u-mode class. Keep the
    // positive sets it excludes and intersect them when the class ends.
    let classOpen = -1;
    let classComplements: string[] = [];
    for (let index = 0; index < pattern.length; index += 1) {
        const char = pattern[index]!;
        if (char === '\\' && index + 1 < pattern.length) {
            index += 1;
            const escape = pattern[index]!;
            let unicode = UNICODE_REGEX_ESCAPES[escape] ?? char + escape;
            if (escape === 'P' && pattern[index + 1] === '{') {
                const end = pattern.indexOf('}', index + 2);
                if (end >= 0) {
                    unicode = pattern.slice(index - 1, end + 1);
                    index = end;
                }
            }
            const complement = unicode.startsWith('\\P{') ? `\\p${unicode.slice(2)}` : escape === 'W' ? UNICODE_REGEX_WORD : undefined;
            if (complement !== undefined) {
                if (classOpen < 0) {
                    output += `[^${complement}]`;
                } else {
                    classComplements.push(complement);
                }
            } else if (classOpen < 0) {
                output += unicode;
            } else if (escape === 'b' || escape === 'B') {
                throw new Error(`Invalid search regex: \\${escape} is not supported inside a character class`);
            } else {
                output += escape === 'w' ? UNICODE_REGEX_WORD : unicode;
            }
            continue;
        }
        if (classOpen < 0 && char === '[') {
            classOpen = output.length;
        } else if (classOpen >= 0 && char === ']') {
            const negated = output[classOpen + 1] === '^';
            const source = output.slice(classOpen + (negated ? 2 : 1));
            const members = source ? `[${source}]` : '';
            const open = classOpen;
            classOpen = -1;
            if (classComplements.length > 0) {
                const excluded = `${members ? `(?!${members})` : ''}${classComplements.map((member) => `(?=[${member}])`).join('')}`;
                const replacement = `(?:${negated ? excluded : `(?!${excluded})`}[\\s\\S])`;
                classComplements = [];
                output = output.slice(0, open) + replacement;
                continue;
            }
        } else if (classOpen < 0 && char === '.') {
            output += '[^\\n]';
            continue;
        }
        output += classOpen >= 0 && char === '^' && pattern[index - 1] !== '[' ? '\\^' : char;
    }
    return output;
}
const SEARCH_CJK_SCRIPT_PATTERN = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u;

function applyWholeWordBoundary(pattern: string) {
    return `(?<![${SEARCH_WORD_CHARACTER_CLASS}])(?:${pattern})(?![${SEARCH_WORD_CHARACTER_CLASS}])`;
}

export function buildPdfSearchRegex(query: string, options: IResolvedSearchMatchOptions) {
    if (options.useRegex) {
        assertSafePdfSearchRegex(query, options);
    }
    const basePattern = options.useRegex ? toUnicodeSearchRegex(query) : literalSearchPattern(query);
    const useBoundary = options.wholeWord && (options.useRegex || !SEARCH_CJK_SCRIPT_PATTERN.test(query));
    return new RegExp(useBoundary ? applyWholeWordBoundary(basePattern) : basePattern, options.matchCase ? 'gu' : 'giu');
}

interface IRegexGroupSafety {
    hasAlternation: boolean;
    hasQuantifier: boolean;
}

interface IClosedRegexGroupSafety extends IRegexGroupSafety {
    endIndex: number;
}

const MAX_REGEX_QUANTIFIERS = 3;

function isRegexQuantifierAt(pattern: string, index: number) {
    const char = pattern[index];
    if (char === '*' || char === '+' || char === '?') {
        return true;
    }

    if (char !== '{') {
        return false;
    }

    const closeIndex = pattern.indexOf('}', index + 1);
    if (closeIndex < 0) {
        return false;
    }

    return /^\{\d*(?:,\d*)?\}$/u.test(pattern.slice(index, closeIndex + 1));
}

function getRegexQuantifierEnd(pattern: string, index: number) {
    if (pattern[index] !== '{') {
        return index;
    }
    return pattern.indexOf('}', index + 1);
}

function getRegexAtomBefore(pattern: string, quantifierIndex: number) {
    const endIndex = quantifierIndex - 1;
    if (endIndex < 0) {
        return null;
    }

    const end = pattern[endIndex];
    if (end === ')') {
        let depth = 0;
        for (let index = endIndex; index >= 0; index -= 1) {
            const char = pattern[index];
            if (char === ')' && pattern[index - 1] !== '\\') {
                depth += 1;
            } else if (char === '(' && pattern[index - 1] !== '\\') {
                depth -= 1;
                if (depth === 0) {
                    return {
                        startIndex: index,
                        source: pattern.slice(index, quantifierIndex),
                    };
                }
            }
        }
        return null;
    }

    if (end === ']') {
        for (let index = endIndex - 1; index >= 0; index -= 1) {
            if (pattern[index] === '[' && pattern[index - 1] !== '\\') {
                return {
                    startIndex: index,
                    source: pattern.slice(index, quantifierIndex),
                };
            }
        }
        return null;
    }

    const startIndex = pattern[endIndex - 1] === '\\' ? endIndex - 1 : endIndex;
    return {
        startIndex,
        source: pattern.slice(startIndex, quantifierIndex),
    };
}

function isUnsafeSearchRegexPattern(pattern: string) {
    if (/\\(?:[1-9]\d*|k<[^>]+>)/u.test(pattern)) {
        return true;
    }

    if (/\(\?(?:[=!]|<[=!])/u.test(pattern)) {
        return true;
    }

    const stack: IRegexGroupSafety[] = [];
    let lastClosedGroup: IClosedRegexGroupSafety | null = null;
    let escaped = false;
    let inCharacterClass = false;
    let quantifierCount = 0;
    let previousQuantifiedAtom: {
        startIndex: number;
        source: string;
    } | null = null;
    let previousQuantifierEnd = -1;

    for (let index = 0; index < pattern.length; index += 1) {
        const char = pattern[index];

        if (escaped) {
            escaped = false;
            lastClosedGroup = null;
            continue;
        }

        if (char === '\\') {
            escaped = true;
            lastClosedGroup = null;
            continue;
        }

        if (inCharacterClass) {
            if (char === ']') {
                inCharacterClass = false;
            }
            continue;
        }

        if (char === '[') {
            inCharacterClass = true;
            lastClosedGroup = null;
            continue;
        }
        if (char === '(') {
            stack.push({
                hasAlternation: false,
                hasQuantifier: false,
            });
            lastClosedGroup = null;
            continue;
        }
        if (char === ')') {
            const closedGroup = stack.pop();
            if (closedGroup) {
                const parentGroup = stack.at(-1);
                if (parentGroup) {
                    parentGroup.hasAlternation ||= closedGroup.hasAlternation;
                    parentGroup.hasQuantifier ||= closedGroup.hasQuantifier;
                }
                lastClosedGroup = {
                    ...closedGroup,
                    endIndex: index,
                };
            }
            continue;
        }
        if (char === '|') {
            const currentGroup = stack.at(-1);
            if (currentGroup) {
                currentGroup.hasAlternation = true;
            }
            lastClosedGroup = null;
            continue;
        }

        if (char === '?' && pattern[index - 1] === '(') {
            lastClosedGroup = null;
            continue;
        }
        if (isRegexQuantifierAt(pattern, index)) {
            quantifierCount += 1;
            if (quantifierCount > MAX_REGEX_QUANTIFIERS) {
                return true;
            }

            const atom = getRegexAtomBefore(pattern, index);
            if (atom && previousQuantifiedAtom && previousQuantifierEnd === atom.startIndex) {
                return true;
            }
            previousQuantifiedAtom = atom;
            previousQuantifierEnd = getRegexQuantifierEnd(pattern, index) + 1;

            if (lastClosedGroup && lastClosedGroup.endIndex === index - 1) {
                if (lastClosedGroup.hasAlternation || lastClosedGroup.hasQuantifier) {
                    return true;
                }
            }
            const currentGroup = stack.at(-1);
            if (currentGroup) {
                currentGroup.hasQuantifier = true;
            }
            lastClosedGroup = null;
            continue;
        }

        lastClosedGroup = null;
    }

    return false;
}

export function assertSafePdfSearchRegex(query: string, options: Pick<IResolvedSearchMatchOptions, 'matchCase' | 'wholeWord'>) {
    try {
        // Validate class syntax before complements are moved into branches.
        new RegExp(query, 'u');
        const unicodeQuery = toUnicodeSearchRegex(query);
        new RegExp(options.wholeWord ? applyWholeWordBoundary(unicodeQuery) : unicodeQuery, options.matchCase ? 'gu' : 'giu');
    } catch (error) {
        throw new Error(`Invalid search regex: ${error instanceof Error ? getErrorMessage(error) : 'pattern could not be compiled'}`, {
            cause: error,
        });
    }

    if (isUnsafeSearchRegexPattern(query)) {
        throw new SearchRegexLimitError('Invalid search regex: pattern is too complex for document search');
    }
}

function assertSearchQueryWithinLimit(query: string, useRegex: boolean) {
    const maxLength = useRegex ? SEARCH_REGEX_QUERY_MAX_LENGTH : SEARCH_QUERY_MAX_LENGTH;
    if (query.length > maxLength) {
        throw new Error(`Invalid search query: maximum length is ${maxLength} characters`);
    }
}

export function validateSearchQuery(query: string, options: ISearchMatchOptions) {
    const useRegex = options.useRegex === true;
    assertSearchQueryWithinLimit(query, useRegex);
    if (useRegex && query.length > 0) {
        assertSafePdfSearchRegex(query, {
            matchCase: Boolean(options.matchCase),
            wholeWord: Boolean(options.wholeWord),
        });
    }
}

const SEARCH_LIGATURE_FOLDS: Readonly<Record<string, string>> = {
    '\uFB00': 'ff',
    '\uFB01': 'fi',
    '\uFB02': 'fl',
    '\uFB03': 'ffi',
    '\uFB04': 'ffl',
    '\uFB05': 'st',
    '\uFB06': 'st',
    // Long s, as early printed books and their OCR spell it.
    '\u017F': 's',
    '\u2019': "'", // Typographic apostrophe; the left quote, ayin in transliteration, stays apart.
    '\u00AD': '', // Soft hyphen / broken-line marker; mirrors BROKEN_LINE in native/pdf-search/src/lib.rs.
};

interface INormalizedSearchText {
    text: string;
    sourceStarts: number[];
    sourceEnds: number[];
}

export class SearchTextBudgetError extends Error {
    constructor(actualBytes: number, maxBytes: number) {
        super(`normalized search text exceeds ${maxBytes} bytes (at least ${actualBytes} bytes)`);
        this.name = 'SearchTextBudgetError';
    }
}

function normalizedTextByteLength(text: string) {
    let bytes = 0;
    for (const character of text) {
        const point = character.codePointAt(0)!;
        bytes += point <= 0x7f ? 1 : point <= 0x7ff ? 2 : point <= 0xffff ? 3 : 4;
    }
    return bytes;
}

/**
 * Search normalization is deliberately narrower than NFKC: canonical Unicode
 * composition plus the presentation ligatures commonly emitted by PDF fonts
 * and long s.
 */
export function normalizeSearchText(text: string, maxOutputBytes = SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES) {
    let outputBytes = 0;
    const foldedParts: string[] = [];
    for (const character of text) {
        const folded = SEARCH_LIGATURE_FOLDS[character] ?? character;
        outputBytes += normalizedTextByteLength(folded);
        if (outputBytes > maxOutputBytes) {
            throw new SearchTextBudgetError(outputBytes, maxOutputBytes);
        }
        foldedParts.push(folded);
    }
    const normalized = foldedParts.join('').normalize('NFC');
    if (normalizedTextByteLength(normalized) > maxOutputBytes) {
        throw new SearchTextBudgetError(normalizedTextByteLength(normalized), maxOutputBytes);
    }
    return normalized;
}

/** Scripts whose vowel points, cantillation, harakat or accents a search may fold away, as a bit set. */
const SEARCH_MARK_SCRIPT = {
    hebrew: 1,
    arabic: 2,
    syriac: 4,
    greek: 8,
} as const;
const ALL_SEARCH_MARK_SCRIPTS = 15;
const SEARCH_COMBINING_MARK = /\p{M}/u;
const SEARCH_ASCII_ONLY = /^\p{ASCII}*$/u;
// Greek spacing accents such as `῍` are symbols, so their marks never fold.
const SEARCH_GREEK_LETTER = /^(?=\p{Alphabetic})\p{Script=Greek}$/u;

/**
 * The script a decomposed combining mark belongs to for folding: Hebrew points
 * and cantillation (not maqaf, paseq, sof pasuq or nun hafukha), Arabic
 * tashkil, Syriac vowels and points, or any mark on a Greek letter.
 */
function searchMarkScript(mark: string, base: string | undefined) {
    const point = mark.codePointAt(0)!;
    if ((point >= 0x0591 && point <= 0x05bd) || [0x05bf, 0x05c1, 0x05c2, 0x05c4, 0x05c5, 0x05c7].includes(point)) {
        return SEARCH_MARK_SCRIPT.hebrew;
    }
    if ((point >= 0x064b && point <= 0x065f) || point === 0x0670) {
        return SEARCH_MARK_SCRIPT.arabic;
    }
    if (point >= 0x0730 && point <= 0x074a) {
        return SEARCH_MARK_SCRIPT.syriac;
    }
    return base !== undefined && SEARCH_GREEK_LETTER.test(base) ? SEARCH_MARK_SCRIPT.greek : 0;
}

/**
 * The scripts a literal query folds: those it writes no marks in. A query that
 * writes a script's marks matches them faithfully.
 */
export function searchMarkFolds(query: string) {
    let base: string | undefined;
    let folds = ALL_SEARCH_MARK_SCRIPTS;
    for (const character of query.normalize('NFD')) {
        if (SEARCH_COMBINING_MARK.test(character)) {
            folds &= ~searchMarkScript(character, base);
        } else {
            base = character;
        }
    }
    return folds;
}

/**
 * Drops the combining marks of the `folds` scripts attached to a base
 * character, leaving the text composed. Latin and Cyrillic stay as written.
 * Mirrors `fold_search_marks` in `native/pdf-search/src/lib.rs`.
 */
export function foldSearchMarks(text: string, folds: number) {
    // ASCII has no decomposition and no combining marks, so it folds to itself.
    if (folds === 0 || SEARCH_ASCII_ONLY.test(text)) {
        return text;
    }
    let base: string | undefined;
    let folded = '';
    for (const character of text.normalize('NFD')) {
        if (!SEARCH_COMBINING_MARK.test(character)) {
            base = character;
        } else if (base !== undefined && (searchMarkScript(character, base) & folds) !== 0) {
            continue;
        }
        folded += character;
    }
    return folded.normalize('NFC');
}

function normalizeSearchTextWithOffsets(text: string, markFolds: number): INormalizedSearchText {
    const normalizedParts: string[] = [];
    const sourceStarts: number[] = [];
    const sourceEnds: number[] = [];
    // Include Hangul L+V(+T) and syllable+T before separating other starters.
    const compositionPattern = /(?:[\u1100-\u1112][\u1161-\u1175][\u11A8-\u11C2]?|[\uAC00-\uD7A3][\u11A8-\u11C2]|\P{M})\p{M}*|\p{M}+/gu;
    let normalizedBytes = 0;

    for (const { 0: source, index: sourceStart } of text.matchAll(compositionPattern)) {
        const sourceEnd = sourceStart + source.length;
        const normalized = foldSearchMarks(normalizeSearchText(source), markFolds);
        normalizedBytes += normalizedTextByteLength(normalized);
        if (normalizedBytes > SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES) {
            throw new SearchTextBudgetError(normalizedBytes, SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES);
        }
        normalizedParts.push(normalized);
        for (let index = 0; index < normalized.length; index += 1) {
            sourceStarts.push(normalized === source ? sourceStart + index : sourceStart);
            sourceEnds.push(normalized === source ? sourceStart + index + 1 : sourceEnd);
        }
    }

    return {
        text: normalizedParts.join(''),
        sourceStarts,
        sourceEnds,
    };
}

export function mapAssembledSearchablePageTextRange(
    assembled: IAssembledSearchablePageText,
    range: IPdfSearchUtf16Range,
): IPdfSearchUtf16Range | null {
    if (range.startOffset < 0 || range.endOffset <= range.startOffset || range.endOffset > assembled.text.length) {
        return null;
    }
    const start = assembled.sourceOffsets[range.startOffset];
    const end = assembled.sourceOffsets[range.endOffset - 1];
    return start && end
        ? {
              startOffset: start.startOffset,
              endOffset: end.endOffset,
          }
        : null;
}

export function findPdfSearchMatches(text: string, matcherOrQuery: RegExp | string, options?: ISearchMatchOptions) {
    return [...iteratePdfSearchMatches(text, matcherOrQuery, options)];
}

export function* iteratePdfSearchMatches(
    text: string,
    matcherOrQuery: RegExp | string,
    options?: ISearchMatchOptions,
    onMatchingStarted?: () => void,
) {
    if (matcherOrQuery instanceof RegExp && options?.useRegex === true) {
        assertSafePdfSearchRegex(matcherOrQuery.source, {
            matchCase: Boolean(options.matchCase),
            wholeWord: Boolean(options.wholeWord),
        });
    }
    let normalizedText: INormalizedSearchText | null = null;
    let sourceMatcher: RegExp;
    if (typeof matcherOrQuery === 'string') {
        // Accents are composed as in the page's text. Ligatures stay as typed in a pattern, where they are syntax.
        const query = options?.useRegex === true ? matcherOrQuery.normalize('NFC') : normalizeSearchText(matcherOrQuery);
        // A literal query folds the page's marks in the scripts it writes none in; a regex query matches as written.
        normalizedText = normalizeSearchTextWithOffsets(text, options?.useRegex === true ? 0 : searchMarkFolds(query));
        sourceMatcher = buildPdfSearchRegex(query, {
            matchCase: Boolean(options?.matchCase),
            wholeWord: Boolean(options?.wholeWord),
            useRegex: Boolean(options?.useRegex),
        });
    } else {
        sourceMatcher = matcherOrQuery;
    }
    const matcher = new RegExp(sourceMatcher.source, `${sourceMatcher.flags.replace('g', '')}g`);

    const matchedText = normalizedText?.text ?? text;
    onMatchingStarted?.();
    const regexDeadline = options?.useRegex === true ? Date.now() + (options.regexBudgetMs ?? SEARCH_REGEX_MAX_EXECUTION_MS) : null;
    for (;;) {
        if (regexDeadline !== null && Date.now() >= regexDeadline) {
            throw new SearchRegexLimitError(`Search regex exceeded the ${SEARCH_REGEX_MAX_EXECUTION_MS}ms page budget`);
        }
        const match = matcher.exec(matchedText);
        if (match === null) {
            break;
        }
        const value = match[0];
        if (value.length === 0) {
            // A `u` matcher reads whole code points, so a one-unit step from an
            // astral character would resume inside its surrogate pair.
            const astral = matcher.unicode && (matchedText.codePointAt(matcher.lastIndex) ?? 0) > 0xffff;
            matcher.lastIndex += astral ? 2 : 1;
            continue;
        }
        const normalizedEndOffset = match.index + value.length;
        yield {
            startOffset: normalizedText?.sourceStarts[match.index] ?? match.index,
            endOffset: normalizedText?.sourceEnds[normalizedEndOffset - 1] ?? normalizedEndOffset,
        } satisfies IPdfSearchUtf16Range;
    }
}

export function buildPdfSearchExcerpt(
    text: string,
    startOffset: TPdfSearchUtf16Offset,
    endOffset: TPdfSearchUtf16Offset,
    contextChars: number,
) {
    // Context boundaries round down to a code point, as the desktop excerpt
    // does, so a surrogate pair is never split. `prefix` reads the rounded
    // start, which reaches the text start when it keeps a leading pair whole.
    const excerptStart = roundDownToCodePoint(text, Math.max(0, startOffset - contextChars));
    const excerptEnd = Math.min(text.length, endOffset + contextChars);
    return {
        prefix: excerptStart > 0,
        suffix: excerptEnd < text.length,
        before: text.slice(excerptStart, startOffset).replace(/\s+/g, ' ').trimStart(),
        match: text.slice(startOffset, endOffset),
        after: text.slice(endOffset, roundDownToCodePoint(text, excerptEnd)).replace(/\s+/g, ' ').trimEnd(),
    };
}

function roundDownToCodePoint(text: string, offset: number) {
    const unit = text.charCodeAt(offset);
    const previous = text.charCodeAt(offset - 1);
    return unit >= 0xdc00 && unit <= 0xdfff && previous >= 0xd800 && previous <= 0xdbff ? offset - 1 : offset;
}

/** Hebrew, Syriac, Arabic and their presentation forms require logical-order text extraction. */
export function hasRightToLeftSearchText(text: string) {
    return /[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF]/u.test(text);
}
