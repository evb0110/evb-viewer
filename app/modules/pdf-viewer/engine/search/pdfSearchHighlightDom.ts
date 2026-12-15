import {
    getHighlightMatchBoundsInSpan,
    getRelevantHighlightMatches,
    type IPdfSearchHighlightMatchRange,
} from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightMatchRange';
import { assembleSearchablePageText, findPdfSearchMatches, mapAssembledSearchablePageTextRange } from '@pdf-core';
import { restorePdfRtlItemTexts } from '@pdf-core/pdfTextItems';
import type { IAssembledSearchablePageText, IPdfSearchUtf16Range, ISearchMatchOptions } from '@contracts/search';
import type { IPdfTextContent } from '@app/types/pdfDocument';

export type TTextLayerRun =
    | {
          kind: 'span';
          span: HTMLSpanElement;
          textNode: Text | null;
          text: string;
          startOffset: number;
          endOffset: number;
      }
    | {
          kind: 'br';
          startOffset: number;
          endOffset: number;
      };

export type IHighlightMatchRange = IPdfSearchHighlightMatchRange;

export interface ITextLayerIndexCacheEntry {
    text: string;
    runs: TTextLayerRun[];
}

export interface ITextLayerTextMapping {
    textDivs: readonly HTMLElement[];
    textContentItemsStr: readonly string[];
    textContent?: Pick<IPdfTextContent, 'items' | 'styles'> | undefined;
}

const textLayerIndexCache = new WeakMap<HTMLElement, ITextLayerIndexCacheEntry>();
const textLayerTextMappingCache = new WeakMap<
    HTMLElement,
    {
        textBySpan: WeakMap<HTMLElement, string>;
        textDivs: readonly HTMLElement[];
        textContentItemsStr: readonly string[];
        textContent?: Pick<IPdfTextContent, 'items' | 'styles'> | undefined;
    }
>();

/** Returns the renderer's registered text mapping without creating another cache. */
export function getTextLayerTextMapping(textLayerDiv: HTMLElement): ITextLayerTextMapping | null {
    const mapping = textLayerTextMappingCache.get(textLayerDiv);
    return mapping
        ? {
              textDivs: mapping.textDivs,
              textContentItemsStr: mapping.textContentItemsStr,
              ...(mapping.textContent ? { textContent: mapping.textContent } : {}),
          }
        : null;
}

/**
 * The layer's runs as search text in logical order, with a separator between
 * runs. The extractor reverses the glyphs of a right-to-left run drawn in logical
 * order (EVB OCR text), so such runs are read back through the rules desktop's
 * search text uses. A run whose text changed maps as a whole to its span.
 */
function assembleLogicalTextLayerText(index: ITextLayerIndexCacheEntry): IAssembledSearchablePageText {
    const texts = restorePdfRtlItemTexts(
        index.runs.map((run) =>
            run.kind === 'br'
                ? {
                      text: '\n',
                      dir: 'ltr',
                  }
                : {
                      text: run.text,
                      dir: run.span.dir,
                      mirrored: Number.parseFloat(run.span.style.getPropertyValue('--scale-x')) < 0,
                  },
        ),
    );
    const layerRanges: IPdfSearchUtf16Range[] = [];
    const items = index.runs.flatMap((run, runIndex) => {
        const text = texts[runIndex]!;
        const original = run.kind === 'br' ? '\n' : run.text;
        for (let offset = 0; offset < text.length; offset += 1) {
            layerRanges.push(
                text === original
                    ? {
                          startOffset: run.startOffset + offset,
                          endOffset: run.startOffset + offset + 1,
                      }
                    : {
                          startOffset: run.startOffset,
                          endOffset: run.endOffset,
                      },
            );
        }
        return text ? [{ text }] : [];
    });
    const assembled = assembleSearchablePageText(items);
    return {
        ...assembled,
        sourceOffsets: assembled.sourceOffsets.map(({ startOffset, endOffset }) => {
            const layerOffset = layerRanges[startOffset]?.startOffset ?? index.text.length;
            return endOffset > startOffset
                ? layerRanges[startOffset]!
                : {
                      startOffset: layerOffset,
                      endOffset: layerOffset,
                  };
        }),
    };
}

