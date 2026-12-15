import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { rotateBitmapValues } from '@scripts/diagnostics/scan-cleanup-word-loss-audit.mjs';

const execFileAsync = promisify(execFile);
const projectRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const auditScript = join(projectRoot, 'scripts/diagnostics/scan-cleanup-word-loss-audit.mjs');

interface ISyntheticRaster {
    bitsPerComponent: number;
    color?: 'gray' | 'rgb';
    height: number;
    imageMask?: boolean;
    pixels: Uint8Array;
    width: number;
}

type TSyntheticCleanedVariant =
    'attached-fringe' | 'equal' | 'invented' | 'sparse-invented' | 'scaled-islands' | 'scaled-local-shift' | 'thick' | 'unrelated';

function buildRasterPdf(input: ISyntheticRaster | readonly ISyntheticRaster[], margin = 0) {
    const rasters = Array.isArray(input) ? input : [input];
    const pageObjectStart = 3;
    const contentObjectStart = pageObjectStart + rasters.length;
    const imageObjectStart = contentObjectStart + rasters.length;
    const producerObject = imageObjectStart + rasters.length;
    const pageKids = rasters.map((_, index) => `${String(pageObjectStart + index)} 0 R`).join(' ');
    const pageObjects = rasters.map((raster, index) =>
        Buffer.from(
            [
                `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${String(raster.width + margin * 2)} ${String(raster.height + margin * 2)}]`,
                `/Resources << /XObject << /Im0 ${String(imageObjectStart + index)} 0 R >> >> /Contents ${String(contentObjectStart + index)} 0 R >>`,
            ].join(' '),
            'ascii',
        ),
    );
    const contentObjects = rasters.map((raster) => {
        const content = Buffer.from(`q\n${raster.width} 0 0 ${raster.height} ${margin} ${margin} cm\n/Im0 Do\nQ\n`, 'ascii');
        return Buffer.concat([
            Buffer.from(`<< /Length ${String(content.length)} >>\nstream\n`, 'ascii'),
            content,
            Buffer.from('endstream', 'ascii'),
        ]);
    });
    const imageObjects = rasters.map((raster) => {
        const imageDictionary = raster.imageMask
            ? [
                  `<< /Type /XObject /Subtype /Image /Width ${String(raster.width)} /Height ${String(raster.height)}`,
                  `/ImageMask true /BitsPerComponent 1 /Decode [1 0] /Length ${String(raster.pixels.length)} >>`,
              ].join(' ')
            : raster.color === 'rgb'
              ? [
                    `<< /Type /XObject /Subtype /Image /Width ${String(raster.width)} /Height ${String(raster.height)}`,
                    `/ColorSpace /DeviceRGB /BitsPerComponent ${String(raster.bitsPerComponent)} /Length ${String(raster.pixels.length)} >>`,
                ].join(' ')
              : [
                    `<< /Type /XObject /Subtype /Image /Width ${String(raster.width)} /Height ${String(raster.height)}`,
                    `/ColorSpace /DeviceGray /BitsPerComponent ${String(raster.bitsPerComponent)} /Length ${String(raster.pixels.length)} >>`,
                ].join(' ');
        return Buffer.concat([
            Buffer.from(`${imageDictionary}\nstream\n`, 'ascii'),
            Buffer.from(raster.pixels),
            Buffer.from('\nendstream', 'ascii'),
        ]);
    });
    const objects = [
        Buffer.from('<< /Type /Catalog /Pages 2 0 R >>', 'ascii'),
        Buffer.from(`<< /Type /Pages /Kids [${pageKids}] /Count ${String(rasters.length)} >>`, 'ascii'),
        ...pageObjects,
        ...contentObjects,
        ...imageObjects,
        Buffer.from('<< /Producer (evb-stage26-synthetic) >>', 'ascii'),
    ];
    const chunks = [Buffer.from('%PDF-1.4\n', 'ascii')];
    const offsets: number[] = [];
    for (const [index, object] of objects.entries()) {
        offsets.push(chunks.reduce((total, chunk) => total + chunk.length, 0));
        chunks.push(Buffer.from(`${String(index + 1)} 0 obj\n`, 'ascii'), object, Buffer.from('\nendobj\n', 'ascii'));
    }
    const xrefOffset = chunks.reduce((total, chunk) => total + chunk.length, 0);
    chunks.push(Buffer.from(`xref\n0 ${String(objects.length + 1)}\n0000000000 65535 f \n`, 'ascii'));
    for (const offset of offsets) {
        chunks.push(Buffer.from(`${String(offset).padStart(10, '0')} 00000 n \n`, 'ascii'));
    }
    chunks.push(
        Buffer.from(
            [
                `trailer\n<< /Size ${String(objects.length + 1)} /Root 1 0 R /Info ${String(producerObject)} 0 R >>`,
                `startxref\n${String(xrefOffset)}\n%%EOF\n`,
            ].join('\n'),
            'ascii',
        ),
    );
    return Buffer.concat(chunks);
}

