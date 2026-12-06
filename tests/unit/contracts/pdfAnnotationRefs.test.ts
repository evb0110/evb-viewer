import {describe, expect, it} from 'vitest';
import {
    MAX_PDF_OBJECT_GENERATION,
    parsePdfAnnotationRef,
    parsePdfJsAnnotationRef,
    parsePdfNativeAnnotationRef,
} from '@contracts/pdfAnnotationRefs';

describe('PDF.js annotation reference contract', () => {
    it('rejects invalid and unsafe references', () => {
        expect(parsePdfJsAnnotationRef('0R')).toBeNull();
        expect(parsePdfJsAnnotationRef('42 0 R')).toBeNull();
        expect(parsePdfJsAnnotationRef('9007199254740992R')).toBeNull();
        expect(parsePdfJsAnnotationRef(`42R${MAX_PDF_OBJECT_GENERATION}`)).toEqual({
            objectNumber: 42,
            generationNumber: MAX_PDF_OBJECT_GENERATION,
        });
        expect(parsePdfJsAnnotationRef(`42R${MAX_PDF_OBJECT_GENERATION + 1}`)).toBeNull();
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
