import type * as TChildProcess from 'node:child_process';
import {EventEmitter, on} from 'node:events';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {existsSync, readFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {delimiter, isAbsolute, join} from 'node:path';
import {PassThrough} from 'node:stream';
import {decode as decodePng} from 'fast-png';
import {requirePageNumber} from '@contracts/pageNumbers';
import {NATIVE_SCAN_CLEANUP_ENVELOPE_SCHEMA} from '@contracts/scan-cleanup/nativeProtocolV3';
import {parse} from 'valibot';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

const mocks = vi.hoisted(() => ({
    createInterface: vi.fn(),
    spawn: vi.fn(),
}));

vi.mock('node:child_process', () => ({spawn: mocks.spawn}));
vi.mock('node:readline', () => ({createInterface: mocks.createInterface}));

class MockCliSidecarProcess extends EventEmitter {
    readonly stdout = new PassThrough();

    readonly stderr = new PassThrough();

    readonly pid = 42_424;

    exitCode: number | null = null;

    signalCode: NodeJS.Signals | null = null;

    readonly kill = vi.fn();
}

class MockLineReader extends EventEmitter {
    readonly close = vi.fn(() => this.emit('close'));

    async *[Symbol.asyncIterator]() {
        for await (const [line] of on(this, 'line', {close: ['close']})) {
            yield String(line);
        }
    }
}

describe('CLI scan cleanup sidecar protocol failures', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it.each([
        ['malformed NDJSON', '{', undefined],
        [
            'schema-invalid NDJSON',
            JSON.stringify({
                version: 3,
                type: 'progress',
                progress: {},
            }),
            undefined,
        ],
        [
            'progress callback failure',
            JSON.stringify({
                version: 3,
                type: 'progress',
                progress: {
                    stage: 'page-complete',
                    completedPages: 1,
                    totalPages: 1,
                    pageNumber: requirePageNumber(1),
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                },
            }),
            new Error('CLI progress consumer failed'),
        ],
    ] as const)('closes stdout and terminates the process group on %s', async (_label, line, progressError) => {
        const child = new MockCliSidecarProcess();
        const lines = new MockLineReader();
        const processKill = vi.spyOn(process, 'kill').mockReturnValue(true);
        mocks.spawn.mockReturnValue(child);
        mocks.createInterface.mockReturnValue(lines);
        const {runCliScanCleanupSidecar} = await import('@scripts/scanCleanupCliAdapters');
        const run = runCliScanCleanupSidecar(
            '/native/evb-scan-cleanup',
            '/scratch/manifest.json',
            new AbortController().signal,
            vi.fn(),
            () => {
                if (progressError !== undefined) {
                    throw progressError;
                }
            },
        );

        lines.emit('line', line);

        await vi.waitFor(() => expect(lines.close).toHaveBeenCalledOnce());
        // Windows has no POSIX process groups; the adapter terminates the child itself there.
        if (process.platform === 'win32') {
            expect(child.kill).toHaveBeenCalledWith('SIGTERM');
        } else {
            expect(processKill).toHaveBeenCalledWith(-child.pid, 'SIGTERM');
        }
        child.exitCode = 1;
        child.emit('exit', null, 'SIGTERM');
        if (progressError === undefined) {
            await expect(run).rejects.toBeInstanceOf(Error);
        } else {
            await expect(run).rejects.toBe(progressError);
        }
    });
});

describe('CLI scan cleanup sidecar protocol compatibility', () => {
    it.each(['analysis-progress-v3', 'page-complete-progress-v3'])('accepts the Rust golden envelope %s', (fixture) => {
        const json = readFileSync(`native/scan-cleanup/tests/fixtures/protocol/${fixture}.json`, 'utf8');
        const envelope: unknown = JSON.parse(json);
        expect(parse(NATIVE_SCAN_CLEANUP_ENVELOPE_SCHEMA, envelope, {abortEarly: true})).toEqual(envelope);
    });
});

