import {tryRenderBrowserOcrRustRaster} from '@app/platform/browser-api/browserOcrRustRaster';
import * as worker from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {cast} from '@tests/helpers/cast';
import {describe, expect, it, vi} from 'vitest';
import {OPS} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {BrowserOcrRasterTooLargeError, readPageSourceDpi} from '@app/platform/browser-api/browserOcrRaster';

describe('browserOcrRaster Form XObject and annotation DPI probes (H1 & H4)', () => {
    it('composes typed-array nested non-commuting Form matrices and restores CTM for following draws', () => {
        // Direct control: 200x400 image drawn at 100x200 pt => 144 DPI.
        const directControl = {
            fnArray: [OPS.save, OPS.transform, OPS.paintImageXObject, OPS.restore],
            argsArray: [[], [100, 0, 0, 200, 0, 0], ['im0', 200, 400], []],
        };
        expect(readPageSourceDpi(directControl, 1)).toBe(144);

        // Nested Float32Array Form matrices with non-commuting order:
        // outer [2, 0, 0, 3, 0, 0] * inner [0, 0.66666667, -2, 0, 0, 0]
        // = [0, 2, -4, 0, 0, 0]; then cm [100, 0, 0, 25, 0, 0]
        // = [0, 200, -100, 0, 0, 0] => scaleX = 200, scaleY = 100.
        // For a 400x200 image: 400*72/200 = 144, 200*72/100 = 144 (reversing multiply order would give 72/288).
        const nestedNonCommuting = {
            fnArray: [
                OPS.paintFormXObjectBegin,
                OPS.paintFormXObjectBegin,
                OPS.save,
                OPS.transform,
                OPS.paintImageXObject,
                OPS.restore,
                OPS.paintFormXObjectEnd,
                OPS.paintFormXObjectEnd,
            ],
            argsArray: [
                [new Float32Array([2, 0, 0, 3, 0, 0]), null],
                [new Float64Array([0, 2 / 3, -2, 0, 0, 0]), null],
                [],
                [100, 0, 0, 25, 0, 0],
                ['im0', 400, 200],
                [],
                [],
                [],
            ],
        };
        expect(readPageSourceDpi(nestedNonCommuting, 1)).toBe(144);

        // Following sibling draw after paintFormXObjectEnd proves CTM restoration:
        // outer Form scales by 4x, then ends; a larger sibling image drawn at [100, 0, 0, 100, 0, 0]
        // must measure 300x300 / 100pt = 216 DPI (not 54 DPI from a leaked 4x Form matrix).
        const siblingAfterForm = {
            fnArray: [
                OPS.paintFormXObjectBegin,
                OPS.transform,
                OPS.paintImageXObject,
                OPS.paintFormXObjectEnd,
                OPS.transform,
                OPS.paintImageXObject,
            ],
            argsArray: [
                [new Float32Array([4, 0, 0, 4, 0, 0]), null],
                [25, 0, 0, 25, 0, 0],
                ['small', 100, 100],
                [],
                [100, 0, 0, 100, 0, 0],
                ['sibling', 300, 300],
            ],
        };
        expect(readPageSourceDpi(siblingAfterForm, 1)).toBe(216);
    });

    it('handles annotation appearance placement, restores page CTM, and drops unreadable placements', () => {
        // Page has a prior transform, enters an annotation (which resets to page origin * placement * appearance),
        // leaves an unclosed save inside the annotation, then exits and draws a larger page image under the prior transform.
        const stampThenPageDraw = {
            fnArray: [
                OPS.transform,
                OPS.beginAnnotation,
                OPS.save,
                OPS.paintFormXObjectBegin,
                OPS.transform,
                OPS.paintImageXObject,
                OPS.paintFormXObjectEnd,
                OPS.endAnnotation,
                OPS.paintImageXObject,
            ],
            argsArray: [
                [200, 0, 0, 200, 0, 0],
                ['annot1', [0, 0, 50, 100], [0.5, 0, 0, 100 / 201, 0, 0], [2, 0, 0, 3, 0, 0], false],
                [],
                [new Float32Array([2, 0, 0, 2 / 3, 0, 0]), null],
                [25, 0, 0, 100, 0, 0],
                ['stampImg', 200, 400],
                [],
                [],
                // Dominant 600x600 image drawn under restored [200, 0, 0, 200, 0, 0] => 216 DPI.
                ['pageImg', 600, 600],
            ],
        };
        expect(readPageSourceDpi(stampThenPageDraw, 1)).toBe(216);

        // Unreadable annotation placement produces no DPI candidate.
        const unreadablePlacementOnly = {
            fnArray: [OPS.beginAnnotation, OPS.transform, OPS.paintImageXObject, OPS.endAnnotation],
            argsArray: [
                ['annotBad', [0, 0, 50, 100], [Number.NaN, 0, 0, 1, 0, 0], [1, 0, 0, 1, 0, 0], false],
                [100, 0, 0, 100, 0, 0],
                ['badImg', 200, 200],
                [],
            ],
        };
        expect(readPageSourceDpi(unreadablePlacementOnly, 1)).toBeUndefined();

        // Following page draw after an unreadable annotation still resolves under the restored page CTM.
        const unreadablePlacementThenPageDraw = {
            fnArray: [OPS.transform, OPS.beginAnnotation, OPS.paintImageXObject, OPS.endAnnotation, OPS.paintImageXObject],
            argsArray: [
                [100, 0, 0, 100, 0, 0],
                ['annotBad', [0, 0, 50, 100], null, [1, 0, 0, 1, 0, 0], false],
                ['badImg', 1000, 1000],
                [],
                ['pageImg', 200, 200],
            ],
        };
        expect(readPageSourceDpi(unreadablePlacementThenPageDraw, 1)).toBe(144);
    });
});

describe('lossless browser OCR rasters', () => {
    it('checks viewport limits before dispatch, and never substitutes a worker size error for a viewport error', async () => {
        const request = vi.spyOn(worker, 'runBrowserPageOpsWorkerRequest').mockRejectedValue(new Error('source image too large'));
        const render = (width: number, height: number) =>
            tryRenderBrowserOcrRustRaster(cast({getBlob: () => new Blob()}), 1, 150, {width, height}, new AbortController().signal);
        try {
            await expect(render(40001, 1)).rejects.toThrow(BrowserOcrRasterTooLargeError);
            await expect(render(8000, 8000)).rejects.toThrow(BrowserOcrRasterTooLargeError);
            expect(request).not.toHaveBeenCalled();
            await expect(render(1275, 1650.0000000000002)).resolves.toBeNull();
            expect(request).toHaveBeenCalledOnce();
        } finally {
            request.mockRestore();
        }
    });

    it('does not fall back to a different revision when a stale File cannot be refreshed', async () => {
        const request = vi.spyOn(worker, 'runBrowserPageOpsWorkerRequest').mockRejectedValue(new DOMException('stale', 'NotReadableError'));
        const source = {getBlob: () => new Blob(), refreshBlob: vi.fn().mockRejectedValue(new Error('revision changed'))};
        try {
            await expect(
                tryRenderBrowserOcrRustRaster(cast(source), 1, 72, {width: 2, height: 3}, new AbortController().signal),
            ).rejects.toThrow('revision changed');
            expect(request).toHaveBeenCalledOnce();
        } finally {
            request.mockRestore();
        }
    });
});
