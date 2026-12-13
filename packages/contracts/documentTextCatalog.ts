import type { TPageNumber } from '@contracts/pageNumbers';
import { parsePageNumber } from '@contracts/pageNumbers';

import type { IOcrWord } from '@contracts/shared';
import { isOcrWord } from '@contracts/shared';
import { parseDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { OCR_MAX_TABLE_COLS, OCR_MAX_TABLE_ROWS, type TOcrHeadingLevel } from '@contracts/ocrStructuredPageLayer';
import { isOneOf, isRecord, isStringArray } from '@contracts/runtimeGuards';

export type TDocumentTextSource = 'pdf-native' | 'foreign-ocr' | 'evb-ocr';

export type TDocumentTextDirection = 'ltr' | 'rtl';

const DOCUMENT_TEXT_DIRECTIONS = ['ltr', 'rtl'] as const satisfies readonly TDocumentTextDirection[];

export const DOCUMENT_TEXT_REGION_KINDS = ['prose', 'heading', 'note', 'caption', 'header', 'footer', 'aside', 'table'] as const;
export type TDocumentTextRegionKind = (typeof DOCUMENT_TEXT_REGION_KINDS)[number];

export interface IDocumentTextTableCell {
    readonly row: number;
    readonly col: number;
    readonly rowSpan?: number;
    readonly colSpan?: number;
    readonly paragraphs: readonly string[];
    readonly direction?: TDocumentTextDirection;
}

export interface IDocumentTextTable {
    readonly rows: number;
    readonly cols: number;
    readonly cells: readonly IDocumentTextTableCell[];
}

/**
 * A run of a page's text: across the page, or set in columns, each a list of
 * paragraphs. Columns come in reading order, so a right-to-left region lists
 * its right column first; `direction` is how the region reads. Optional
 * semantic metadata (`kind`, `headingLevel`, `table`) lets DOCX export style
 * headings, notes, captions, running headers/footers, and structured tables
 * while leaving legacy plain-column consumers intact.
 */
export interface IDocumentTextRegion {
    readonly columns: ReadonlyArray<readonly string[]>;
    readonly direction: TDocumentTextDirection;
    readonly kind?: TDocumentTextRegionKind;
    readonly headingLevel?: TOcrHeadingLevel;
    readonly table?: IDocumentTextTable;
}

/**
 * How a page sets its text, read from where an EVB OCR layer places its
 * lines: its regions from top to bottom, each column's paragraphs joined
 * from its lines.
 */
export interface IDocumentTextPageLayout {
    readonly regions: readonly IDocumentTextRegion[];
}

export interface IDocumentTextCatalogPage {
    readonly pageNumber: TPageNumber;
    readonly text: string;
    readonly source: TDocumentTextSource;
    /** The reader declined this page. Its text is empty and the export is incomplete. */
    readonly textUnavailable?: true;
    /** Some glyphs on this page had no usable Unicode mapping and were omitted. */
    readonly incompleteText?: true;
    readonly words?: readonly IOcrWord[];
    readonly generation?: string;
    readonly render?: {
        readonly dpi: number;
        readonly imagePx: {
            readonly w: number;
            readonly h: number;
        };
    };
    readonly languages?: readonly string[];
    readonly layout?: IDocumentTextPageLayout;
    readonly contentDigest: string;
}

export interface IDocumentTextSnapshot {
    readonly documentRevision: TDocumentRevisionToken;
    readonly pageCount: number;
    readonly pages: readonly IDocumentTextCatalogPage[];
    readonly contentDigest: string;
}

/** A bounded page window used by streaming exports. The range is at most 64 pages. */
export interface IDocumentTextCatalogWindow {
    readonly documentRevision: TDocumentRevisionToken;
    readonly pageCount: number;
    readonly firstPage: number;
    readonly lastPage: number;
    readonly pages: readonly IDocumentTextCatalogPage[];
    readonly contentDigest: string;
}

export interface IDocumentOcrPageRange {
    readonly firstPage: number;
    readonly lastPage: number;
}

export interface IDocumentOcrAvailability {
    readonly documentRevision: TDocumentRevisionToken;
    readonly pageCount: number;
    /** Number of mapped pages, independent of how many ranges are returned. */
    readonly mappedPageCount?: number;
    /** Sorted, disjoint mapped-page ranges. */
    readonly pageRanges?: readonly IDocumentOcrPageRange[];
    /** False when the range list was capped and page probing is required. */
    readonly rangesComplete?: boolean;
    /** v3 wire compatibility. New producers must return pageRanges instead. */
    readonly pageNumbers?: readonly TPageNumber[];
}

export interface IDocumentOcrPageSnapshot {
    readonly documentRevision: TDocumentRevisionToken;
    readonly pageCount: number;
    readonly page: IDocumentTextCatalogPage | null;
}

export const MAX_DOCUMENT_TEXT_CATALOG_PAGE_WORDS = 100_000;
export const MAX_DOCUMENT_TEXT_CATALOG_PAGE_TEXT_LENGTH = 16 * 1024 * 1024;
export const MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH = 8 * 1024 * 1024;
export const MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES = 64;
export const MAX_DOCUMENT_TEXT_CATALOG_WINDOW_TOTAL_TEXT_LENGTH = 64 * 1024 * 1024;
export const MAX_DOCUMENT_OCR_AVAILABILITY_RANGES = 4_096;
const MAX_DOCUMENT_TEXT_PAGE_LAYOUT_REGIONS = 4_096;
const MAX_DOCUMENT_TEXT_REGION_COLUMNS = 8;

function isSafeIntInRange(value: unknown, min: number, max: number): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= min && value <= max;
}