/**
 * The same text without the separators assembly put between runs, for a word
 * split into positioned glyph spans.
 */
export function withoutGeneratedSeparators(assembled: IAssembledSearchablePageText): IAssembledSearchablePageText {
    const keptBefore = new Int32Array(assembled.text.length + 1);
    const parts: string[] = [];
    const sourceOffsets: IPdfSearchUtf16Range[] = [];
    assembled.sourceOffsets.forEach((range, offset) => {
        const kept = range.endOffset > range.startOffset;
        keptBefore[offset + 1] = keptBefore[offset]! + (kept ? 1 : 0);
        if (kept) {
            parts.push(assembled.text[offset]!);
            sourceOffsets.push(range);
        }
    });
    return {
        text: parts.join(''),
        itemOffsets: assembled.itemOffsets.map((item) => ({
            ...item,
            startOffset: keptBefore[item.startOffset] ?? 0,
            endOffset: keptBefore[item.endOffset] ?? 0,
        })),
        sourceOffsets,
    };
}

export function assembleTextLayerSearchText(
    index: ITextLayerIndexCacheEntry,
    query?: string,
    options?: ISearchMatchOptions,
    expectedPageMatchCount?: number,
): IAssembledSearchablePageText {
    const separated = assembleLogicalTextLayerText(index);
    if (query && !options?.useRegex) {
        try {
            const separatedMatchCount = findPdfSearchMatches(separated.text, query, options).length;
            if (separatedMatchCount > 0 && (expectedPageMatchCount === undefined || separatedMatchCount === expectedPageMatchCount)) {
                return separated;
            }
            // The text layer may split a word into positioned glyph spans. Preserve
            // their adjacency when inferred separators lose indexed occurrences.
            const contiguous = withoutGeneratedSeparators(separated);
            if (separatedMatchCount === 0) {
                return contiguous;
            }
            return findPdfSearchMatches(contiguous.text, query, options).length === expectedPageMatchCount ? contiguous : separated;
        } catch {
            // Invalid queries have no visual occurrences; the caller handles them.
        }
    }
    return separated;
}

function buildTextLayerIndex(textLayerDiv: HTMLElement): {
    text: string;
    runs: TTextLayerRun[];
} {
    const runs: TTextLayerRun[] = [];
    const textParts: string[] = [];
    const mappedTextBySpan = textLayerTextMappingCache.get(textLayerDiv)?.textBySpan;
    let offset = 0;

    function visit(node: Node) {
        if (node.nodeType !== Node.ELEMENT_NODE) {
            return;
        }

        const element = node as HTMLElement;

        if (element.tagName === 'BR') {
            runs.push({
                kind: 'br',
                startOffset: offset,
                endOffset: offset + 1,
            });
            textParts.push('\n');
            offset += 1;
            return;
        }

        if (element.tagName === 'SPAN' && (element.children.length === 0 || mappedTextBySpan?.has(element))) {
            const span = element;
            const text = mappedTextBySpan?.get(span) ?? span.textContent;
            const textNode = span.firstChild && span.firstChild.nodeType === Node.TEXT_NODE ? (span.firstChild as Text) : null;
            runs.push({
                kind: 'span',
                span,
                textNode,
                text,
                startOffset: offset,
                endOffset: offset + text.length,
            });
            textParts.push(text);
            offset += text.length;
            return;
        }

        for (const child of Array.from(element.childNodes)) {
            visit(child);
        }
    }

    for (const child of Array.from(textLayerDiv.childNodes)) {
        visit(child);
    }

    return {
        text: textParts.join(''),
        runs,
    };
}

