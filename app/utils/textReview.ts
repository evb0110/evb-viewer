import type {
    IDocumentTextCatalogPage,
    IDocumentTextPageLayout,
    IDocumentTextTableCell,
    TDocumentTextDirection,
    TDocumentTextRegionKind,
} from '@contracts/documentTextCatalog';
import type { IPdfNativeMutationSet } from '@contracts/electronApiDocuments';
import { requirePageIndex } from '@contracts/pageNumbers';
import { resolveDocxParagraphDirection, type TDocxTextPage } from '@app/utils/docxStreaming';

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

export function reviewLines(page: IDocumentTextCatalogPage, paragraphs: readonly IReviewParagraph[]) {
    if (paragraphs.every((p) => p.source === p.text)) {
        return page.text;
    }
    const correction = ocrCorrection(page, paragraphs);
    if (!correction) {
        return paragraphs.map((p) => p.text).join('\n\n');
    }
    const replacements = new Map(correction.words.map(({ index, after }) => [index, after]));
    let index = 0;
    return page.text.replace(/\S+/gu, (word) => replacements.get(index++) ?? word);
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