function decodeDocumentTextTable(candidate: unknown): { table: IDocumentTextTable; textLength: number } | null {
    if (
        !isRecord(candidate) ||
        !isSafeIntInRange(candidate.rows, 1, OCR_MAX_TABLE_ROWS) ||
        !isSafeIntInRange(candidate.cols, 1, OCR_MAX_TABLE_COLS) ||
        !Array.isArray(candidate.cells) ||
        candidate.cells.length > candidate.rows * candidate.cols
    ) {
        return null;
    }
    const cells: IDocumentTextTableCell[] = [];
    let textLength = 0;
    for (const entry of candidate.cells) {
        if (
            !isRecord(entry) ||
            !isSafeIntInRange(entry.row, 0, candidate.rows - 1) ||
            !isSafeIntInRange(entry.col, 0, candidate.cols - 1) ||
            (entry.rowSpan !== undefined && !isSafeIntInRange(entry.rowSpan, 1, candidate.rows - entry.row)) ||
            (entry.colSpan !== undefined && !isSafeIntInRange(entry.colSpan, 1, candidate.cols - entry.col)) ||
            !isStringArray(entry.paragraphs) ||
            (entry.direction !== undefined && !isOneOf(DOCUMENT_TEXT_DIRECTIONS, entry.direction))
        ) {
            return null;
        }
        const paragraphs = [...entry.paragraphs];
        textLength += paragraphs.reduce((length, paragraph) => length + paragraph.length, 0);
        cells.push({
            row: entry.row,
            col: entry.col,
            ...(entry.rowSpan === undefined ? {} : { rowSpan: entry.rowSpan }),
            ...(entry.colSpan === undefined ? {} : { colSpan: entry.colSpan }),
            paragraphs,
            ...(entry.direction === undefined ? {} : { direction: entry.direction }),
        });
    }
    return {
        table: {
            rows: candidate.rows,
            cols: candidate.cols,
            cells,
        },
        textLength,
    };
}

function isHeadingLevel(value: unknown): value is TOcrHeadingLevel {
    return value === 1 || value === 2 || value === 3;
}

function decodeDocumentTextPageLayout(candidate: unknown): IDocumentTextPageLayout | null {
    if (!isRecord(candidate) || !Array.isArray(candidate.regions) || candidate.regions.length > MAX_DOCUMENT_TEXT_PAGE_LAYOUT_REGIONS) {
        return null;
    }
    const regions: IDocumentTextRegion[] = [];
    let textLength = 0;
    for (const region of candidate.regions) {
        if (
            !isRecord(region) ||
            !Array.isArray(region.columns) ||
            region.columns.length === 0 ||
            region.columns.length > MAX_DOCUMENT_TEXT_REGION_COLUMNS ||
            !region.columns.every(isStringArray) ||
            !isOneOf(DOCUMENT_TEXT_DIRECTIONS, region.direction) ||
            (region.kind !== undefined && !isOneOf(DOCUMENT_TEXT_REGION_KINDS, region.kind)) ||
            (region.headingLevel !== undefined && (region.kind !== 'heading' || !isHeadingLevel(region.headingLevel))) ||
            (region.table !== undefined && region.kind !== 'table')
        ) {
            return null;
        }
        const headingLevel = region.headingLevel;
        let decodedTable: IDocumentTextTable | undefined;
        if (region.table !== undefined) {
            const parsed = decodeDocumentTextTable(region.table);
            if (!parsed) {
                return null;
            }
            decodedTable = parsed.table;
            textLength += parsed.textLength;
        }
        const columns = region.columns.map((column) => [...column]);
        textLength += columns.flat().reduce((length, paragraph) => length + paragraph.length, 0);
        if (textLength > MAX_DOCUMENT_TEXT_CATALOG_PAGE_TEXT_LENGTH) {
            return null;
        }
        regions.push({
            columns,
            direction: region.direction,
            ...(region.kind === undefined ? {} : { kind: region.kind }),
            ...(headingLevel === undefined ? {} : { headingLevel }),
            ...(decodedTable === undefined ? {} : { table: decodedTable }),
        });
    }
    return { regions };
}