function refreshTextLayerRunTextNodes(runs: TTextLayerRun[]) {
    for (const run of runs) {
        if (run.kind !== 'span') {
            continue;
        }

        run.textNode = run.span.firstChild && run.span.firstChild.nodeType === Node.TEXT_NODE ? (run.span.firstChild as Text) : null;
    }
}

export function getCachedTextLayerIndex(textLayerDiv: HTMLElement): ITextLayerIndexCacheEntry {
    const cachedEntry = textLayerIndexCache.get(textLayerDiv);

    if (cachedEntry) {
        refreshTextLayerRunTextNodes(cachedEntry.runs);
        return cachedEntry;
    }

    const builtIndex = buildTextLayerIndex(textLayerDiv);
    const cacheEntry: ITextLayerIndexCacheEntry = {
        text: builtIndex.text,
        runs: builtIndex.runs,
    };
    textLayerIndexCache.set(textLayerDiv, cacheEntry);
    return cacheEntry;
}

export interface ITextLayerSearchMatchRanges {
    readonly ranges: readonly Range[];
    readonly matchedText: string;
}

function resolveSpanTextBoundary(span: HTMLSpanElement, localOffset: number, preferEnd: boolean) {
    const textNodes: Text[] = [];
    const walker = document.createTreeWalker(span, NodeFilter.SHOW_TEXT);
    let node = walker.nextNode();
    while (node) {
        textNodes.push(node as Text);
        node = walker.nextNode();
    }
    if (textNodes.length === 0) {
        return null;
    }

    let remaining = localOffset;
    for (const textNode of textNodes) {
        if (remaining < textNode.length || (!preferEnd && remaining === 0)) {
            return {
                node: textNode,
                offset: Math.max(0, Math.min(textNode.length, remaining)),
            };
        }
        remaining -= textNode.length;
    }

    const lastTextNode = textNodes.at(-1);
    if (!lastTextNode) {
        return null;
    }
    return {
        node: lastTextNode,
        offset: lastTextNode.length,
    };
}

function createTextLayerRangeForSearchMatchFromIndex(
    index: ITextLayerIndexCacheEntry,
    assembled: IAssembledSearchablePageText,
    searchRange: IPdfSearchUtf16Range,
): Range | null {
    const mapped = mapAssembledSearchablePageTextRange(assembled, searchRange);
    if (!mapped) {
        return null;
    }

    let start: {
        node: Text;
        offset: number;
    } | null = null;
    let end: {
        node: Text;
        offset: number;
    } | null = null;
    for (const run of index.runs) {
        if (run.kind !== 'span') {
            continue;
        }
        if (!start && mapped.startOffset >= run.startOffset && mapped.startOffset < run.endOffset) {
            start = resolveSpanTextBoundary(run.span, mapped.startOffset - run.startOffset, false);
        }
        if (mapped.endOffset > run.startOffset && mapped.endOffset <= run.endOffset) {
            end = resolveSpanTextBoundary(run.span, mapped.endOffset - run.startOffset, true);
            break;
        }
    }
    if (!start || !end || (start.node === end.node && start.offset >= end.offset)) {
        return null;
    }

    const range = document.createRange();
    range.setStart(start.node, start.offset);
    range.setEnd(end.node, end.offset);
    return range;
}

/**
 * Build per-span DOM ranges for a search match so cross-line matches never
 * sweep across `<br role="presentation">` elements (whose static absolute
 * position sits at the top-left of the text layer).
 */
