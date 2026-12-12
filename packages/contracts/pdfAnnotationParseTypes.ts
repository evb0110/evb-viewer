import type { TDocumentRef } from '@contracts/documentRef';
import type {
    IPdfAnnotationForeignEntry,
    IPdfAnnotationHighlightEntry,
    IPdfAnnotationNoteEntry,
    IPdfAnnotationNoteReply,
    IPdfAnnotationParseEntry,
    IPdfAnnotationParseOptionsWire,
    IPdfAnnotationParsePoint,
    IPdfAnnotationParseResult,
    IPdfAnnotationShapeEntry,
    IPdfAnnotationStampEntry,
    IPdfAnnotationStampImageReference,
    IPdfAnnotationTextBoxEntry,
    TPdfAnnotationParseEntity,
} from '@contracts/pdfAnnotationParseSchemas';

export const PDF_ANNOTATION_PARSE_MAX_LINE_BYTES = 4 * 1024 * 1024;
export const PDF_ANNOTATION_PARSE_MAX_ENTRIES = 100_000;

export type {
    IPdfAnnotationForeignEntry,
    IPdfAnnotationHighlightEntry,
    IPdfAnnotationNoteEntry,
    IPdfAnnotationNoteReply,
    IPdfAnnotationParseEntry,
    IPdfAnnotationParsePoint,
    IPdfAnnotationParseResult,
    IPdfAnnotationShapeEntry,
    IPdfAnnotationStampEntry,
    IPdfAnnotationStampImageReference,
    IPdfAnnotationTextBoxEntry,
    TPdfAnnotationParseEntity,
};

export interface IPdfAnnotationParseOptions extends IPdfAnnotationParseOptionsWire {
    signal?: AbortSignal;
}
export type TPdfAnnotationParse = (path: TDocumentRef, options: IPdfAnnotationParseOptions) => Promise<IPdfAnnotationParseResult>;
