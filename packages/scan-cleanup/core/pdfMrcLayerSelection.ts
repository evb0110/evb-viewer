import { isRecord } from '@contracts/runtimeGuards';

/*
 * Which raw streams of an inspected page form its compact MRC selection, as
 * both hosts read it: the I1 inventory `inspectScanCleanupPdfFile` reports,
 * the three rows a selection takes from it, and the I2 descriptors that
 * `extractMrcLayerFile` validates before it copies each stream. Desktop and
 * browser Scan Cleanup reuse a page's source layers only when every rule here
 * admits it.
 */

export interface IInspectedScanCleanupRasterUse {
    kind: 'image' | 'stencil' | 'mask' | 'smask';
    widthPx: number;
    heightPx: number;
    bitsPerComponent: number;
    objectNumber: number;
    generationNumber: number;
    actualObjectNumber: number;
    actualGenerationNumber: number;
    imageOrdinal: number;
    xPpi: number;
    yPpi: number;
    filters: string[];
    encoding: string;
    decodePolarity?: 'default' | 'inverted' | 'other';
    hasJbig2Globals: boolean;
    hasDecodeParms: boolean;
    streamLength?: number;
    placement: [number, number, number, number, number, number];
}

export interface IInspectedScanCleanupPage {
    pageNumber: number;
    userUnit?: number;
    rasterUses: IInspectedScanCleanupRasterUse[];
    rasterInventoryComplete: boolean;
    rasterInventoryIncompleteReason?: string;
    hasAnnotations: boolean;
}

export interface IInspectedScanCleanupDocument {
    pageCount: number;
    pages: IInspectedScanCleanupPage[];
}

function isSafeNonNegativeInt(value: unknown): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

function isRasterUseKind(value: unknown): value is IInspectedScanCleanupRasterUse['kind'] {
    return value === 'image' || value === 'stencil' || value === 'mask' || value === 'smask';
}

export function decodeInspectedScanCleanupDocument(raw: unknown): IInspectedScanCleanupDocument {
    if (!isRecord(raw) || !isSafeNonNegativeInt(raw.pageCount) || !Array.isArray(raw.pages)) {
        throw new Error('evb-pdf-page-ops returned malformed scan-cleanup inspection JSON');
    }
    const pages: IInspectedScanCleanupPage[] = [];
    for (const entry of raw.pages) {
        if (
            !isRecord(entry) ||
            !isSafeNonNegativeInt(entry.pageNumber) ||
            entry.pageNumber <= 0 ||
            !Array.isArray(entry.rasterUses) ||
            typeof entry.rasterInventoryComplete !== 'boolean' ||
            typeof entry.hasAnnotations !== 'boolean'
        ) {
            throw new Error('evb-pdf-page-ops returned a malformed scan-cleanup inspected page record');
        }
        const rasterUses: IInspectedScanCleanupRasterUse[] = [];
        for (const item of entry.rasterUses) {
            if (
                !isRecord(item) ||
                !isRasterUseKind(item.kind) ||
                !isSafeNonNegativeInt(item.widthPx) ||
                !isSafeNonNegativeInt(item.heightPx) ||
                !isSafeNonNegativeInt(item.bitsPerComponent) ||
                !isSafeNonNegativeInt(item.objectNumber) ||
                !isSafeNonNegativeInt(item.xPpi) ||
                !isSafeNonNegativeInt(item.yPpi)
            ) {
                throw new Error('evb-pdf-page-ops returned a malformed raster occurrence record');
            }
            const placementRaw = item.placement;
            const placement: [number, number, number, number, number, number] =
                Array.isArray(placementRaw) &&
                placementRaw.length === 6 &&
                placementRaw.every((v) => typeof v === 'number' && Number.isFinite(v))
                    ? [
                          placementRaw[0] as number,
                          placementRaw[1] as number,
                          placementRaw[2] as number,
                          placementRaw[3] as number,
                          placementRaw[4] as number,
                          placementRaw[5] as number,
                      ]
                    : [1, 0, 0, 1, 0, 0];
            const filters =
                Array.isArray(item.filters) && item.filters.every((filter) => typeof filter === 'string') ? (item.filters as string[]) : [];
            const decodePolarity =
                item.decodePolarity === 'default' || item.decodePolarity === 'inverted' || item.decodePolarity === 'other'
                    ? item.decodePolarity
                    : undefined;
            rasterUses.push({
                kind: item.kind,
                widthPx: item.widthPx,
                heightPx: item.heightPx,
                bitsPerComponent: item.bitsPerComponent,
                objectNumber: item.objectNumber,
                generationNumber: isSafeNonNegativeInt(item.generationNumber) ? item.generationNumber : 0,
                actualObjectNumber: isSafeNonNegativeInt(item.actualObjectNumber) ? item.actualObjectNumber : item.objectNumber,
                actualGenerationNumber: isSafeNonNegativeInt(item.actualGenerationNumber) ? item.actualGenerationNumber : 0,
                imageOrdinal: isSafeNonNegativeInt(item.imageOrdinal) ? item.imageOrdinal : rasterUses.length,
                xPpi: item.xPpi,
                yPpi: item.yPpi,
                filters,
                encoding: typeof item.encoding === 'string' ? item.encoding : 'unknown',
                ...(decodePolarity === undefined ? {} : { decodePolarity }),
                hasJbig2Globals: item.hasJbig2Globals === true,
                hasDecodeParms: item.hasDecodeParms === true,
                ...(isSafeNonNegativeInt(item.streamLength) ? { streamLength: item.streamLength } : {}),
                placement,
            });
        }
        pages.push({
            pageNumber: entry.pageNumber,
            ...(typeof entry.userUnit === 'number' && Number.isFinite(entry.userUnit) ? { userUnit: entry.userUnit } : {}),
            rasterUses,
            rasterInventoryComplete: entry.rasterInventoryComplete,
            ...(typeof entry.rasterInventoryIncompleteReason === 'string'
                ? { rasterInventoryIncompleteReason: entry.rasterInventoryIncompleteReason }
                : {}),
            hasAnnotations: entry.hasAnnotations,
        });
    }
    return {
        pageCount: raw.pageCount,
        pages,
    };
}