function packBilevelRaster(width: number, height: number, isBlack: (x: number, y: number) => boolean) {
    const rowBytes = Math.ceil(width / 8);
    const packed = new Uint8Array(rowBytes * height).fill(255);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            if (isBlack(x, y)) {
                const byteIndex = y * rowBytes + (x >> 3);
                packed[byteIndex] = (packed[byteIndex] ?? 0) & ~(1 << (7 - (x & 7)));
            }
        }
    }
    return packed;
}

function buildSyntheticSourceRaster(bitsPerComponent = 8, variant: TSyntheticCleanedVariant = 'equal'): ISyntheticRaster {
    const width = 160;
    const height = 160;
    const pixels = new Uint8Array(width * height).fill(255);
    if (variant === 'attached-fringe') {
        for (const left of [20, 65, 110]) {
            for (let y = 30; y < 70; y += 1) {
                for (let x = left; x < left + 30; x += 1) {
                    pixels[y * width + x] = 40;
                }
            }
        }
    } else if (variant !== 'unrelated') {
        for (const left of [24, 76, 128]) {
            for (let y = 32; y < 56; y += 1) {
                for (let x = left; x < left + 10; x += 1) {
                    pixels[y * width + x] = 40;
                }
            }
        }
    }
    return {
        bitsPerComponent,
        height,
        pixels: bitsPerComponent === 1 ? packBilevelRaster(width, height, (x, y) => pixels[y * width + x]! < 128) : pixels,
        width,
    };
}

