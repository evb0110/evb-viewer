import type {
    IDocumentTextCatalogPage,
    IDocumentTextPageLayout,
    IDocumentTextTableCell,
    TDocumentTextDirection,
    TDocumentTextRegionKind,
} from '@contracts/documentTextCatalog';
import type { IPdfNativeMutationSet } from '@contracts/electronApiDocuments';
import { requirePageIndex } from '@contracts/pageNumbers';
import { resolveDocxParagraphDirection } from '@app/utils/docxParagraphDirection';
import type { TDocxTextPage } from '@app/utils/docxStreaming';

export type TReviewDirection = 'auto' | TDocumentTextDirection;
export interface IReviewParagraph {
    id: number;
    source: string;
    text: string;
    direction: TReviewDirection;
    kind?: TDocumentTextRegionKind;
}

export function joinTextLines(text: string) {
    return text
        .replace(/\r\n?/gu, '\n')
        .replace(/(\p{L})[-\u00ad][ \t]*\n[ \t]*(?=\p{Ll})/gu, '$1')
        .replace(/([^\n])[ \t]*\n(?![ \t]*\n)[ \t]*/gu, '$1 ')
        .trim();
}

export function paragraphDirection(paragraph: IReviewParagraph) {
    if (paragraph.direction !== 'auto') {
        return paragraph.direction;
    }
    return resolveDocxParagraphDirection(paragraph.text) ? 'rtl' : 'ltr';
}

function pageLayout(page: IDocumentTextCatalogPage): IDocumentTextPageLayout {
    if (page.layout?.regions.length) {
        return page.layout;
    }
    return { regions: [{ columns: [page.text.trim().split(/\r?\n\s*\r?\n/gu)], direction: 'ltr' }] };
}

// A grid and a flat reading order share the very same editable paragraphs.
// Column order is already logical, including for right-to-left regions.
export function createReviewLayout(page: IDocumentTextCatalogPage) {
    const paragraphs: IReviewParagraph[] = [];
    const regions = pageLayout(page).regions.map((region, id) => {
        function group(texts: readonly string[], index: number, cell?: IDocumentTextTableCell) {
            const items = texts.map((source) => {
                const paragraph: IReviewParagraph = {
                    id: paragraphs.length,
                    source,
                    text: source,
                    direction: 'auto',
                    ...(region.kind ? { kind: region.kind } : {}),
                };
                paragraphs.push(paragraph);
                return paragraph;
            });
            return { id: index, paragraphs: items, cell };
        }
        return {
            id,
            direction: region.direction,
            kind: region.kind,
            columns: region.table?.cols ?? region.columns.length,
            groups: region.table
                ? region.table.cells.map((cell, index) => group(cell.paragraphs, index, cell))
                : region.columns.map((texts, index) => group(texts, index)),
        };
    });
    return { paragraphs, regions };
}

export function reviewedPage(page: IDocumentTextCatalogPage, paragraphs: readonly IReviewParagraph[]): Exclude<TDocxTextPage, string> {
    const directions = new Map<readonly string[], Map<number, boolean>>();
    let cursor = 0;
    function review(texts: readonly string[]) {
        const overrides = new Map<number, boolean>();
        const values = texts.map((source, index) => {
            const paragraph = paragraphs[cursor++];
            if (!paragraph || paragraph.source !== source) {
                return source;
            }
            if (paragraph.direction !== 'auto') {
                overrides.set(index, paragraph.direction === 'rtl');
            }
            return joinTextLines(paragraph.text);
        });
        if (overrides.size) {
            directions.set(values, overrides);
        }
        return values;
    }
    const layout = {
        regions: pageLayout(page).regions.map((region) =>
            region.table
                ? {
                      ...region,
                      table: {
                          ...region.table,
                          cells: region.table.cells.map((cell) => ({ ...cell, paragraphs: review(cell.paragraphs) })),
                      },
                  }
                : { ...region, columns: region.columns.map(review) },
        ),
    };
    return { text: paragraphs.map((p) => p.text).join('\n\n'), layout, directions };
}

