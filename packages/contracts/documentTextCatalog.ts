import type { TPageNumber } from '@contracts/pageNumbers';

import type { IOcrWord } from '@contracts/shared';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TOcrHeadingLevel } from '@contracts/ocrStructuredPageLayer';

export type TDocumentTextSource = 'pdf-native' | 'foreign-ocr' | 'evb-ocr';

export type TDocumentTextDirection = 'ltr' | 'rtl';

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

export const MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH = 8 * 1024 * 1024;
export const MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES = 64;
export const MAX_DOCUMENT_TEXT_CATALOG_WINDOW_TOTAL_TEXT_LENGTH = 64 * 1024 * 1024;