function buildSyntheticCleanedRaster(source: ISyntheticRaster, variant: TSyntheticCleanedVariant, scale = 1, imageMask = true) {
    const width = source.width * scale;
    const height = source.height * scale;
    const pixels = new Uint8Array(width * height);
    const setPixel = (x: number, y: number) => {
        if (x >= 0 && x < width && y >= 0 && y < height) {
            pixels[y * width + x] = 1;
        }
    };
    const sourceLefts = [24, 76, 128];
    if (variant === 'attached-fringe') {
        for (const [index, left] of [20, 65, 110].entries()) {
            for (let y = 30 * scale; y < 70 * scale; y += 1) {
                const extra = index === 0 ? 8 * scale : 0;
                for (let x = left * scale; x < (left + 30) * scale + extra; x += 1) {
                    setPixel(x, y);
                }
            }
        }
    } else {
        for (const [index, sourceLeft] of sourceLefts.entries()) {
            const thickness = variant === 'thick' ? 2 : 0;
            const localShift = variant === 'scaled-local-shift' && index === 0 ? 14 : 0;
            const left = sourceLeft * scale - thickness + localShift;
            const top = 32 * scale - thickness;
            const right = (sourceLeft + 10) * scale + thickness + localShift;
            const bottom = 56 * scale + thickness;
            for (let y = top; y < bottom; y += 1) {
                for (let x = left; x < right; x += 1) {
                    setPixel(x, y);
                }
            }
        }
    }
    if (variant === 'invented') {
        for (let y = 86 * scale; y < 106 * scale; y += 1) {
            for (let x = 72 * scale; x < 136 * scale; x += 1) {
                setPixel(x, y);
            }
        }
    }
    if (variant === 'sparse-invented' || variant === 'unrelated') {
        const left = 35 * scale;
        const top = 80 * scale;
        const right = 130 * scale;
        const bottom = 145 * scale;
        const thickness = 2 * scale;
        for (let y = top; y < bottom; y += 1) {
            for (let x = left; x < right; x += 1) {
                if (x < left + thickness || x >= right - thickness || y < top + thickness || y >= bottom - thickness) {
                    setPixel(x, y);
                }
            }
        }
    }
    if (variant === 'scaled-islands') {
        const islands = [
            [100, 180, 20, 30],
            [200, 180, 30, 30],
        ] as const;
        for (const [left, top, islandWidth, islandHeight] of islands) {
            for (let y = top; y < top + islandHeight; y += 1) {
                for (let x = left; x < left + islandWidth; x += 1) {
                    setPixel(x, y);
                }
            }
        }
    }
    return {
        bitsPerComponent: 1,
        height,
        imageMask,
        pixels: packBilevelRaster(width, height, (x, y) => pixels[y * width + x] === 1),
        width,
    };
}

function buildNonlinearCleanedRaster(source: ISyntheticRaster, removeFirstComponent = false) {
    const pixels = new Uint8Array(source.width * source.height);
    const warp = (y: number) => 8 * Math.sin((Math.PI * y) / Math.max(1, source.height - 1));
    for (const [index, left] of [24, 76, 128].entries()) {
        if (removeFirstComponent && index === 0) {
            continue;
        }
        for (let y = 32; y < 56; y += 1) {
            const mappedLeft = Math.round(left + warp(y));
            for (let x = mappedLeft; x < mappedLeft + 10; x += 1) {
                if (x >= 0 && x < source.width) {
                    pixels[y * source.width + x] = 1;
                }
            }
        }
    }
    return {
        bitsPerComponent: 1,
        height: source.height,
        imageMask: true,
        pixels: packBilevelRaster(source.width, source.height, (x, y) => pixels[y * source.width + x] === 1),
        width: source.width,
    };
}

function buildSplitSourceRaster(): ISyntheticRaster {
    const width = 320;
    const height = 160;
    const pixels = new Uint8Array(width * height).fill(255);
    for (const half of [0, 160]) {
        for (const left of [24, 76, 128]) {
            for (let y = 32; y < 56; y += 1) {
                for (let x = half + left; x < half + left + 10; x += 1) {
                    pixels[y * width + x] = 40;
                }
            }
        }
    }
    return {
        bitsPerComponent: 8,
        height,
        pixels,
        width,
    };
}

function buildSplitDewarpGeometry(sourceX: number) {
    const mapping = buildNonlinearMapping();
    mapping.outputToSource = mapping.outputToSource.map((point) => ({
        ...point,
        x: point.x + sourceX,
    }));
    return {
        canvasHeightPx: 160,
        canvasWidthPx: 160,
        cropRect: {
            heightPx: 160,
            widthPx: 160,
            xPx: 0,
            yPx: 0,
        },
        dewarped: true,
        dewarpMapping: mapping,
        inputHeightPx: 160,
        inputWidthPx: 320,
        matchedCanvasContentHeightPx: 160,
        matchedCanvasContentWidthPx: 160,
        outputHeightPx: 160,
        outputWidthPx: 160,
        placementOffsetXPx: 0,
        placementOffsetYPx: 0,
        sourceRegion: {
            heightPx: 160,
            widthPx: 160,
            xPx: sourceX,
            yPx: 0,
        },
    };
}