const DOCUMENT_TEXT_SOURCES = ['pdf-native', 'foreign-ocr', 'evb-ocr'] as const satisfies readonly TDocumentTextSource[];

function isPositiveFinite(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value) && value > 0;
}

function decodeDocumentTextCatalogPage(
    candidate: unknown,
    pageCount: number,
    pageNumbers?: Set<TPageNumber>,
): IDocumentTextCatalogPage | null {
    if (!isRecord(candidate)) {
        return null;
    }
    const pageNumber = typeof candidate.pageNumber === 'number' ? parsePageNumber(candidate.pageNumber, pageCount) : null;
    if (
        pageNumber === null ||
        pageNumbers?.has(pageNumber) === true ||
        typeof candidate.text !== 'string' ||
        (candidate.textUnavailable !== undefined &&
            (candidate.textUnavailable !== true ||
                candidate.text !== '' ||
                candidate.incompleteText !== undefined ||
                candidate.words !== undefined ||
                candidate.layout !== undefined)) ||
        (candidate.incompleteText !== undefined && (candidate.incompleteText !== true || candidate.text.trim().length === 0)) ||
        candidate.text.length > MAX_DOCUMENT_TEXT_CATALOG_PAGE_TEXT_LENGTH ||
        !isOneOf(DOCUMENT_TEXT_SOURCES, candidate.source) ||
        typeof candidate.contentDigest !== 'string' ||
        (candidate.generation !== undefined && typeof candidate.generation !== 'string') ||
        (candidate.words !== undefined &&
            (!Array.isArray(candidate.words) ||
                candidate.words.length > MAX_DOCUMENT_TEXT_CATALOG_PAGE_WORDS ||
                !candidate.words.every(isOcrWord))) ||
        (candidate.languages !== undefined &&
            (!isStringArray(candidate.languages) || candidate.languages.some((language) => language.length === 0)))
    ) {
        return null;
    }
    const layout = candidate.layout === undefined ? undefined : decodeDocumentTextPageLayout(candidate.layout);
    if (layout === null) {
        return null;
    }
    let render: IDocumentTextCatalogPage['render'];
    if (candidate.render !== undefined) {
        if (
            !isRecord(candidate.render) ||
            !isPositiveFinite(candidate.render.dpi) ||
            !isRecord(candidate.render.imagePx) ||
            !isPositiveFinite(candidate.render.imagePx.w) ||
            !isPositiveFinite(candidate.render.imagePx.h)
        ) {
            return null;
        }
        render = {
            dpi: candidate.render.dpi,
            imagePx: {
                w: candidate.render.imagePx.w,
                h: candidate.render.imagePx.h,
            },
        };
    }
    pageNumbers?.add(pageNumber);
    return {
        pageNumber,
        text: candidate.text,
        ...(candidate.textUnavailable === true ? { textUnavailable: true } : {}),
        ...(candidate.incompleteText === true ? { incompleteText: true } : {}),
        source: candidate.source,
        contentDigest: candidate.contentDigest,
        ...(candidate.words === undefined ? {} : { words: candidate.words }),
        ...(candidate.generation === undefined ? {} : { generation: candidate.generation }),
        ...(candidate.languages === undefined ? {} : { languages: [...candidate.languages] }),
        ...(render === undefined ? {} : { render }),
        ...(layout === undefined ? {} : { layout }),
    };
}

export function decodeDocumentTextCatalogWindow(value: unknown): IDocumentTextCatalogWindow | null {
    if (!isRecord(value)) {
        return null;
    }
    const documentRevision = parseDocumentRevisionToken(value.documentRevision);
    if (
        documentRevision === null ||
        typeof value.pageCount !== 'number' ||
        !Number.isSafeInteger(value.pageCount) ||
        value.pageCount < 0 ||
        typeof value.firstPage !== 'number' ||
        !Number.isSafeInteger(value.firstPage) ||
        value.firstPage < 1 ||
        typeof value.lastPage !== 'number' ||
        !Number.isSafeInteger(value.lastPage) ||
        value.lastPage < value.firstPage ||
        value.lastPage > value.pageCount ||
        value.lastPage - value.firstPage + 1 > MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES ||
        !Array.isArray(value.pages) ||
        typeof value.contentDigest !== 'string'
    ) {
        return null;
    }

    const pages: IDocumentTextCatalogPage[] = [];
    const pageNumbers = new Set<TPageNumber>();
    let totalTextLength = 0;
    for (const candidate of value.pages) {
        const page = decodeDocumentTextCatalogPage(candidate, value.pageCount, pageNumbers);
        if (!page || page.pageNumber < value.firstPage || page.pageNumber > value.lastPage) {
            return null;
        }
        totalTextLength += page.text.length;
        if (totalTextLength > MAX_DOCUMENT_TEXT_CATALOG_WINDOW_TOTAL_TEXT_LENGTH) {
            return null;
        }
        pages.push(page);
    }

    return {
        documentRevision,
        pageCount: value.pageCount,
        firstPage: value.firstPage,
        lastPage: value.lastPage,
        pages,
        contentDigest: value.contentDigest,
    };
}