describe('CLI scan cleanup acceptance evidence', () => {
    it('retains the final reconciled detector verdict fields', async () => {
        const {compactScanCleanupDetectionVerdicts} = await import('@scripts/scanCleanupCliAdapters');
        const splitDiagnostics = {
            analysisDpi: 150,
            deskewAngleDegrees: 0,
            deskewConfidence: 1,
            cutterSlope: 0,
            leftDeskewAngleDegrees: 0,
            rightDeskewAngleDegrees: 0,
            leftDeskewConfidence: 1,
            rightDeskewConfidence: 1,
            whitespaceX: 1075,
            foldX: 1142,
            decisionX: 1198,
            whitespaceScore: 0.98,
            bilateralScore: 1,
            leftPageScore: 1,
            rightPageScore: 1,
            leftContentScore: 1,
            rightContentScore: 1,
            leftSurfaceScore: 1,
            rightSurfaceScore: 1,
            leftInkPixels: 31_717,
            rightInkPixels: 20_784,
            outerMarginScore: 1,
            leftOuterMarginScore: 1,
            rightOuterMarginScore: 1,
            gutterScore: 1,
            agreementScore: 1,
            foldScore: 0.086,
            gutterDarknessScore: 0,
            softGutterScore: 0,
            softGutterCoverage: 0,
            softGutterContinuity: 0,
            softGutterMeanDepression: 0,
            sparseGutterScore: 1,
            sparseGutterCoverage: 1,
            sparseGutterContinuity: 1,
            sparseGutterMeanDepression: 24.64,
            aspectRatio: 1.4,
            aspectSpreadScore: 1,
            aspectSingleScore: 0,
            independentSpreadCues: 3,
            offcutBoundaryScore: 0,
            offcutEmptyScore: 0,
            offcutPopulatedScore: 0,
            offcutWidthScore: 0,
            offcutNoTextRowsScore: 0,
            alternativeProduct: 0,
            evidenceProduct: 0.699,
            whitespaceGatePassed: true,
            centralPositionGatePassed: true,
            bilateralGatePassed: true,
            outerMarginGatePassed: true,
            gutterGatePassed: true,
            independentGutterGatePassed: true,
            aspectSupportGatePassed: true,
            evidenceAgreementGatePassed: true,
            outerMarginRecovery: false,
            outerMarginWeakEdge: null,
            sparseSpreadRecovered: true,
            abstained: false,
            foldBand: {
                status: 'measured' as const,
                leftXPx: 1188,
                rightXPx: 1215,
            },
        };
        const results = compactScanCleanupDetectionVerdicts([
            {
                pageNumber: requirePageNumber(1),
                classification: 'two-page-spread',
                confidence: 0.71,
                cutterXPx: 1203,
                tier1Verdict: 'single-uncut-page',
                reconciled: true,
                clusterAgreement: 0.94,
                documentPrior: {
                    dominantLayout: 'two-page-spread',
                    cutterRatioMedian: 0.544,
                    clusterDims: {
                        widthPx: 2200,
                        heightPx: 1573,
                    },
                    agreementStrength: 0.94,
                },
                splitDiagnostics,
            },
        ]);
        expect(results).toEqual([
            {
                pageNumber: requirePageNumber(1),
                classification: 'two-page-spread',
                confidence: 0.71,
                cutterXPx: 1203,
                tier1Verdict: 'single-uncut-page',
                reconciled: true,
                clusterAgreement: 0.94,
                documentPrior: {
                    dominantLayout: 'two-page-spread',
                    cutterRatioMedian: 0.544,
                    clusterDims: {
                        widthPx: 2200,
                        heightPx: 1573,
                    },
                    agreementStrength: 0.94,
                },
                splitDiagnostics,
            },
        ]);
    });

    it('extracts only raw bilevel planes from compact page specs', async () => {
        const {compactScanCleanupBilevelMaskPath} = await import('@scripts/scanCleanupCliAdapters');
        expect(compactScanCleanupBilevelMaskPath('image-bilevel\t72\t144\t/tmp/page.pbm')).toBe('/tmp/page.pbm');
        expect(compactScanCleanupBilevelMaskPath('layered-jpeg\t72\t144\t85\t/tmp/bg.ppm\t/tmp/mask.pbm')).toBe('/tmp/mask.pbm');
        expect(compactScanCleanupBilevelMaskPath('image-jpeg\t72\t144\t85\t/tmp/page.ppm')).toBeUndefined();
    });

    it('snapshots only requested PBMs and maps them to final pages', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'scan-cleanup-evidence-test-'));
        try {
            const first = join(directory, 'first.pbm');
            const second = join(directory, 'second.pbm');
            const manifest = join(directory, 'combine.json');
            const evidenceDirectory = join(directory, 'evidence');
            await Promise.all([
                writeFile(first, Buffer.from('P4\n8 1\n\x80', 'binary')),
                writeFile(second, Buffer.from('P4\n8 1\n\x40', 'binary')),
                writeFile(manifest, JSON.stringify({pages: [`image-bilevel\t72\t144\t${first}`, `image-bilevel\t72\t144\t${second}`]})),
            ]);
            const {buildCliRawMaskEvidenceManifest, snapshotCliDiagnosticMasks} = await import('@scripts/scanCleanupCliAdapters');
            const evidence = await snapshotCliDiagnosticMasks(manifest, [2], evidenceDirectory);
            expect(evidence).toEqual([
                {
                    outputOrdinal: 2,
                    relativePath: 'raw-masks/output-0002.pbm',
                },
            ]);
            expect(await readFile(join(evidenceDirectory, evidence[0]!.relativePath), 'binary')).toBe('P4\n8 1\n\x40');
            expect(
                buildCliRawMaskEvidenceManifest('/output.pdf', evidence, [
                    {
                        outputOrdinal: 2,
                        outputPageNumber: 7,
                        sourcePageNumber: 4,
                        half: 'right',
                    },
                ]),
            ).toEqual({
                schemaVersion: 1,
                outputPdf: '/output.pdf',
                pages: [
                    {
                        outputPage: 7,
                        sourcePage: 4,
                        half: 'right',
                        rawMaskPath: 'raw-masks/output-0002.pbm',
                    },
                ],
            });
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });
});