function buildNonlinearMapping(variant: 'folded' | 'loss' | 'noninvertible' | 'out-of-bounds' | 'valid' = 'valid') {
    const columns = 3;
    const rows = 3;
    const sourceToOutput = [];
    const outputToSource = [];
    for (let row = 0; row < rows; row += 1) {
        const y = row * 80;
        const warp = 8 * Math.sin((Math.PI * y) / 160);
        for (let column = 0; column < columns; column += 1) {
            const x = column * 80;
            sourceToOutput.push({
                x: x + warp,
                y,
            });
            outputToSource.push({
                x: x - warp,
                y,
            });
        }
    }
    const mapping = {
        columns,
        rows,
        outputOrigin: {
            x: 0,
            y: 0,
        },
        outputWidth: 160,
        outputHeight: 160,
        outputToSource,
        sourceToOutput,
    };
    if (variant === 'folded') {
        mapping.sourceToOutput[3] = {
            x: 160,
            y: 80,
        };
        mapping.sourceToOutput[4] = {
            x: 80,
            y: 80,
        };
        mapping.sourceToOutput[5] = {
            x: 0,
            y: 80,
        };
    } else if (variant === 'out-of-bounds') {
        mapping.sourceToOutput[4] = {
            x: 1_000,
            y: 80,
        };
    } else if (variant === 'noninvertible') {
        mapping.sourceToOutput[1] = { ...mapping.sourceToOutput[0]! };
    }
    return mapping;
}

interface ISplitAuditAlignment {
    attemptedScales?: string[];
    reliable?: boolean;
}

interface ISplitOutputAudit {
    alignment?: ISplitAuditAlignment;
    status?: string;
}

interface ISplitAuditReport {
    pages: Array<{ outputAudits?: ISplitOutputAudit[] }>;
    summary?: { suppressedCount?: number };
}

interface IRunAuditOptions {
    failOn?: 'any' | 'invented-ink' | 'none' | 'silhouette' | 'text-loss';
    pdfimagesPath?: string;
    verifyStamp?: boolean;
}

async function runAudit(
    source: string,
    cleaned: string,
    output: string,
    { failOn = 'none', pdfimagesPath, verifyStamp = true }: IRunAuditOptions = {},
) {
    try {
        const args = [
            auditScript,
            '--source',
            source,
            '--cleaned',
            cleaned,
            '--out',
            output,
            '--fail-on',
            failOn,
            '--workers',
            '1',
            ...(verifyStamp ? ['--verify-stamp'] : []),
        ];
        await execFileAsync(process.execPath, args, {
            cwd: projectRoot,
            env:
                pdfimagesPath === undefined
                    ? process.env
                    : {
                          ...process.env,
                          EVB_PDFIMAGES_PATH: pdfimagesPath,
                      },
            maxBuffer: 2 * 1024 * 1024,
        });
        return 0;
    } catch (error) {
        return (error as { code?: number }).code ?? 1;
    }
}

describe('scan-cleanup word-loss bitmap transforms', () => {
    it('preserves a non-square bitmap for normalized zero rotation', () => {
        const values = new Uint8Array([1, 2, 3, 4, 5, 6]);
        const rotated = rotateBitmapValues(
            {
                height: 2,
                width: 3,
            },
            4,
            values,
        );

        expect(rotated).toMatchObject({
            height: 2,
            width: 3,
        });
        expect(rotated.values).toBe(values);
        expect([...rotated.values]).toEqual([1, 2, 3, 4, 5, 6]);
    });
});