function createTextLayerRangesForSearchMatchFromIndex(
    index: ITextLayerIndexCacheEntry,
    assembled: IAssembledSearchablePageText,
    searchRange: IPdfSearchUtf16Range,
): ITextLayerSearchMatchRanges | null {
    const mapped = mapAssembledSearchablePageTextRange(assembled, searchRange);
    if (!mapped) {
        return null;
    }

    const ranges: Range[] = [];
    for (const run of index.runs) {
        if (run.kind !== 'span') {
            continue;
        }
        if (run.endOffset <= mapped.startOffset) {
            continue;
        }
        if (run.startOffset >= mapped.endOffset) {
            break;
        }
        const localStart = Math.max(0, mapped.startOffset - run.startOffset);
        const localEnd = Math.min(run.text.length, mapped.endOffset - run.startOffset);
        if (localEnd <= localStart) {
            continue;
        }
        const start = resolveSpanTextBoundary(run.span, localStart, false);
        const end = resolveSpanTextBoundary(run.span, localEnd, true);
        if (!start || !end || (start.node === end.node && start.offset >= end.offset)) {
            continue;
        }
        const range = document.createRange();
        range.setStart(start.node, start.offset);
        range.setEnd(end.node, end.offset);
        ranges.push(range);
    }

    if (ranges.length === 0) {
        return null;
    }

    return {
        ranges,
        matchedText: assembled.text.slice(searchRange.startOffset, searchRange.endOffset),
    };
}

function findSearchOccurrenceInTextLayer(
    textLayerDiv: HTMLElement,
    options: {
        text: string;
        pageMatchIndex?: number | undefined;
        searchQuery?: string | undefined;
        searchOptions?: ISearchMatchOptions | undefined;
        expectedPageMatchCount?: number | undefined;
    },
) {
    const index = getCachedTextLayerIndex(textLayerDiv);
    if (options.searchOptions?.useRegex) {
        return null;
    }
    const query = options.searchQuery ?? options.text;
    const assembled = assembleTextLayerSearchText(index, query, options.searchOptions, options.expectedPageMatchCount);
    if (!query) {
        return null;
    }

    let occurrences: ReturnType<typeof findPdfSearchMatches>;
    try {
        occurrences = findPdfSearchMatches(assembled.text, query, options.searchOptions);
    } catch {
        return null;
    }
    const expectedPageMatchCount = options.expectedPageMatchCount;
    if (
        typeof expectedPageMatchCount === 'number' &&
        Number.isSafeInteger(expectedPageMatchCount) &&
        expectedPageMatchCount >= 0 &&
        occurrences.length !== expectedPageMatchCount
    ) {
        return null;
    }
    const pageMatchIndex = options.pageMatchIndex;
    const occurrenceIndex = typeof pageMatchIndex === 'number' && Number.isSafeInteger(pageMatchIndex) ? pageMatchIndex : 0;
    const occurrence = occurrences[occurrenceIndex];
    if (!occurrence) {
        return null;
    }

    return {
        index,
        assembled,
        occurrence,
    };
}

/**
 * Convert a canonical PDF search range into a DOM Range in the rendered text
 * layer. The canonical search text may contain generated separators or
 * normalization changes, so map through the same assembly used by highlights.
 */
export function createTextLayerRangeForSearchMatch(textLayerDiv: HTMLElement, searchRange: IPdfSearchUtf16Range): Range | null {
    const index = getCachedTextLayerIndex(textLayerDiv);
    return createTextLayerRangeForSearchMatchFromIndex(index, assembleTextLayerSearchText(index), searchRange);
}

/**
 * Convert a canonical PDF search range into per-span DOM Ranges and the
 * assembled matched text for geometry resolution.
 */
export function createTextLayerRangesForSearchMatch(
    textLayerDiv: HTMLElement,
    searchRange: IPdfSearchUtf16Range,
): ITextLayerSearchMatchRanges | null {
    const index = getCachedTextLayerIndex(textLayerDiv);
    return createTextLayerRangesForSearchMatchFromIndex(index, assembleTextLayerSearchText(index), searchRange);
}

/**
 * Find a result in the rendered layer when the search index and text layer used
 * different whitespace or line-break extraction. The page-local result index
 * keeps duplicate occurrences tied to the clicked sidebar row.
 */