export type TPdfMrcMaskDecode = 'default' | 'inverted';

/** One I1 raster row as MRC selection reads it: a measured use of one image object on its page. */
export interface II1MrcRow {
    actualGenerationNumber: number;
    actualObjectNumber: number;
    bitsPerComponent: number;
    decodePolarity?: 'default' | 'inverted' | 'other';
    dpi: number;
    encoding: string;
    filters: string[];
    generationNumber: number;
    hasJbig2Globals: boolean;
    height: number;
    imageNumber: number;
    objectNumber: number;
    pageNumber: number;
    placement: [number, number, number, number, number, number];
    streamLength?: number;
    type: string;
    width: number;
}

export interface IPdfMrcRowSelection {
    background: II1MrcRow;
    foreground: II1MrcRow;
    selection: II1MrcRow;
}

/**
 * The page's MRC selection: its largest 1-bit soft mask, the image that mask
 * belongs to (the row before it, at the same size), and the largest tonal
 * image at no more than the mask's resolution with the page's aspect.
 */
export function selectPdfMrcRows(rows: readonly II1MrcRow[]): IPdfMrcRowSelection | null {
    const candidateIndex = rows.reduce((best, row, index) => {
        if (row.type !== 'smask' || row.bitsPerComponent !== 1) {
            return best;
        }
        if (best < 0) {
            return index;
        }
        const bestRow = rows[best]!;
        return row.width * row.height > bestRow.width * bestRow.height ? index : best;
    }, -1);
    if (candidateIndex < 0) {
        return null;
    }
    const selection = rows[candidateIndex]!;
    const foreground = rows[candidateIndex - 1];
    if (
        foreground === undefined ||
        foreground.type !== 'image' ||
        foreground.width !== selection.width ||
        foreground.height !== selection.height
    ) {
        return null;
    }
    const selectionAspect = selection.width / selection.height;
    const background = rows
        .filter(
            (row) =>
                row.imageNumber !== foreground.imageNumber &&
                row.type === 'image' &&
                row.bitsPerComponent > 1 &&
                row.dpi <= selection.dpi &&
                Math.abs(row.width / row.height / selectionAspect - 1) <= 0.02,
        )
        .sort((left, right) => right.width * right.height - left.width * left.height)[0];
    return background === undefined
        ? null
        : {
              background,
              foreground,
              selection,
          };
}