describe('scan-cleanup word-loss audit coverage', () => {
    it.concurrent('fails an enforced audit when a requested page is skipped', async () => {
        const temporaryDirectory = await mkdtemp(join(tmpdir(), 'scan-cleanup-coverage-audit-'));
        try {
            const source = join(temporaryDirectory, 'source.pdf');
            const cleaned = join(temporaryDirectory, 'cleaned.pdf');
            const reportPath = join(temporaryDirectory, 'report.json');
            const sourceRaster = buildSyntheticSourceRaster();
            await writeFile(source, buildRasterPdf(sourceRaster));
            await writeFile(
                cleaned,
                buildRasterPdf({
                    bitsPerComponent: 8,
                    height: sourceRaster.height,
                    imageMask: false,
                    pixels: new Uint8Array(sourceRaster.width * sourceRaster.height).fill(255),
                    width: sourceRaster.width,
                }),
            );

            expect(
                await runAudit(source, cleaned, reportPath, {
                    failOn: 'text-loss',
                    verifyStamp: false,
                }),
            ).toBe(1);
            expect(JSON.parse(await readFile(reportPath, 'utf8')).summary).toMatchObject({
                analyzedOutputPages: 0,
                auditCoverageComplete: false,
                errorPages: [],
                expectedOutputPages: 1,
                incompletePages: [1],
                skippedPages: [1],
            });
        } finally {
            await rm(temporaryDirectory, {
                force: true,
                recursive: true,
            });
        }
    });
});

describe('scan-cleanup nonlinear split audit', () => {
    it.concurrent('composes the right leaf local coordinates with the full source page', async () => {
        const temporaryDirectory = await mkdtemp(join(tmpdir(), 'scan-cleanup-split-dewarp-'));
        try {
            const source = join(temporaryDirectory, 'source.pdf');
            const cleaned = join(temporaryDirectory, 'cleaned.pdf');
            const reportPath = join(temporaryDirectory, 'report.json');
            const sourceRaster = buildSplitSourceRaster();
            const leafRaster = buildNonlinearCleanedRaster({
                bitsPerComponent: 8,
                height: 160,
                pixels: new Uint8Array(160 * 160),
                width: 160,
            });
            await writeFile(source, buildRasterPdf(sourceRaster));
            await writeFile(cleaned, buildRasterPdf([leafRaster, leafRaster]));
            await writeFile(
                `${cleaned}.summary.json`,
                JSON.stringify({
                    perPageStreamSizes: [
                        {
                            outputPageNumber: 1,
                            renderGeometry: buildSplitDewarpGeometry(0),
                            sourcePageNumber: 1,
                        },
                        {
                            outputPageNumber: 2,
                            renderGeometry: buildSplitDewarpGeometry(160),
                            sourcePageNumber: 1,
                        },
                    ],
                    sourcePageToOutputPages: { '1': [1, 2] },
                }),
            );
            const exitCode = await runAudit(source, cleaned, reportPath, {
                failOn: 'text-loss',
                verifyStamp: false,
            });
            const report = JSON.parse(await readFile(reportPath, 'utf8')) as ISplitAuditReport;
            expect(exitCode).toBe(0);
            expect(report.pages[0]?.outputAudits).toHaveLength(2);
            for (const audit of report.pages[0]?.outputAudits ?? []) {
                expect(audit).toMatchObject({
                    alignment: {
                        attemptedScales: ['canonical-dewarp-grid(3x3)'],
                        reliable: true,
                    },
                    status: 'analyzed',
                });
            }
            expect(report.summary).toMatchObject({ suppressedCount: 0 });
        } finally {
            await rm(temporaryDirectory, {
                force: true,
                recursive: true,
            });
        }
    });
});

