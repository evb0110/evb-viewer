import {describe, expect, it} from 'vitest';
import * as utifModule from 'utif';
import {addJpegJfifDensity, readJpegJfifDensity} from '@pdf-core/addJpegJfifDensity';
import {
    buildCanonicalCropSaveMutationsPayload,
    buildPopplerPageRenderArgs,
    buildQpdfCanonicalRotationArgs,
    findPopplerRotationMismatches,
    groupConsecutivePopplerRenderPlans,
    normalizePdfPageRotation,
    normalizePdfUserUnit,
    normalizePopplerPdfInfoRotation,
    parsePopplerPdfInfoRotations,
    resolvePdfPhysicalPageSize,
    resolvePdfRasterDimensions,
    resolvePopplerCanonicalRotationArgs,
    resolvePopplerPageRenderPlan,
    scalePdfDpiForPoppler,
    scalePdfSourceDpiForUserUnit,
    type IPdfPageBoxGeometry,
} from '@pdf-core/popplerPageGeometry';
import {readTiffResolutionDpi, rewriteTiffResolutionDpi, type ITiffEncoderModule} from '@pdf-core/tiffEncoding';

const UTIF = utifModule as typeof utifModule & ITiffEncoderModule;

function buildMinimalJfifJpeg(dpi: number) {
    return new Uint8Array([
        0xff,
        0xd8,
        0xff,
        0xe0,
        0x00,
        0x10,
        0x4a,
        0x46,
        0x49,
        0x46,
        0x00,
        0x01,
        0x01,
        0x01,
        (dpi >> 8) & 0xff,
        dpi & 0xff,
        (dpi >> 8) & 0xff,
        dpi & 0xff,
        0x00,
        0x00,
        0xff,
        0xd9,
    ]);
}

function buildMinimalBigEndianTiff(dpi: number) {
    const bytes = new Uint8Array(8 + 2 + 3 * 12 + 4 + 16);
    const view = new DataView(bytes.buffer);
    // MM (big-endian), version 42, IFD offset 8.
    bytes[0] = 0x4d;
    bytes[1] = 0x4d;
    view.setUint16(2, 42, false);
    view.setUint32(4, 8, false);
    // 3 tags: XResolution (282), YResolution (283), ResolutionUnit (296).
    view.setUint16(8, 3, false);
    const xRationalOffset = 8 + 2 + 3 * 12 + 4;
    const yRationalOffset = xRationalOffset + 8;

    // Tag 282: RATIONAL (5), count 1.
    view.setUint16(10, 282, false);
    view.setUint16(12, 5, false);
    view.setUint32(14, 1, false);
    view.setUint32(18, xRationalOffset, false);

    // Tag 283: RATIONAL (5), count 1.
    view.setUint16(22, 283, false);
    view.setUint16(24, 5, false);
    view.setUint32(26, 1, false);
    view.setUint32(30, yRationalOffset, false);

    // Tag 296: SHORT (3), count 1, inline value 2 (inches) in upper 16 bits.
    view.setUint16(34, 296, false);
    view.setUint16(36, 3, false);
    view.setUint32(38, 1, false);
    view.setUint16(42, 2, false);

    // Next IFD offset = 0.
    view.setUint32(46, 0, false);

    // Rationals: dpi / 1.
    view.setUint32(xRationalOffset, dpi, false);
    view.setUint32(xRationalOffset + 4, 1, false);
    view.setUint32(yRationalOffset, dpi, false);
    view.setUint32(yRationalOffset + 4, 1, false);
    return bytes;
}