export function createTextLayerRangeForSearchOccurrence(
    textLayerDiv: HTMLElement,
    options: {
        text: string;
        pageMatchIndex?: number | undefined;
        searchQuery?: string | undefined;
        searchOptions?: ISearchMatchOptions | undefined;
        expectedPageMatchCount?: number | undefined;
    },
): Range | null {
    const found = findSearchOccurrenceInTextLayer(textLayerDiv, options);
    return found ? createTextLayerRangeForSearchMatchFromIndex(found.index, found.assembled, found.occurrence) : null;
}

/**
 * Find a page-local search occurrence and return per-span DOM Ranges along
 * with the assembled matched text.
 */
export function createTextLayerRangesForSearchOccurrence(
    textLayerDiv: HTMLElement,
    options: {
        text: string;
        pageMatchIndex?: number | undefined;
        searchQuery?: string | undefined;
        searchOptions?: ISearchMatchOptions | undefined;
        expectedPageMatchCount?: number | undefined;
    },
): ITextLayerSearchMatchRanges | null {
    const found = findSearchOccurrenceInTextLayer(textLayerDiv, options);
    return found ? createTextLayerRangesForSearchMatchFromIndex(found.index, found.assembled, found.occurrence) : null;
}

function normalizeContextSnippet(value: string, matchCase: boolean) {
    const collapsed = value.normalize('NFC').replace(/\p{White_Space}+/gu, '');
    return matchCase ? collapsed : collapsed.toLocaleLowerCase();
}

const MAX_LITERAL_FALLBACK_CANDIDATES = 64;

function findOverlappingLiteralOccurrences(
    text: string,
    query: string,
    searchOptions: ISearchMatchOptions,
): ReturnType<typeof findPdfSearchMatches> {
    const base = findPdfSearchMatches(text, query, searchOptions);
    if (base.length === 0 || base.length >= MAX_LITERAL_FALLBACK_CANDIDATES) {
        return base;
    }
    const seen = new Set(base.map((match) => `${match.startOffset}:${match.endOffset}`));
    const expanded = [...base];
    for (const match of base) {
        const spanLength = match.endOffset - match.startOffset;
        if (spanLength <= 1) {
            continue;
        }
        const windowEnd = Math.min(text.length, match.endOffset + spanLength * 2);
        for (
            let cursor = match.startOffset + 1;
            cursor < match.endOffset && expanded.length < MAX_LITERAL_FALLBACK_CANDIDATES;
            cursor += 1
        ) {
            const next = findPdfSearchMatches(text.slice(cursor, windowEnd), query, searchOptions)[0];
            if (!next) {
                break;
            }
            const startOffset = cursor + next.startOffset;
            if (startOffset >= match.endOffset) {
                break;
            }
            const endOffset = cursor + next.endOffset;
            const key = `${startOffset}:${endOffset}`;
            if (!seen.has(key)) {
                seen.add(key);
                expanded.push({
                    startOffset,
                    endOffset,
                });
            }
            cursor = startOffset;
        }
    }
    return expanded.sort((a, b) => a.startOffset - b.startOffset || a.endOffset - b.endOffset);
}

/**
 * Fallback for regex results whose canonical search offsets drifted from the
 * rendered text layer: locates the matched literal text without executing a
 * user regex on the main thread, and resolves only when unambiguous.
 */
