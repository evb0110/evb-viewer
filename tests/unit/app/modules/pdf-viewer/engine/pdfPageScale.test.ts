import {describe, expect, it} from 'vitest';
import {createPdfPageScale, toPdfScaledCssLength} from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';

describe('pdfPageScale', () => {
    it('keeps scale factor and user unit independent when either input is unavailable', () => {
        expect(createPdfPageScale(2.5, undefined)).toEqual({
            scaleFactor: 2.5,
            userUnit: 1,
            totalScaleFactor: 2.5,
        });
        expect(createPdfPageScale(undefined, 3)).toEqual({
            scaleFactor: 1,
            userUnit: 3,
            totalScaleFactor: 3,
        });
    });

    it('rejects non-finite CSS lengths', () => {
        expect(() => toPdfScaledCssLength(Number.NaN)).toThrow(TypeError);
        expect(() => toPdfScaledCssLength(1, Number.POSITIVE_INFINITY)).toThrow(TypeError);
    });
});
