import { describe, expect, it } from 'vitest';
import {
    MAX_PDF_OBJECT_GENERATION,
    parsePdfAnnotationRef,
    parseCompactPdfAnnotationRef,
    parsePdfNativeAnnotationRef,
} from '@contracts/pdfAnnotationRefs';

describe('PDF.js annotation reference contract', () => {
    it('rejects invalid and unsafe references', () => {
        expect(parseCompactPdfAnnotationRef('0R')).toBeNull();
        expect(parseCompactPdfAnnotationRef('42 0 R')).toBeNull();
        expect(parseCompactPdfAnnotationRef('9007199254740992R')).toBeNull();
        expect(parseCompactPdfAnnotationRef(`42R${MAX_PDF_OBJECT_GENERATION}`)).toEqual({
            objectNumber: 42,
            generationNumber: MAX_PDF_OBJECT_GENERATION,
        });
        expect(parseCompactPdfAnnotationRef(`42R${MAX_PDF_OBJECT_GENERATION + 1}`)).toBeNull();
        expect(parsePdfNativeAnnotationRef(`42 ${MAX_PDF_OBJECT_GENERATION} R`)).toEqual({
            objectNumber: 42,
            generationNumber: MAX_PDF_OBJECT_GENERATION,
        });
        expect(parsePdfNativeAnnotationRef(`42 ${MAX_PDF_OBJECT_GENERATION + 1} R`)).toBeNull();
    });

    it('parses native PDF object references through the cross-layer parser', () => {
        expect(parsePdfNativeAnnotationRef(' 42 0 R ')).toEqual({
            objectNumber: 42,
            generationNumber: 0,
        });
        expect(parsePdfNativeAnnotationRef('42 7 R')).toEqual({
            objectNumber: 42,
            generationNumber: 7,
        });
        expect(parsePdfAnnotationRef('42 0 R')).toEqual({
            objectNumber: 42,
            generationNumber: 0,
        });
    });
});