export function createTextLayerRangesForUniqueLiteralSearchTarget(
    textLayerDiv: HTMLElement,
    options: {
        text: string;
        prefix?: string | undefined;
        suffix?: string | undefined;
        matchCase?: boolean | undefined;
    },
): ITextLayerSearchMatchRanges | null {
    if (!options.text) {
        return null;
    }
    const index = getCachedTextLayerIndex(textLayerDiv);
    const matchCase = options.matchCase ?? false;
    const searchOptions: ISearchMatchOptions = {
        matchCase,
        wholeWord: false,
        useRegex: false,
    };
    const assembled = assembleTextLayerSearchText(index, options.text, searchOptions);
    let occurrences: ReturnType<typeof findPdfSearchMatches>;
    try {
        occurrences = findOverlappingLiteralOccurrences(assembled.text, options.text, searchOptions);
    } catch {
        return null;
    }
    if (occurrences.length === 0) {
        return null;
    }
    if (occurrences.length === 1) {
        return createTextLayerRangesForSearchMatchFromIndex(index, assembled, occurrences[0]!);
    }

    const prefix = options.prefix ? normalizeContextSnippet(options.prefix, matchCase) : '';
    const suffix = options.suffix ? normalizeContextSnippet(options.suffix, matchCase) : '';
    if (!prefix && !suffix) {
        return null;
    }
    const contextWindow = Math.max(prefix.length, suffix.length, 32) * 3;
    const contextMatches = occurrences.filter((occurrence) => {
        if (prefix) {
            const before = normalizeContextSnippet(
                assembled.text.slice(Math.max(0, occurrence.startOffset - contextWindow), occurrence.startOffset),
                matchCase,
            );
            if (!before.endsWith(prefix)) {
                return false;
            }
        }
        if (suffix) {
            const after = normalizeContextSnippet(
                assembled.text.slice(occurrence.endOffset, Math.min(assembled.text.length, occurrence.endOffset + contextWindow)),
                matchCase,
            );
            if (!after.startsWith(suffix)) {
                return false;
            }
        }
        return true;
    });
    if (contextMatches.length !== 1) {
        return null;
    }
    return createTextLayerRangesForSearchMatchFromIndex(index, assembled, contextMatches[0]!);
}

export function clearTextLayerIndexCache(textLayerDiv: HTMLElement) {
    textLayerIndexCache.delete(textLayerDiv);
}

export function registerTextLayerTextMapping(textLayerDiv: HTMLElement, mapping: ITextLayerTextMapping) {
    const textBySpan = new WeakMap<HTMLElement, string>();

    mapping.textDivs.forEach((span, index) => {
        const text = mapping.textContentItemsStr[index];
        if (text !== undefined) {
            textBySpan.set(span, text);
        }
    });

    textLayerTextMappingCache.set(textLayerDiv, {
        textBySpan,
        textDivs: mapping.textDivs,
        textContentItemsStr: mapping.textContentItemsStr,
        ...(mapping.textContent ? { textContent: mapping.textContent } : {}),
    });
    clearTextLayerIndexCache(textLayerDiv);
}

export function clearTextLayerTextMapping(textLayerDiv: HTMLElement) {
    textLayerTextMappingCache.delete(textLayerDiv);
    clearTextLayerIndexCache(textLayerDiv);
}

export function resetTextLayerMappedText(textLayerDiv: HTMLElement) {
    const mapping = textLayerTextMappingCache.get(textLayerDiv);
    if (!mapping) {
        return false;
    }

    mapping.textDivs.forEach((span, index) => {
        const text = mapping.textContentItemsStr[index];
        if (text !== undefined && span.textContent !== text) {
            span.textContent = text;
        }
    });
    clearTextLayerIndexCache(textLayerDiv);
    return true;
}

export function buildRunMatchOverlaps(runs: TTextLayerRun[], matches: IHighlightMatchRange[]): IHighlightMatchRange[][] {
    const overlaps = Array.from({ length: runs.length }, () => [] as IHighlightMatchRange[]);

    if (runs.length === 0 || matches.length === 0) {
        return overlaps;
    }

    let runIndex = 0;

    for (const match of matches) {
        while (runIndex < runs.length) {
            const run = runs[runIndex];
            if (!run || run.endOffset > match.start) {
                break;
            }
            runIndex += 1;
        }

        if (runIndex >= runs.length) {
            break;
        }

        for (let i = runIndex; i < runs.length; i += 1) {
            const run = runs[i];
            if (!run) {
                continue;
            }
            if (run.startOffset >= match.end) {
                break;
            }

            if (run.kind !== 'span') {
                continue;
            }

            if (run.endOffset <= match.start) {
                continue;
            }

            const runOverlaps = overlaps[i];
            if (runOverlaps) {
                runOverlaps.push(match);
            }
        }
    }

    return overlaps;
}