export function ocrCorrection(
    page: IDocumentTextCatalogPage,
    paragraphs: readonly IReviewParagraph[],
): IPdfNativeMutationSet['ocrCorrection'] {
    if (!page.layout) {
        return undefined;
    }
    const original = page.text.match(/\S+/gu) ?? [];
    const words: NonNullable<IPdfNativeMutationSet['ocrCorrection']>['words'] = [];
    let offset = 0;
    for (const { source, text } of paragraphs) {
        const before = source.match(/\S+/gu) ?? [];
        const after = text.match(/\S+/gu) ?? [];
        if (before.length !== after.length || source.replace(/\S+/gu, '#') !== text.replace(/\S+/gu, '#')) {
            return undefined;
        }
        for (const [i, word] of before.entries()) {
            if (original[offset] !== word) {
                return undefined;
            }
            const replacement = after[i]!;
            if (word !== replacement) {
                if (replacement.length > 4096 || /[\p{Cc}\p{Cs}\u{10000}-\u{10ffff}]/u.test(replacement)) {
                    return undefined;
                }
                words.push({ index: offset, before: word, after: replacement });
            }
            offset++;
        }
    }
    return words.length && offset === original.length ? { pageIndex: requirePageIndex(page.pageNumber - 1), words } : undefined;
}

interface ITextTokenSpan {
    readonly word: string;
    readonly start: number;
    readonly end: number;
}

interface IAlignedParagraphSpan {
    readonly paragraph: IReviewParagraph;
    readonly startToken: number;
    readonly endToken: number;
}

function tokenizeTextSpans(text: string): ITextTokenSpan[] {
    const tokens: ITextTokenSpan[] = [];
    for (const match of text.matchAll(/\S+/gu)) {
        tokens.push({ word: match[0], start: match.index, end: match.index + match[0].length });
    }
    return tokens;
}

function alignParagraphsSequentially(
    tokens: readonly ITextTokenSpan[],
    paragraphs: readonly IReviewParagraph[],
): IAlignedParagraphSpan[] | null {
    const aligned: IAlignedParagraphSpan[] = [];
    let cursor = 0;
    for (const paragraph of paragraphs) {
        const words = paragraph.source.match(/\S+/gu) ?? [];
        if (cursor + words.length > tokens.length) {
            return null;
        }
        for (let i = 0; i < words.length; i += 1) {
            if (tokens[cursor + i]!.word !== words[i]) {
                return null;
            }
        }
        aligned.push({ paragraph, startToken: cursor, endToken: cursor + words.length });
        cursor += words.length;
    }
    return cursor === tokens.length ? aligned : null;
}

function alignEditedParagraphs(tokens: readonly ITextTokenSpan[], paragraphs: readonly IReviewParagraph[]): IAlignedParagraphSpan[] | null {
    const edited = paragraphs.filter((paragraph) => paragraph.source !== paragraph.text);
    const aligned: IAlignedParagraphSpan[] = [];
    const claimed: [number, number][] = [];
    for (const paragraph of edited) {
        const words = paragraph.source.match(/\S+/gu) ?? [];
        if (words.length === 0) {
            return null;
        }
        const matches: number[] = [];
        for (let start = 0; start <= tokens.length - words.length; start += 1) {
            let matched = true;
            for (let i = 0; i < words.length; i += 1) {
                if (tokens[start + i]!.word !== words[i]) {
                    matched = false;
                    break;
                }
            }
            if (matched) {
                matches.push(start);
            }
        }
        if (matches.length !== 1) {
            return null;
        }
        const startToken = matches[0]!;
        const endToken = startToken + words.length;
        if (claimed.some(([from, to]) => startToken < to && endToken > from)) {
            return null;
        }
        claimed.push([startToken, endToken]);
        aligned.push({ paragraph, startToken, endToken });
    }
    return aligned;
}