export function decodeDocumentOcrAvailability(value: unknown): IDocumentOcrAvailability | null {
    if (!isRecord(value)) {
        return null;
    }
    const documentRevision = parseDocumentRevisionToken(value.documentRevision);
    if (documentRevision === null || typeof value.pageCount !== 'number' || !Number.isSafeInteger(value.pageCount) || value.pageCount < 0) {
        return null;
    }

    /* Keep the old v3 payload shape intact for older callers. */
    if (value.pageRanges === undefined && value.mappedPageCount === undefined && value.rangesComplete === undefined) {
        if (!Array.isArray(value.pageNumbers) || value.pageNumbers.length > value.pageCount) {
            return null;
        }
        const pageNumbers = new Set<TPageNumber>();
        for (const pageNumber of value.pageNumbers) {
            const parsedPageNumber = typeof pageNumber === 'number' ? parsePageNumber(pageNumber, value.pageCount) : null;
            if (parsedPageNumber === null || pageNumbers.has(parsedPageNumber)) {
                return null;
            }
            pageNumbers.add(parsedPageNumber);
        }
        return {
            documentRevision,
            pageCount: value.pageCount,
            pageNumbers: Array.from(pageNumbers),
        };
    }

    if (
        typeof value.mappedPageCount !== 'number' ||
        !Number.isSafeInteger(value.mappedPageCount) ||
        value.mappedPageCount < 0 ||
        value.mappedPageCount > value.pageCount ||
        !Array.isArray(value.pageRanges) ||
        value.pageRanges.length > MAX_DOCUMENT_OCR_AVAILABILITY_RANGES ||
        (value.rangesComplete !== undefined && typeof value.rangesComplete !== 'boolean')
    ) {
        return null;
    }
    const rangesComplete = value.rangesComplete ?? true;
    const pageRanges: IDocumentOcrPageRange[] = [];
    let coveredPageCount = 0;
    let previousLastPage = 0;
    for (const candidate of value.pageRanges) {
        if (
            !isRecord(candidate) ||
            typeof candidate.firstPage !== 'number' ||
            !Number.isSafeInteger(candidate.firstPage) ||
            candidate.firstPage < 1 ||
            candidate.firstPage > value.pageCount ||
            typeof candidate.lastPage !== 'number' ||
            !Number.isSafeInteger(candidate.lastPage) ||
            candidate.lastPage < candidate.firstPage ||
            candidate.lastPage > value.pageCount ||
            candidate.firstPage <= previousLastPage
        ) {
            return null;
        }
        coveredPageCount += candidate.lastPage - candidate.firstPage + 1;
        if (coveredPageCount > value.mappedPageCount) {
            return null;
        }
        pageRanges.push({
            firstPage: candidate.firstPage,
            lastPage: candidate.lastPage,
        });
        previousLastPage = candidate.lastPage;
    }
    if (rangesComplete && coveredPageCount !== value.mappedPageCount) {
        return null;
    }
    return {
        documentRevision,
        pageCount: value.pageCount,
        mappedPageCount: value.mappedPageCount,
        pageRanges,
        rangesComplete,
    };
}

export function decodeDocumentOcrPageSnapshot(value: unknown): IDocumentOcrPageSnapshot | null {
    if (!isRecord(value)) {
        return null;
    }
    const documentRevision = parseDocumentRevisionToken(value.documentRevision);
    if (
        documentRevision === null ||
        typeof value.pageCount !== 'number' ||
        !Number.isSafeInteger(value.pageCount) ||
        value.pageCount < 0 ||
        (value.page !== null && value.page === undefined)
    ) {
        return null;
    }
    const page = value.page === null ? null : decodeDocumentTextCatalogPage(value.page, value.pageCount);
    if (value.page !== null && (page === null || page.source !== 'evb-ocr')) {
        return null;
    }
    return {
        documentRevision,
        pageCount: value.pageCount,
        page,
    };
}