function getPdfHighlightSegmentClass(run: Extract<TTextLayerRun, { kind: 'span' }>, match: IHighlightMatchRange) {
    const startsInRun = match.start >= run.startOffset && match.start < run.endOffset;
    const endsInRun = match.end > run.startOffset && match.end <= run.endOffset;

    if (startsInRun && endsInRun) {
        return '';
    }
    if (startsInRun) {
        return ' begin';
    }
    if (endsInRun) {
        return ' end';
    }
    return ' middle';
}

export function highlightTextRun(
    run: Extract<TTextLayerRun, { kind: 'span' }>,
    matches: IHighlightMatchRange[],
    highlightClass: string,
    highlightCurrentClass: string,
    precomputedMatches?: IHighlightMatchRange[],
): HTMLElement[] {
    const text = run.text;
    const relevantMatches = getRelevantHighlightMatches(text.length, run.startOffset, matches, precomputedMatches);

    if (relevantMatches.length === 0) {
        return [];
    }

    const highlightElements: HTMLElement[] = [];
    const fragmentNode = document.createDocumentFragment();
    let currentPos = 0;

    function appendPlainText(toOffset: number) {
        if (toOffset <= currentPos) {
            return;
        }

        fragmentNode.appendChild(document.createTextNode(text.slice(currentPos, toOffset)));
        currentPos = toOffset;
    }

    // Normalization can map distinct matches onto intersecting glyph ranges.
    // Split at their boundaries, with current paint taking priority, so every
    // source character is appended once even when matches overlap or coincide.
    const prioritized = relevantMatches.toSorted((a, b) => Number(b.isCurrent) - Number(a.isCurrent));
    const boundaries = [
        ...new Set(
            relevantMatches.flatMap((match) => {
                const { start, end } = getHighlightMatchBoundsInSpan(text.length, run.startOffset, match);
                return [start, end];
            }),
        ),
    ].sort((a, b) => a - b);
    for (let index = 1; index < boundaries.length; index += 1) {
        const matchStartInSpan = boundaries[index - 1]!;
        const matchEndInSpan = boundaries[index]!;
        const match = prioritized.find(
            (candidate) => candidate.start <= run.startOffset + matchStartInSpan && candidate.end >= run.startOffset + matchEndInSpan,
        );
        if (!match) {
            continue;
        }

        appendPlainText(matchStartInSpan);

        const highlight = document.createElement('span');
        highlight.className = match.isCurrent
            ? `${highlightClass} appended${getPdfHighlightSegmentClass(run, match)} ${highlightCurrentClass}`
            : `${highlightClass} appended${getPdfHighlightSegmentClass(run, match)}`;
        highlight.textContent = text.slice(matchStartInSpan, matchEndInSpan);
        fragmentNode.appendChild(highlight);
        highlightElements.push(highlight);
        currentPos = matchEndInSpan;
    }

    appendPlainText(text.length);
    run.span.replaceChildren(fragmentNode);
    run.textNode = run.span.firstChild && run.span.firstChild.nodeType === Node.TEXT_NODE ? (run.span.firstChild as Text) : null;

    return highlightElements;
}

export function clearDomHighlights(container: HTMLElement, highlightClass: string) {
    const highlights = container.getElementsByClassName(highlightClass);
    if (highlights.length === 0) {
        return;
    }

    const parentsToNormalize = new Set<Node>();

    while (highlights.length > 0) {
        const el = highlights[0];
        if (!el) {
            break;
        }

        const parent = el.parentNode;
        if (!parent) {
            el.remove();
            continue;
        }

        while (el.firstChild) {
            parent.insertBefore(el.firstChild, el);
        }
        parent.removeChild(el);
        parentsToNormalize.add(parent);
    }

    parentsToNormalize.forEach((parent) => parent.normalize());
}