/** Two pixels on a white page; the mask gives the left pixel ink and the right pixel paper. */
const HARD_MASK_INK_THEN_PAPER = Buffer.concat([Buffer.from('P4\n2 1\n', 'ascii'), Buffer.from([0x80])]);
/** Opacity samples: the left pixel is opaque (255) and the right pixel is clear. */
const SOFT_ALPHA_OPAQUE_THEN_CLEAR = Buffer.concat([Buffer.from('P5\n2 1\n255\n', 'ascii'), Buffer.from([255, 0])]);

const layeredMaskMagick = process.env.EVB_SCAN_CLEANUP_MAGICK_PATH ?? 'magick';
const layeredMaskMagickAvailable = isAbsolute(layeredMaskMagick)
    ? existsSync(layeredMaskMagick)
    : (process.env.PATH ?? '').split(delimiter).some((directory) => existsSync(join(directory, layeredMaskMagick)));

describe.skipIf(!layeredMaskMagickAvailable)('CLI layered-mask fallback polarity', () => {
    beforeEach(async () => {
        // The file mocks node:child_process for the sidecar protocol. These cases
        // spawn the real ImageMagick that the fallback runs.
        const actual = await vi.importActual<typeof TChildProcess>('node:child_process');
        mocks.spawn.mockImplementation(actual.spawn);
    });

    /**
     * Flattens a two-pixel page through the fallback and returns the red channel
     * of the left and right pixels. Ink on the left is black (0) when it is
     * composited opaque over the white background, and paper on the right is white (255).
     */
    async function flattenTwoPixelPage(
        mask: Buffer,
        manifestLine: (paths: {background: string; foreground: string; mask: string}) => string[],
    ) {
        const directory = await mkdtemp(join(tmpdir(), 'layered-mask-fallback-'));
        try {
            const background = join(directory, 'background.ppm');
            const foreground = join(directory, 'foreground.ppm');
            const maskPath = join(directory, 'mask.netpbm');
            await Promise.all([
                writeFile(background, Buffer.concat([Buffer.from('P6\n2 1\n255\n', 'ascii'), Buffer.alloc(6, 255)])),
                writeFile(foreground, Buffer.concat([Buffer.from('P6\n2 1\n255\n', 'ascii'), Buffer.alloc(6, 0)])),
                writeFile(maskPath, mask),
            ]);
            const {flattenLayeredManifestPage} = await import('@scripts/flattenLayeredManifestPage');
            const flattenedPath = await flattenLayeredManifestPage(
                manifestLine({
                    background,
                    foreground,
                    mask: maskPath,
                }),
                directory,
                layeredMaskMagick,
                {},
            );
            const decoded = decodePng(await readFile(flattenedPath));
            // ImageMagick writes a two-colour result as a 1-bit palette PNG; the
            // single-colour fallback is a 1-bit gray PNG, and the colored one is 8-bit.
            const sample = (index: number) => {
                if (decoded.depth !== 1) {
                    return decoded.data[index * decoded.channels]!;
                }
                const bit = (decoded.data[index >> 3]! >> (7 - (index & 7))) & 1;
                return decoded.palette ? decoded.palette[bit]![0]! : bit * 255;
            };
            return [sample(0), sample(1)];
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    }

    it('keeps hard stencil ink opaque in the layered-jpeg fallback', async () => {
        expect(
            await flattenTwoPixelPage(HARD_MASK_INK_THEN_PAPER, ({background, mask}) => [
                'layered-jpeg',
                '72',
                '144',
                '85',
                background,
                mask,
            ]),
        ).toEqual([0, 255]);
    });

    it('keeps hard stencil ink opaque over a colored layered-color-jpeg foreground', async () => {
        expect(
            await flattenTwoPixelPage(HARD_MASK_INK_THEN_PAPER, ({background, mask}) => [
                'layered-color-jpeg',
                '72',
                '144',
                '85',
                background,
                mask,
                '128',
                '16',
                '16',
            ]),
        ).toEqual([128, 255]);
    });

    it('keeps soft alpha opacity as written in the soft-layered-jpeg fallback', async () => {
        expect(
            await flattenTwoPixelPage(SOFT_ALPHA_OPAQUE_THEN_CLEAR, ({background, mask}) => [
                'soft-layered-jpeg',
                '72',
                '144',
                '85',
                background,
                mask,
            ]),
        ).toEqual([0, 255]);
    });

    it('keeps affine masks with no decode field as written in the fallback', async () => {
        expect(
            await flattenTwoPixelPage(SOFT_ALPHA_OPAQUE_THEN_CLEAR, ({background, foreground, mask}) => [
                'affine-masked-layered-jpeg',
                '72',
                '144',
                '85',
                background,
                foreground,
                mask,
                '72',
                '0',
                '0',
                '144',
                '0',
                '0',
            ]),
        ).toEqual([0, 255]);
    });

    it('inverts affine masks that declare an inverted decode in the fallback', async () => {
        expect(
            await flattenTwoPixelPage(SOFT_ALPHA_OPAQUE_THEN_CLEAR, ({background, foreground, mask}) => [
                'affine-masked-layered-jpeg',
                '72',
                '144',
                '85',
                background,
                foreground,
                mask,
                '72',
                '0',
                '0',
                '144',
                '0',
                '0',
                'inverted',
            ]),
        ).toEqual([255, 0]);
    });
});

describe('scan cleanup source raster evidence', () => {
    it('rejects a timed-out source probe instead of using a different analysis DPI', async () => {
        const {detectSourceDpiDetails} = await import('@evb/scan-cleanup/core/sourceDpiDetection');
        await expect(
            detectSourceDpiDetails(
                '/public-book.pdf',
                () => {},
                new AbortController().signal,
                [1],
                undefined,
                async () => {
                    throw new Error('evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out');
                },
                {pdfPageOpsBinary: '/evb-pdf-page-ops.wasm'},
            ),
        ).rejects.toThrow('evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out');
    });
});

describe('CLI scan cleanup Wasm default and native oracle selection', () => {
    it('defaults to the desktop Wasm engine with full runner identity and reserves EVB_SCAN_CLEANUP_PATH for native oracles', async () => {
        const {resolveCliScanCleanupEngine} = await import('@scripts/scanCleanupCliAdapters');
        const {getScanCleanupEngineIdentitySync} = await import('@electron/features/scan-cleanup/public/scanCleanupEngine');
        const defaultEngine = resolveCliScanCleanupEngine(process.cwd(), undefined);
        expect(defaultEngine.mode).toBe('wasm');
        expect(defaultEngine.binaryPath).toMatch(/evb-scan-cleanup\.wasm$/u);
        expect(existsSync(defaultEngine.binaryPath)).toBe(true);
        expect(defaultEngine.engineIdentity).toEqual(getScanCleanupEngineIdentitySync());

        const scratch = await mkdtemp(join(tmpdir(), 'cli-scan-cleanup-oracle-'));
        try {
            const fakeNative = join(scratch, 'evb-scan-cleanup');
            const fakeWasm = join(scratch, 'custom.wasm');
            await writeFile(fakeNative, '#!/bin/sh\n', 'utf8');
            await writeFile(fakeWasm, new Uint8Array([0x00, 0x61, 0x73, 0x6d]), 'utf8');
            const nativeEngine = resolveCliScanCleanupEngine(process.cwd(), fakeNative);
            expect(nativeEngine).toEqual({
                mode: 'native',
                binaryPath: fakeNative,
            });
            expect(() => resolveCliScanCleanupEngine(process.cwd(), fakeWasm)).toThrow(/native CLI oracle/u);
            expect(() => resolveCliScanCleanupEngine(process.cwd(), join(scratch, 'missing-oracle'))).toThrow(/EVB_SCAN_CLEANUP_PATH/u);
        } finally {
            await rm(scratch, {force: true, recursive: true});
        }
    });

    it('renders MediaBox slices via remove-crop, avoids double-applying /UserUnit, and loads Node PDF.js standard fonts (S6/S7/S8)', async () => {
        const {PDFDocument, PDFName, PDFNumber, StandardFonts, rgb} = await import('pdf-lib');
        const {createCliPdfjsRenderers} = await import('@scripts/scanCleanupCliAdapters');
        const scratch = await mkdtemp(join(tmpdir(), 'cli-pdfjs-renderers-'));
        const renderers = createCliPdfjsRenderers(process.cwd(), {tempDir: scratch});
        const dummyPaths = {pdftoppmBinary: 'pdf-raster-host', qpdfBinary: 'qpdf'};
        try {
            // S6: 200x100 MediaBox (left red, right blue) with CropBox covering only left half (0..100).
            const cropDoc = await PDFDocument.create();
            const cropPage = cropDoc.addPage([200, 100]);
            cropPage.drawRectangle({x: 0, y: 0, width: 100, height: 100, color: rgb(1, 0, 0)});
            cropPage.drawRectangle({x: 100, y: 0, width: 100, height: 100, color: rgb(0, 0, 1)});
            cropPage.setCropBox(0, 0, 100, 100);
            const cropPdfPath = join(scratch, 'mediabox.pdf');
            await writeFile(cropPdfPath, await cropDoc.save());

            const fullMediaPng = join(scratch, 'full-mediabox.png');
            await renderers.renderPage(
                dummyPaths,
                () => {},
                1,
                cropPdfPath,
                fullMediaPng,
                72,
                undefined,
                undefined,
                undefined,
                undefined,
                'mediabox',
            );
            const fullDecoded = decodePng(await readFile(fullMediaPng));
            expect(fullDecoded.width).toBe(200);
            expect(fullDecoded.height).toBe(100);

            const rightSlicePng = join(scratch, 'right-mediabox-slice.png');
            await renderers.renderPage(
                dummyPaths,
                () => {},
                1,
                cropPdfPath,
                rightSlicePng,
                72,
                undefined,
                undefined,
                {x: 100, y: 0, width: 100, height: 100},
                undefined,
                'mediabox',
            );
            const sliceDecoded = decodePng(await readFile(rightSlicePng));
            expect(sliceDecoded.width).toBe(100);
            expect(sliceDecoded.height).toBe(100);
            const centerOffset = (50 * sliceDecoded.width + 50) * sliceDecoded.channels;
            // Right half must be blue (R<20, G<20, B>235), not cropped white.
            expect(sliceDecoded.data[centerOffset]).toBeLessThan(20);
            expect(sliceDecoded.data[centerOffset + 1]).toBeLessThan(20);
            expect(sliceDecoded.data[centerOffset + 2]).toBeGreaterThan(235);

            // S7: 100x100-pt page with /UserUnit 2 rendered at Poppler-scaled 144 DPI -> 200x200 px (not 400x400).
            const uuDoc = await PDFDocument.create();
            const uuPage = uuDoc.addPage([100, 100]);
            uuPage.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
            const helvetica = await uuDoc.embedFont(StandardFonts.Helvetica);
            uuPage.drawText('ABC', {x: 10, y: 40, size: 24, font: helvetica, color: rgb(0, 0, 0)});
            const uuPdfPath = join(scratch, 'userunit-helvetica.pdf');
            await writeFile(uuPdfPath, await uuDoc.save());

            const uuPng = join(scratch, 'userunit-helvetica.png');
            await renderers.renderPage(dummyPaths, () => {}, 1, uuPdfPath, uuPng, 144);
            const uuDecoded = decodePng(await readFile(uuPng));
            expect(uuDecoded.width).toBe(200);
            expect(uuDecoded.height).toBe(200);
            // S8: Verify dark Helvetica glyph pixels actually rendered using Node standard fonts.
            let darkPixels = 0;
            for (let i = 0; i < uuDecoded.data.length; i += uuDecoded.channels) {
                if (uuDecoded.data[i]! < 64 && uuDecoded.data[i + 1]! < 64 && uuDecoded.data[i + 2]! < 64) {
                    darkPixels += 1;
                }
            }
            expect(darkPixels).toBeGreaterThan(50);
        } finally {
            await renderers.dispose();
            await rm(scratch, {force: true, recursive: true});
        }
    });
});
