import {describe, expect, it} from 'vitest';
import type {TNativeScanCleanupOutputArtifactMetadataV3} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import {readOcrScanCleanupGeometry} from '@contracts/scan-cleanup/ocrPreprocessing';

function geometryOf(matrix: number[][] | null, skewApplied = matrix !== null) {
    return readOcrScanCleanupGeometry({
        skewApplied,
        inverseTransform: matrix === null ? null : {matrix},
    } as TNativeScanCleanupOutputArtifactMetadataV3);
}

describe('OCR preprocessing inverse transform', () => {
    it('accepts an unmoved page and an invertible affine deskew', () => {
        expect(geometryOf(null)).toEqual({});
        const deskew = [
            [0.999, -0.0349, 12.5],
            [0.0349, 0.999, -8],
            [0, 0, 1],
        ];
        expect(geometryOf(deskew)).toEqual({inverseTransform: {matrix: deskew}});
    });

    it('refuses a projective matrix the page engine would flatten to its first two rows', () => {
        expect(() =>
            geometryOf([
                [1, 0, 0],
                [0, 1, 0],
                [0.001, 0, 1],
            ]),
        ).toThrow('not a finite, invertible affine matrix');
        expect(() =>
            geometryOf([
                [1, 0, 0],
                [0, 1, 0],
                [0, 0, 2],
            ]),
        ).toThrow('not a finite, invertible affine matrix');
    });

    it('refuses an inverse at or below the page engine determinant bound of 1e-12', () => {
        // |det| = 1e-12: the writer refuses it, so OCR must read the raw render instead.
        expect(() =>
            geometryOf([
                [1e-6, 0, 0],
                [0, 1e-6, 0],
                [0, 0, 1],
            ]),
        ).toThrow('not a finite, invertible affine matrix');
        // Just above the bound, the writer still maps word boxes through it.
        expect(
            geometryOf([
                [2e-6, 0, 0],
                [0, 1e-6, 0],
                [0, 0, 1],
            ]),
        ).toHaveProperty('inverseTransform');
    });

    it('refuses non-finite or malformed matrices and a deskew without its inverse', () => {
        expect(() =>
            geometryOf([
                [Number.NaN, 0, 0],
                [0, 1, 0],
                [0, 0, 1],
            ]),
        ).toThrow('not a finite, invertible affine matrix');
        expect(() =>
            geometryOf([
                [1, 0],
                [0, 1],
                [0, 0, 1],
            ]),
        ).toThrow('not a finite, invertible affine matrix');
        expect(() => geometryOf(null, true)).toThrow('deskew without inverse transform metadata');
    });
});