describe('popplerPageGeometry', () => {
    it('normalizes page rotations and UserUnit values', () => {
        expect(normalizePdfPageRotation(0)).toBe(0);
        expect(normalizePdfPageRotation(90)).toBe(90);
        expect(normalizePdfPageRotation(180)).toBe(180);
        expect(normalizePdfPageRotation(270)).toBe(270);
        expect(normalizePdfPageRotation(-90)).toBe(270);
        expect(normalizePdfPageRotation(450)).toBe(90);
        expect(normalizePdfPageRotation(360)).toBe(0);
        expect(normalizePdfPageRotation(Number.NaN)).toBe(0);

        expect(normalizePdfUserUnit(undefined)).toBe(1);
        expect(normalizePdfUserUnit(1)).toBe(1);
        expect(normalizePdfUserUnit(2)).toBe(2);
        expect(normalizePdfUserUnit(10)).toBe(10);
        expect(normalizePdfUserUnit(0)).toBe(1);
        expect(normalizePdfUserUnit(-2)).toBe(1);
        expect(normalizePdfUserUnit(Number.NaN)).toBe(1);
        expect(normalizePdfUserUnit(Number.POSITIVE_INFINITY)).toBe(1);
    });

    it('scales Poppler render DPI and pdfimages source DPI by UserUnit', () => {
        expect(scalePdfDpiForPoppler(144, 1)).toBe(144);
        expect(scalePdfDpiForPoppler(144, 2)).toBe(288);
        expect(scalePdfDpiForPoppler(72, 10)).toBe(720);

        expect(scalePdfSourceDpiForUserUnit(72, 1)).toBe(72);
        expect(scalePdfSourceDpiForUserUnit(72, 2)).toBe(36);
        expect(scalePdfSourceDpiForUserUnit(300, 2.5)).toBe(120);
    });

    it('computes rotated physical page size and raster dimensions', () => {
        const page = {
            xPoints: 0,
            yPoints: 0,
            widthPoints: 200,
            heightPoints: 300,
            rotation: 90,
            userUnit: 2,
        };
        const physical = resolvePdfPhysicalPageSize(page);
        expect(physical).toMatchObject({
            widthPts: 600,
            heightPts: 400,
            rotation: 90,
            userUnit: 2,
            swapsAxes: true,
        });
        expect(resolvePdfRasterDimensions(page, 144)).toMatchObject({
            widthPx: 1200,
            heightPx: 800,
            popplerDpi: 288,
        });
    });

    it('uses mediabox without -cropbox or slice flags for uncropped and disjoint-crop pages', () => {
        const uncropped: IPdfPageBoxGeometry = {
            xPoints: 0,
            yPoints: 0,
            widthPoints: 200,
            heightPoints: 300,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 200,
            mediaHeightPoints: 300,
            rotation: 0,
            userUnit: 2,
        };
        const uncroppedPlan = resolvePopplerPageRenderPlan(uncropped, 144);
        expect(uncroppedPlan.kind).toBe('mediabox');
        expect(uncroppedPlan.popplerDpi).toBe(288);
        expect(uncroppedPlan.widthPx).toBe(800);
        expect(uncroppedPlan.heightPx).toBe(1200);
        expect(buildPopplerPageRenderArgs(uncroppedPlan)).toEqual(['-r', '288']);

        const disjoint: IPdfPageBoxGeometry = {
            xPoints: 250,
            yPoints: 250,
            widthPoints: 150,
            heightPoints: 150,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 200,
            mediaHeightPoints: 200,
            rotation: 0,
            userUnit: 1,
        };
        const disjointPlan = resolvePopplerPageRenderPlan(disjoint, 144);
        expect(disjointPlan.kind).toBe('mediabox');
        expect(disjointPlan.widthPts).toBe(200);
        expect(disjointPlan.heightPts).toBe(200);
        expect(disjointPlan.widthPx).toBe(400);
        expect(disjointPlan.heightPx).toBe(400);
        const args = buildPopplerPageRenderArgs(disjointPlan);
        expect(args).toEqual(['-r', '144']);
        expect(args).not.toContain('-cropbox');
        expect(args).not.toContain('-x');
    });

    it('computes exact media-slice coordinates across all four rotations with negative MediaBox origins', () => {
        // MediaBox [-100, -50, 200, 250] => 300 x 300 user-space units.
        // CropBox [-64, -14, 164, 178] => left=36, bottom=36, right=36, top=72 in unrotated media.
        // At 72 DPI, userUnit=1: media is 300 x 300 px; crop is 228 x 192 px (unrotated).
        const base = {
            xPoints: -64,
            yPoints: -14,
            widthPoints: 228,
            heightPoints: 192,
            mediaXPoints: -100,
            mediaYPoints: -50,
            mediaWidthPoints: 300,
            mediaHeightPoints: 300,
            userUnit: 1,
        };

        const cases: Array<{
            rotation: number;
            expectedSlice: {x: number; y: number; width: number; height: number};
            expectedWidthPx: number;
            expectedHeightPx: number;
        }> = [
            {rotation: 0, expectedSlice: {x: 36, y: 72, width: 228, height: 192}, expectedWidthPx: 228, expectedHeightPx: 192},
            {rotation: 90, expectedSlice: {x: 36, y: 36, width: 192, height: 228}, expectedWidthPx: 192, expectedHeightPx: 228},
            {rotation: 180, expectedSlice: {x: 36, y: 36, width: 228, height: 192}, expectedWidthPx: 228, expectedHeightPx: 192},
            {rotation: 270, expectedSlice: {x: 72, y: 36, width: 192, height: 228}, expectedWidthPx: 192, expectedHeightPx: 228},
            {rotation: -90, expectedSlice: {x: 72, y: 36, width: 192, height: 228}, expectedWidthPx: 192, expectedHeightPx: 228},
            {rotation: 450, expectedSlice: {x: 36, y: 36, width: 192, height: 228}, expectedWidthPx: 192, expectedHeightPx: 228},
        ];

        for (const testCase of cases) {
            const plan = resolvePopplerPageRenderPlan({...base, rotation: testCase.rotation}, 72);
            expect(plan.kind).toBe('media-slice');
            expect(plan.slice).toEqual(testCase.expectedSlice);
            expect(plan.widthPx).toBe(testCase.expectedWidthPx);
            expect(plan.heightPx).toBe(testCase.expectedHeightPx);

            const args = buildPopplerPageRenderArgs(plan);
            expect(args).toEqual([
                '-r',
                '72',
                '-x',
                String(testCase.expectedSlice.x),
                '-y',
                String(testCase.expectedSlice.y),
                '-W',
                String(testCase.expectedSlice.width),
                '-H',
                String(testCase.expectedSlice.height),
            ]);
            // Never combine -cropbox with -x -y -W -H (Poppler bug).
            expect(args).not.toContain('-cropbox');
        }
    });

    it('emits fractional-crop plans with raw cropMargins and fallbackSlice when crop edges are non-integer pixels', () => {
        const plan = resolvePopplerPageRenderPlan(
            {
                xPoints: 20.5,
                yPoints: 30.5,
                widthPoints: 120,
                heightPoints: 140,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                rotation: 0,
                userUnit: 1,
            },
            72,
        );
        expect(plan.kind).toBe('fractional-crop');
        expect(plan.cropMargins).toEqual({
            left: 20.5,
            bottom: 30.5,
            right: 59.5,
            top: 29.5,
        });
        expect(plan.fallbackSlice).toEqual({
            x: 20,
            y: 29,
            width: 120,
            height: 140,
        });
        // Even for fractional-crop fallback, -cropbox is never combined with -x -y -W -H.
        const canonicalArgs = buildPopplerPageRenderArgs(plan, {useStagedCropBox: true});
        expect(canonicalArgs).toEqual(['-cropbox', '-r', '72']);
        expect(canonicalArgs).not.toContain('-x');

        const fallbackArgs = buildPopplerPageRenderArgs(plan, {useStagedCropBox: false});
        expect(fallbackArgs).not.toContain('-cropbox');
        expect(fallbackArgs).toContain('-x');

        const payload = buildCanonicalCropSaveMutationsPayload([
            {
                pageNumber: 3,
                cropMargins: plan.cropMargins!,
            },
        ]);
        expect(payload).toEqual({
            pageCrops: [
                {
                    pageIndex: 2,
                    left: 20.5,
                    bottom: 30.5,
                    right: 59.5,
                    top: 29.5,
                },
            ],
        });
    });

    it('falls back cleanly to legacy cropbox when MediaBox geometry is unavailable', () => {
        const plan = resolvePopplerPageRenderPlan(
            {
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                userUnit: 2,
            },
            150,
        );
        expect(plan.kind).toBe('cropbox');
        expect(plan.popplerDpi).toBe(300);
        const args = buildPopplerPageRenderArgs(plan);
        expect(args).toEqual(['-cropbox', '-r', '300']);
        expect(args).not.toContain('-x');
    });

    it('partitions consecutive render plans by UserUnit, Poppler args, source PDF, and batch limit', () => {
        const makeEntry = (pageNumber: number, userUnit: number, xPoints = 0) => {
            const plan = resolvePopplerPageRenderPlan(
                {
                    xPoints,
                    yPoints: 0,
                    widthPoints: 200 - xPoints,
                    heightPoints: 200,
                    mediaXPoints: 0,
                    mediaYPoints: 0,
                    mediaWidthPoints: 200,
                    mediaHeightPoints: 200,
                    rotation: 0,
                    userUnit,
                },
                144,
            );
            const popplerArgs = buildPopplerPageRenderArgs(plan);
            return {
                pageNumber,
                batchKey: `/a.pdf\0${popplerArgs.join('\0')}`,
                page: {plan, popplerArgs},
            };
        };

        const entries = [makeEntry(1, 1), makeEntry(2, 1), makeEntry(3, 2), makeEntry(4, 2), makeEntry(5, 1), makeEntry(7, 1)];

        const groups = groupConsecutivePopplerRenderPlans(entries, 50);
        expect(groups.map((group) => [group[0]!.pageNumber, group.at(-1)!.pageNumber, group[0]!.page.popplerArgs])).toEqual([
            [1, 2, ['-r', '144']],
            [3, 4, ['-r', '288']],
            [5, 5, ['-r', '144']],
            [7, 7, ['-r', '144']],
        ]);

        const capped = groupConsecutivePopplerRenderPlans(entries.slice(0, 2), 1);
        expect(capped).toHaveLength(2);
    });

    it('rewrites and reads back JPEG JFIF and little/big-endian TIFF resolution tags accurately', () => {
        const jpeg = buildMinimalJfifJpeg(288);
        expect(readJpegJfifDensity(jpeg)).toEqual({xDpi: 288, yDpi: 288});
        const patchedJpeg = addJpegJfifDensity(jpeg, 144);
        expect(readJpegJfifDensity(patchedJpeg)).toEqual({xDpi: 144, yDpi: 144});

        const leTiff = new Uint8Array(
            UTIF.encodeImage(new Uint8Array([255, 0, 0, 255]), 1, 1, {
                t282: [288],
                t283: [288],
                t296: [2],
            }),
        );
        expect(readTiffResolutionDpi(leTiff)).toEqual({xDpi: 288, yDpi: 288});
        const patchedLe = rewriteTiffResolutionDpi(leTiff, 144);
        expect(patchedLe).not.toBeNull();
        expect(readTiffResolutionDpi(patchedLe!)).toEqual({xDpi: 144, yDpi: 144});

        const beTiff = buildMinimalBigEndianTiff(288);
        expect(readTiffResolutionDpi(beTiff)).toEqual({xDpi: 288, yDpi: 288});
        const patchedBe = rewriteTiffResolutionDpi(beTiff, 144);
        expect(patchedBe).not.toBeNull();
        expect(readTiffResolutionDpi(patchedBe!)).toEqual({xDpi: 144, yDpi: 144});
    });

    it('detects Poppler pdfinfo rotation mismatches and formats compact qpdf canonical rotation args', async () => {
        expect(normalizePopplerPdfInfoRotation(0)).toBe(0);
        expect(normalizePopplerPdfInfoRotation(90)).toBe(90);
        expect(normalizePopplerPdfInfoRotation(-90)).toBe(270);
        expect(normalizePopplerPdfInfoRotation(450)).toBe(90);
        expect(normalizePopplerPdfInfoRotation(45)).toBe(0);

        const pdfinfoStdout = [
            'Pages:          5',
            'Page    1 size: 200 x 100 pts',
            'Page    1 rot:  0',
            'Page    2 size: 300 x 120 pts',
            'Page    2 rot:  90',
            'Page    3 size: 200 x 100 pts',
            'Page    3 rot:  0',
            'Page    4 size: 200 x 100 pts',
            'Page    4 rot:  0',
            'Page    5 size: 200 x 100 pts',
            'Page    5 rot:  0',
        ].join('\n');
        const parsed = parsePopplerPdfInfoRotations(pdfinfoStdout);
        expect(parsed).toEqual(
            new Map([
                [1, 0],
                [2, 90],
                [3, 0],
                [4, 0],
                [5, 0],
            ]),
        );

        const mismatches = findPopplerRotationMismatches(
            [
                {pageNumber: 1, rotation: 90},
                {pageNumber: 2, rotation: 90},
                {pageNumber: 3, rotation: 270},
                {pageNumber: 4, rotation: 270},
                {pageNumber: 5, rotation: 90},
            ],
            parsed,
        );
        expect(mismatches).toEqual([
            {pageNumber: 1, expectedRotation: 90, popplerRotation: 0},
            {pageNumber: 3, expectedRotation: 270, popplerRotation: 0},
            {pageNumber: 4, expectedRotation: 270, popplerRotation: 0},
            {pageNumber: 5, expectedRotation: 90, popplerRotation: 0},
        ]);
        expect(buildQpdfCanonicalRotationArgs(mismatches)).toEqual(['--rotate=90:1,5', '--rotate=270:3-4']);

        // Empty page list never invokes pdfinfo.
        let probeCalls = 0;
        const emptyArgs = await resolvePopplerCanonicalRotationArgs([], async () => {
            probeCalls += 1;
            return '';
        });
        expect(emptyArgs).toEqual([]);
        expect(probeCalls).toBe(0);

        // Unrotated batches still probe pdfinfo so Real /Rotate 0.0 overriding an inherited /Rotate 90 is caught.
        const matchingUnrotatedArgs = await resolvePopplerCanonicalRotationArgs(
            [
                {pageNumber: 1, rotation: 0},
                {pageNumber: 2, rotation: 0},
            ],
            async (first, last) => {
                probeCalls += 1;
                expect([first, last]).toEqual([1, 2]);
                return 'Page    1 rot:  0\nPage    2 rot:  0\n';
            },
        );
        expect(matchingUnrotatedArgs).toEqual([]);
        expect(probeCalls).toBe(1);

        const realZeroOverrideArgs = await resolvePopplerCanonicalRotationArgs([{pageNumber: 1, rotation: 0}], async (first, last) => {
            probeCalls += 1;
            expect([first, last]).toEqual([1, 1]);
            return 'Page    1 rot:  90\n';
        });
        expect(realZeroOverrideArgs).toEqual(['--rotate=0:1']);
        expect(probeCalls).toBe(2);

        // Matching integer rotations invoke pdfinfo once and return no rewrite args.
        const matchingArgs = await resolvePopplerCanonicalRotationArgs([{pageNumber: 2, rotation: 90}], async (first, last) => {
            probeCalls += 1;
            expect([first, last]).toEqual([2, 2]);
            return 'Page    2 rot:  90\n';
        });
        expect(matchingArgs).toEqual([]);
        expect(probeCalls).toBe(3);

        // Real /Rotate 90.0 and Real /Rotate 0.0 overriding inherited /Rotate 90 both produce canonical qpdf --rotate args.
        const realRotateArgs = await resolvePopplerCanonicalRotationArgs(
            [
                {pageNumber: 1, rotation: 90},
                {pageNumber: 2, rotation: 0},
            ],
            async (first, last) => {
                expect([first, last]).toEqual([1, 2]);
                return 'Page    1 rot:  0\nPage    2 rot:  90\n';
            },
        );
        expect(realRotateArgs).toEqual(['--rotate=0:2', '--rotate=90:1']);
    });
});