describe('scan-cleanup invented-ink audit', () => {
    async function runSyntheticCase(
        variant: TSyntheticCleanedVariant,
        {
            canonicalGeometry = false,
            cleanedImageMask = true,
            failOn = 'any' as 'any' | 'invented-ink' | 'none' | 'silhouette' | 'text-loss',
            mapped = false,
            nonlinear = null as 'folded' | 'loss' | 'malformed' | 'missing' | 'noninvertible' | 'out-of-bounds' | 'valid' | null,
            placed = false,
            scale = 1,
            sourceBitsPerComponent = 8,
        } = {},
    ) {
        const temporaryDirectory = await mkdtemp(join(tmpdir(), `scan-cleanup-invented-${variant}-`));
        const source = join(temporaryDirectory, 'source.pdf');
        const cleaned = join(temporaryDirectory, 'cleaned.pdf');
        const reportPath = join(temporaryDirectory, 'report.json');
        const sourceRaster = buildSyntheticSourceRaster(sourceBitsPerComponent, variant);
        await writeFile(source, buildRasterPdf(sourceRaster));
        const cleanedRaster =
            nonlinear === null
                ? buildSyntheticCleanedRaster(sourceRaster, variant, scale, cleanedImageMask)
                : buildNonlinearCleanedRaster(sourceRaster, nonlinear === 'loss');
        const margin = placed ? 40 : 0;
        await writeFile(cleaned, buildRasterPdf(cleanedRaster, margin));
        if (mapped || nonlinear !== null) {
            const renderGeometry =
                nonlinear === 'missing'
                    ? {
                          canvasHeightPx: sourceRaster.height,
                          canvasWidthPx: sourceRaster.width,
                          cropRect: {
                              heightPx: sourceRaster.height,
                              widthPx: sourceRaster.width,
                              xPx: 0,
                              yPx: 0,
                          },
                          dewarped: true,
                          inputHeightPx: sourceRaster.height,
                          inputWidthPx: sourceRaster.width,
                          matchedCanvasContentHeightPx: sourceRaster.height,
                          matchedCanvasContentWidthPx: sourceRaster.width,
                          outputHeightPx: sourceRaster.height,
                          outputWidthPx: sourceRaster.width,
                          placementOffsetXPx: 0,
                          placementOffsetYPx: 0,
                      }
                    : nonlinear === 'malformed'
                      ? {
                            canvasHeightPx: sourceRaster.height,
                            canvasWidthPx: sourceRaster.width,
                            dewarped: true,
                            dewarpMapping: {
                                columns: 2,
                                rows: 2,
                                outputOrigin: {
                                    x: 0,
                                    y: 0,
                                },
                                outputWidth: sourceRaster.width,
                                outputHeight: sourceRaster.height,
                                outputToSource: [],
                                sourceToOutput: [],
                            },
                            inputHeightPx: sourceRaster.height,
                            inputWidthPx: sourceRaster.width,
                            matchedCanvasContentHeightPx: sourceRaster.height,
                            matchedCanvasContentWidthPx: sourceRaster.width,
                            outputHeightPx: sourceRaster.height,
                            outputWidthPx: sourceRaster.width,
                            placementOffsetXPx: 0,
                            placementOffsetYPx: 0,
                        }
                      : nonlinear === 'valid' ||
                          nonlinear === 'folded' ||
                          nonlinear === 'loss' ||
                          nonlinear === 'noninvertible' ||
                          nonlinear === 'out-of-bounds' ||
                          canonicalGeometry
                        ? {
                              canvasHeightPx: sourceRaster.height * scale + margin * 2,
                              canvasWidthPx: sourceRaster.width * scale + margin * 2,
                              cropRect: {
                                  heightPx: sourceRaster.height,
                                  widthPx: sourceRaster.width,
                                  xPx: 0,
                                  yPx: 0,
                              },
                              dewarped:
                                  nonlinear === 'valid' ||
                                  nonlinear === 'folded' ||
                                  nonlinear === 'loss' ||
                                  nonlinear === 'noninvertible' ||
                                  nonlinear === 'out-of-bounds',
                              ...(nonlinear === 'valid' ||
                              nonlinear === 'folded' ||
                              nonlinear === 'loss' ||
                              nonlinear === 'noninvertible' ||
                              nonlinear === 'out-of-bounds'
                                  ? { dewarpMapping: buildNonlinearMapping(nonlinear) }
                                  : {}),
                              forwardTransform: {
                                  matrix: [
                                      [1, 0, 0],
                                      [0, 1, 0],
                                      [0, 0, 1],
                                  ],
                              },
                              inputHeightPx: sourceRaster.height,
                              inputWidthPx: sourceRaster.width,
                              matchedCanvasContentHeightPx: sourceRaster.height * scale,
                              matchedCanvasContentWidthPx: sourceRaster.width * scale,
                              outputHeightPx: sourceRaster.height * scale,
                              outputWidthPx: sourceRaster.width * scale,
                              placementOffsetXPx: margin,
                              placementOffsetYPx: margin,
                              ...(placed
                                  ? {
                                        pdfImagePlacement: {
                                            xPoints: margin,
                                            yPoints: margin,
                                            widthPoints: cleanedRaster.width,
                                            heightPoints: cleanedRaster.height,
                                        },
                                    }
                                  : {}),
                          }
                        : null;
            const mapping = {
                sourcePageToOutputPages: { '1': [1] },
                ...(renderGeometry === null
                    ? {}
                    : {
                          perPageStreamSizes: [
                              {
                                  outputPageNumber: 1,
                                  renderGeometry,
                              },
                          ],
                      }),
            };
            await writeFile(`${cleaned}.summary.json`, JSON.stringify(mapping));
        }
        const exitCode = await runAudit(source, cleaned, reportPath, {
            failOn,
            verifyStamp: false,
        });
        const report = JSON.parse(await readFile(reportPath, 'utf8')) as {
            pages: Array<{
                alignment?: {
                    attemptedScales?: string[];
                    reliable?: boolean;
                    scale?: string;
                    scaleX?: number;
                    scaleY?: number;
                };
                auditDilationRadius?: number;
                components?: Array<{
                    area?: number;
                    bbox?: {
                        height?: number;
                        width?: number;
                    };
                    classification?: string;
                    unsupportedFraction?: number;
                }>;
                damagedCount?: number;
                comparisonSuppressed?: string;
                flagged?: boolean;
                inventedCount?: number;
                inventedFlagged?: boolean;
                inventedInkFraction?: number;
                inventedSourceSupport?: {
                    alignmentRadiusPx?: number;
                    minimumComponentArea?: number;
                    minimumUnsupportedComponentArea?: number;
                };
                localRealignment?: {
                    improvedComponents?: number;
                    maxShiftDistance?: number;
                    radiusPx?: number;
                };
                lostCount?: number;
            }>;
            summary?: {
                suppressedCount?: number;
                suppressedPages?: number[];
            };
        };
        await rm(temporaryDirectory, {
            force: true,
            recursive: true,
        });
        const page = report.pages[0];
        if (!page) {
            throw new Error('Synthetic audit did not return a page row');
        }
        return {
            exitCode,
            page,
            summary: report.summary,
        };
    }

    it.concurrent('compares a placed stencil at its own resolution, excluding PDF paper margins', async () => {
        const result = await runSyntheticCase('scaled-islands', {
            canonicalGeometry: true,
            mapped: true,
            placed: true,
            scale: 2,
        });

        expect(result.page).toMatchObject({
            alignment: {
                attemptedScales: ['canonical-geometry(2.000000x2.000000)'],
                reliable: true,
            },
            inventedFlagged: true,
            inventedCount: 1,
        });
        expect(result.exitCode).toBe(1);
    });

    it.concurrent('compares a placed dewarped plane in image coordinates and still detects missing ink', async () => {
        const result = await runSyntheticCase('equal', { nonlinear: 'loss', placed: true });

        expect(result.page).toMatchObject({
            alignment: { reliable: true },
            lossFlagged: true,
        });
        expect(result.page.lostCount).toBeGreaterThan(0);
        expect(result.exitCode).toBe(1);
    });

    it.concurrent('detects loss through a declared nonlinear grid', async () => {
        const result = await runSyntheticCase('equal', { nonlinear: 'loss' });

        expect(result.exitCode).toBe(1);
        expect(result.page).toMatchObject({
            alignment: {
                attemptedScales: ['canonical-dewarp-grid(3x3)'],
                reliable: true,
            },
            flagged: true,
            lossFlagged: true,
        });
        expect(result.page.lostCount).toBeGreaterThan(0);
    });

    it.concurrent('fails closed when a dewarped page omits its mapping', async () => {
        const result = await runSyntheticCase('equal', { nonlinear: 'missing' });

        expect(result.exitCode).toBe(1);
        expect(result.page).toMatchObject({
            reason: 'dewarped output has no declared dewarpMapping',
            status: 'skipped',
        });
        expect(result.summary).toMatchObject({
            auditCoverageComplete: false,
            skippedPages: [1],
        });
    });

    it.concurrent('flags a solid cleaned-page bar with no source-raw support', async () => {
        const result = await runSyntheticCase('invented');

        expect(result.exitCode).toBe(1);
        expect(result.page.alignment).toMatchObject({ reliable: true });
        expect(result.page).toMatchObject({
            flagged: true,
            inventedCount: 1,
            inventedFlagged: true,
        });
        expect(result.page.inventedInkFraction).toBeGreaterThan(0);
        expect(result.page.components).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    bbox: expect.objectContaining({
                        height: 20,
                        width: 64,
                    }),
                    classification: 'invented',
                    unsupportedFraction: 1,
                }),
            ]),
        );
    });

    it.concurrent('flags a sparse connected invention without requiring a dense bounding box', async () => {
        const result = await runSyntheticCase('sparse-invented');

        expect(result.exitCode).toBe(1);
        expect(result.page).toMatchObject({
            flagged: true,
            inventedCount: 1,
            inventedFlagged: true,
        });
        expect(result.page.components).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    bbox: expect.objectContaining({
                        height: 65,
                        width: 95,
                    }),
                    classification: 'invented',
                    unsupportedFraction: 1,
                }),
            ]),
        );
    });

    it.concurrent('makes fail-on any fail closed when comparison alignment is unreliable', async () => {
        const result = await runSyntheticCase('unrelated');

        expect(result.exitCode).toBe(1);
        expect(result.page).toMatchObject({
            alignment: { reliable: false },
            comparisonSuppressed: 'alignment overlap below reliable threshold',
        });
        expect(result.summary).toMatchObject({
            suppressedCount: 1,
            suppressedPages: [1],
        });
    });

    it.concurrent('keeps a cleaned page that only thickens existing strokes clean', async () => {
        const result = await runSyntheticCase('thick');

        expect(result.exitCode).toBe(0);
        expect(result.page).toMatchObject({
            flagged: false,
            inventedCount: 0,
            inventedFlagged: false,
            inventedInkFraction: 0,
        });
    });

    it.concurrent('uses output-grid areas so only the larger unsupported 2x island flags', async () => {
        const result = await runSyntheticCase('scaled-islands', {
            mapped: true,
            scale: 2,
        });

        expect(result.exitCode).toBe(1);
        expect(result.page).toMatchObject({
            alignment: {
                scaleX: 2,
                scaleY: 2,
            },
            inventedCount: 1,
            inventedFlagged: true,
            inventedSourceSupport: {
                alignmentRadiusPx: 16,
                minimumComponentArea: 96,
                minimumUnsupportedComponentArea: 800,
            },
        });
        expect(result.page.components).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    area: 600,
                    bbox: expect.objectContaining({
                        height: 30,
                        width: 20,
                    }),
                    classification: 'ignored-dust',
                }),
                expect.objectContaining({
                    area: 900,
                    bbox: expect.objectContaining({
                        height: 30,
                        width: 30,
                    }),
                    classification: 'invented',
                }),
            ]),
        );
    });
});