/** The page's measurable raster uses as MRC rows; a use without size, object or resolution is not one. */
export function toI1MrcRows(page: IInspectedScanCleanupPage): II1MrcRow[] {
    const rows: II1MrcRow[] = [];
    for (const use of page.rasterUses) {
        const dpi = Math.min(use.xPpi, use.yPpi);
        if (
            use.widthPx <= 0 ||
            use.heightPx <= 0 ||
            use.bitsPerComponent <= 0 ||
            use.objectNumber <= 0 ||
            !Number.isFinite(dpi) ||
            dpi <= 0
        ) {
            continue;
        }
        rows.push({
            pageNumber: page.pageNumber,
            imageNumber: use.imageOrdinal,
            type: use.kind,
            width: use.widthPx,
            height: use.heightPx,
            bitsPerComponent: use.bitsPerComponent,
            encoding: use.encoding,
            generationNumber: use.generationNumber,
            objectNumber: use.objectNumber,
            actualObjectNumber: use.actualObjectNumber,
            actualGenerationNumber: use.actualGenerationNumber,
            filters: use.filters,
            ...(use.decodePolarity === undefined ? {} : { decodePolarity: use.decodePolarity }),
            hasJbig2Globals: use.hasJbig2Globals,
            ...(use.streamLength === undefined ? {} : { streamLength: use.streamLength }),
            placement: use.placement,
            dpi,
        });
    }
    return rows;
}

export type TAdmittedPdfMrcRowSelection = IPdfMrcRowSelection & {
    background: II1MrcRow & { streamLength: number };
    foreground: II1MrcRow & { streamLength: number };
    selection: II1MrcRow & { decodePolarity: TPdfMrcMaskDecode; streamLength: number };
};

/**
 * Whether I2 may copy the selection's streams raw: straight JPX background and
 * foreground, and a straight JBIG2 mask without `/JBIG2Globals` in a supported
 * polarity that is the foreground's own soft mask.
 */
export function isAdmittedStraightI2Selection(selection: IPdfMrcRowSelection): selection is TAdmittedPdfMrcRowSelection {
    const isStraightJpx = (row: II1MrcRow) =>
        row.encoding === 'jpx' &&
        row.filters.length === 1 &&
        row.filters[0] === 'JPXDecode' &&
        row.actualObjectNumber > 0 &&
        row.streamLength !== undefined &&
        row.streamLength > 0;
    const isStraightJbig2Mask = (row: II1MrcRow) =>
        row.encoding === 'jbig2' &&
        row.filters.length === 1 &&
        row.filters[0] === 'JBIG2Decode' &&
        row.bitsPerComponent === 1 &&
        !row.hasJbig2Globals &&
        (row.decodePolarity === 'default' || row.decodePolarity === 'inverted') &&
        row.actualObjectNumber > 0 &&
        row.objectNumber === selection.foreground.objectNumber &&
        row.generationNumber === selection.foreground.generationNumber &&
        row.streamLength !== undefined &&
        row.streamLength > 0;
    return isStraightJpx(selection.background) && isStraightJpx(selection.foreground) && isStraightJbig2Mask(selection.selection);
}

export type TPdfMrcLayerRole = 'background' | 'foreground' | 'selectionMask';

/** An I2 descriptor, as `extractMrcLayerFile` (op 47) takes it. */
export interface IPdfMrcLayerRequest {
    pageNumber: number;
    role: TPdfMrcLayerRole;
    objectNumber: number;
    generationNumber: number;
    expectedFilter: 'JPXDecode' | 'JBIG2Decode';
    expectedWidthPx: number;
    expectedHeightPx: number;
    expectedBitsPerComponent: number;
    expectedStreamLength: number;
    expectedPlacement: [number, number, number, number, number, number];
    parentObjectNumber?: number;
    parentGenerationNumber?: number;
    expectedDecodePolarity?: TPdfMrcMaskDecode;
}

/**
 * The page's three I2 descriptors in extraction order. The selection mask
 * comes first, so a mask the engine declines for `/JBIG2Globals` discards the
 * page before any sibling layer is copied, and no mask is ever detached from
 * the globals it needs.
 */
export function buildPdfMrcLayerRequests(
    pageNumber: number,
    selection: TAdmittedPdfMrcRowSelection,
): [IPdfMrcLayerRequest, IPdfMrcLayerRequest, IPdfMrcLayerRequest] {
    const request = (role: TPdfMrcLayerRole, row: II1MrcRow & { streamLength: number }): IPdfMrcLayerRequest => ({
        pageNumber,
        role,
        objectNumber: row.actualObjectNumber,
        generationNumber: row.actualGenerationNumber,
        expectedFilter: role === 'selectionMask' ? 'JBIG2Decode' : 'JPXDecode',
        expectedWidthPx: row.width,
        expectedHeightPx: row.height,
        expectedBitsPerComponent: row.bitsPerComponent,
        expectedStreamLength: row.streamLength,
        expectedPlacement: row.placement,
    });
    return [
        {
            ...request('selectionMask', selection.selection),
            parentObjectNumber: selection.foreground.objectNumber,
            parentGenerationNumber: selection.foreground.generationNumber,
            expectedDecodePolarity: selection.selection.decodePolarity,
        },
        request('background', selection.background),
        request('foreground', selection.foreground),
    ];
}
