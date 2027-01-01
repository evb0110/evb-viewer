import { MAX_U32 } from '@contracts/browserPageOpsWasm.generated';
import type { TDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';
import { PDF_PAGE_IMAGE_REQUEST_SCHEMA } from '@contracts/pdfPageImage';
import { PDF_VIEWER_QUERY_SCHEMA } from '@contracts/pdfViewerData';
import * as v from 'valibot';

const safeInteger = v.pipe(v.number(), v.safeInteger());
const positiveSafeInteger = v.pipe(safeInteger, v.minValue(1));
const finiteNumber = v.pipe(v.number(), v.finite());
const positiveFiniteNumber = v.pipe(finiteNumber, v.gtValue(0));
const pdfRotationSchema = v.picklist([0, 90, 180, 270]);
const documentRevisionTokenSchema = v.pipe(
    v.string(),
    v.check((value) => parseDocumentRevisionToken(value) !== null, 'must be a valid document revision token'),
    v.transform((value) => parseDocumentRevisionToken(value) as TDocumentRevisionToken),
);
const pageNumberSchema = v.pipe(
    positiveSafeInteger,
    v.transform((value) => requirePageNumber(value)),
);

export const PDF_NATIVE_PAGE_SIZES_EXACT_OPTIONS_SCHEMA = v.object({
    mode: v.literal('exact', 'native page sizes options.mode must be exact'),
    expectedDocumentRevisionToken: v.pipe(
        v.unknown(),
        v.check(
            (value) => typeof value === 'string' && parseDocumentRevisionToken(value) !== null,
            'exact native page sizes require expectedDocumentRevisionToken',
        ),
        v.transform((value) => parseDocumentRevisionToken(value as string) as TDocumentRevisionToken),
    ),
});

export const PDF_NATIVE_PAGE_GEOMETRY_PAGE_SCHEMA = v.object({
    pageNumber: pageNumberSchema,
    xPoints: finiteNumber,
    yPoints: finiteNumber,
    widthPoints: positiveFiniteNumber,
    heightPoints: positiveFiniteNumber,
    rotation: pdfRotationSchema,
    userUnit: positiveFiniteNumber,
});

export const PDF_PAGE_DISPLAY_LIST_OPTIONS_SCHEMA = v.object({
    expectedDocumentRevisionToken: documentRevisionTokenSchema,
    pageNumber: v.pipe(positiveSafeInteger, v.maxValue(MAX_U32)),
});

export const PDF_PAGE_IMAGE_OPTIONS_SCHEMA = v.object({
    expectedDocumentRevisionToken: documentRevisionTokenSchema,
    request: PDF_PAGE_IMAGE_REQUEST_SCHEMA,
});

export type IPdfNativePageSizesExactOptions = v.InferOutput<typeof PDF_NATIVE_PAGE_SIZES_EXACT_OPTIONS_SCHEMA>;
export type IPdfNativePageGeometryPage = v.InferOutput<typeof PDF_NATIVE_PAGE_GEOMETRY_PAGE_SCHEMA>;
export interface IPdfNativePageGeometry {
    kind: 'exact';
    documentRef: TDocumentRef;
    documentRevisionToken: TDocumentRevisionToken;
    pageCount: number;
    pages: IPdfNativePageGeometryPage[];
}
export type IPdfPageDisplayListOptionsWire = v.InferOutput<typeof PDF_PAGE_DISPLAY_LIST_OPTIONS_SCHEMA>;
export interface IPdfPageDisplayListOptions extends IPdfPageDisplayListOptionsWire {
    signal?: AbortSignal;
}
export interface IPdfPageDisplayListResult {
    commands: TPdfPageDisplayList | null;
}
export type IPdfPageImageOptionsWire = v.InferOutput<typeof PDF_PAGE_IMAGE_OPTIONS_SCHEMA>;
export interface IPdfPageImageOptions extends IPdfPageImageOptionsWire {
    signal?: AbortSignal;
}

export const PDF_VIEWER_DATA_OPTIONS_SCHEMA = v.object({
    expectedDocumentRevisionToken: documentRevisionTokenSchema,
    query: PDF_VIEWER_QUERY_SCHEMA,
});
export type IPdfViewerDataOptionsWire = v.InferOutput<typeof PDF_VIEWER_DATA_OPTIONS_SCHEMA>;
export interface IPdfViewerDataOptions extends IPdfViewerDataOptionsWire {
    signal?: AbortSignal;
}