function formatEditedSpan(pageText: string, spanTokens: readonly ITextTokenSpan[], paragraph: IReviewParagraph): string {
    if (spanTokens.length === 0) {
        return paragraph.text;
    }
    const spanStart = spanTokens[0]!.start;
    const spanEnd = spanTokens[spanTokens.length - 1]!.end;
    const before = paragraph.source.match(/\S+/gu) ?? [];
    const after = paragraph.text.match(/\S+/gu) ?? [];
    if (after.length === 0) {
        return '';
    }
    if (before.length === after.length && paragraph.source.replace(/\S+/gu, '#') === paragraph.text.replace(/\S+/gu, '#')) {
        let out = '';
        let cursor = spanStart;
        for (let i = 0; i < spanTokens.length; i += 1) {
            const token = spanTokens[i]!;
            out += pageText.slice(cursor, token.start) + after[i]!;
            cursor = token.end;
        }
        return out + pageText.slice(cursor, spanEnd);
    }
    // Preserve whitespace-only edits (such as added indentation or a removed line break),
    // explicit newlines, or custom spacing directly before reconstructing tokens.
    const sameWords = before.length === after.length && before.every((word, index) => word === after[index]);
    if (sameWords || /[\r\n]/u.test(paragraph.text) || paragraph.text !== after.join(' ')) {
        return paragraph.text;
    }
    let prefixLen = 0;
    const minLen = Math.min(before.length, after.length);
    while (prefixLen < minLen && before[prefixLen] === after[prefixLen]) {
        prefixLen += 1;
    }
    let suffixLen = 0;
    while (suffixLen < minLen - prefixLen && before[before.length - 1 - suffixLen] === after[after.length - 1 - suffixLen]) {
        suffixLen += 1;
    }
    const middle = after.slice(prefixLen, after.length - suffixLen);
    const prefixText = prefixLen > 0 ? pageText.slice(spanStart, spanTokens[prefixLen - 1]!.end) : '';
    const suffixStartIdx = before.length - suffixLen;
    const suffixText = suffixLen > 0 ? pageText.slice(spanTokens[suffixStartIdx]!.start, spanEnd) : '';
    if (middle.length === 0) {
        if (!prefixText) {
            return suffixText;
        }
        if (!suffixText) {
            return prefixText;
        }
        const removedSlice = pageText.slice(spanTokens[prefixLen - 1]!.end, spanTokens[suffixStartIdx]!.start);
        return `${prefixText}${removedSlice.includes('\n') ? '\n' : ' '}${suffixText}`;
    }
    const middleText = middle.join(' ');
    if (prefixText && suffixText && prefixLen === suffixStartIdx) {
        // Pure insertion between two adjacent tokens: keep their single original separator once.
        const originalGap = pageText.slice(spanTokens[prefixLen - 1]!.end, spanTokens[suffixStartIdx]!.start);
        return `${prefixText} ${middleText}${originalGap}${suffixText}`;
    }
    const parts: string[] = [];
    if (prefixText) {
        const gapAfterPrefix =
            prefixLen < spanTokens.length ? pageText.slice(spanTokens[prefixLen - 1]!.end, spanTokens[prefixLen]!.start) : ' ';
        parts.push(prefixText, gapAfterPrefix);
    }
    parts.push(middleText);
    if (suffixText) {
        const gapBeforeSuffix =
            suffixStartIdx > 0 ? pageText.slice(spanTokens[suffixStartIdx - 1]!.end, spanTokens[suffixStartIdx]!.start) : ' ';
        parts.push(gapBeforeSuffix, suffixText);
    }
    return parts.join('');
}

export function reviewLines(page: IDocumentTextCatalogPage, paragraphs: readonly IReviewParagraph[]) {
    if (paragraphs.every((p) => p.source === p.text)) {
        return page.text;
    }
    const tokens = tokenizeTextSpans(page.text);
    const aligned = alignParagraphsSequentially(tokens, paragraphs) ?? alignEditedParagraphs(tokens, paragraphs);
    if (!aligned) {
        return paragraphs.map((p) => p.text).join('\n\n');
    }
    const edits = aligned
        .filter(({ paragraph, startToken, endToken }) => paragraph.source !== paragraph.text && endToken > startToken)
        .sort((a, b) => a.startToken - b.startToken);
    if (edits.length === 0) {
        return page.text;
    }
    let out = '';
    let cursor = 0;
    for (const edit of edits) {
        const spanTokens = tokens.slice(edit.startToken, edit.endToken);
        const spanStart = spanTokens[0]!.start;
        const spanEnd = spanTokens[spanTokens.length - 1]!.end;
        out += page.text.slice(cursor, spanStart) + formatEditedSpan(page.text, spanTokens, edit.paragraph);
        cursor = spanEnd;
    }
    return out + page.text.slice(cursor);
}

export function formattedReviewText(paragraphs: readonly IReviewParagraph[]) {
    const body = document.createElement('div');
    for (const paragraph of paragraphs) {
        const element = document.createElement(paragraph.kind === 'heading' ? 'h2' : 'p');
        element.dir = paragraphDirection(paragraph);
        element.textContent = joinTextLines(paragraph.text);
        body.append(element);
    }
    return body.innerHTML;
}
