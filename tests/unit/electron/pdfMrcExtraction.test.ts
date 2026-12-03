import {existsSync} from 'node:fs';
import {mkdtemp, readdir, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {extractPdfMrcLayers, extractPdfMrcLayersBatch} from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import type {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const scratchDirectories: string[] = [];

async function createScratch() {
    const directory = await mkdtemp(join(tmpdir(), 'evb-mrc-extraction-test-'));
    scratchDirectories.push(directory);
    return directory;
}

afterEach(async () => {
    await Promise.all(
        scratchDirectories.splice(0).map((directory) =>
            rm(directory, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

function makeI1MrcPage(options: {
    pageNumber: number;
    bgObj: number;
    fgObj: number;
    maskObj: number;
    bgLen: number;
    fgLen: number;
    maskLen: number;
    bgWidth?: number;
    bgHeight?: number;
    fgWidth?: number;
    fgHeight?: number;
    decodePolarity?: 'default' | 'inverted';
    hasJbig2Globals?: boolean;
}) {
    const bgW = options.bgWidth ?? 16;
    const bgH = options.bgHeight ?? 24;
    const fgW = options.fgWidth ?? 48;
    const fgH = options.fgHeight ?? 72;
    return {
        pageNumber: options.pageNumber,
        rasterInventoryComplete: true,
        hasAnnotations: false,
        rasterUses: [
            {
                kind: 'image',
                widthPx: bgW,
                heightPx: bgH,
                bitsPerComponent: 8,
                objectNumber: options.bgObj,
                generationNumber: 0,
                actualObjectNumber: options.bgObj,
                actualGenerationNumber: 0,
                imageOrdinal: 0,
                xPpi: 72,
                yPpi: 72,
                filters: ['JPXDecode'],
                encoding: 'jpx',
                streamLength: options.bgLen,
                hasJbig2Globals: false,
                placement: [bgW, 0, 0, bgH, 0, 0],
            },
            {
                kind: 'image',
                widthPx: fgW,
                heightPx: fgH,
                bitsPerComponent: 8,
                objectNumber: options.fgObj,
                generationNumber: 0,
                actualObjectNumber: options.fgObj,
                actualGenerationNumber: 0,
                imageOrdinal: 1,
                xPpi: 216,
                yPpi: 216,
                filters: ['JPXDecode'],
                encoding: 'jpx',
                streamLength: options.fgLen,
                hasJbig2Globals: false,
                placement: [bgW, 0, 0, bgH, 0, 0],
            },
            {
                kind: 'smask',
                widthPx: fgW,
                heightPx: fgH,
                bitsPerComponent: 1,
                objectNumber: options.fgObj,
                generationNumber: 0,
                actualObjectNumber: options.maskObj,
                actualGenerationNumber: 0,
                imageOrdinal: 2,
                xPpi: 216,
                yPpi: 216,
                filters: ['JBIG2Decode'],
                encoding: 'jbig2',
                streamLength: options.maskLen,
                decodePolarity: options.decodePolarity ?? 'default',
                hasJbig2Globals: options.hasJbig2Globals ?? false,
                placement: [bgW, 0, 0, bgH, 0, 0],
            },
        ],
    };
}

describe('batched PDF MRC extraction (I1 + I2 + Op 47, zero pdfimages/qpdf/pdftoppm)', () => {
    it('extracts straight JPX/JBIG2 layers across chunks in both polarities without invoking pdfimages, qpdf, or pdftoppm', async () => {
        const scratch = await createScratch();
        const progress: Array<[number, number]> = [];
        let activeListings = 0;
        let peakListings = 0;
        const bg11 = Buffer.from('BACKGROUND-11');
        const fg11 = Buffer.from('FOREGROUND-11');
        const mask11 = Buffer.from('MASK-11');
        const bg35 = Buffer.from('BACKGROUND-35');
        const fg35 = Buffer.from('FOREGROUND-35');
        const mask35 = Buffer.from('MASK-35');
        const validPpm16x24 = Buffer.concat([Buffer.from('P6\n16 24\n255\n', 'ascii'), Buffer.alloc(16 * 24 * 3, 220)]);
        const combinedCalls: Array<{inputPaths: readonly string[]; outputPath: string; dpi: number}> = [];

        const runCommand = vi.fn<typeof runNativeToolCommand>(async (command, args) => {
            expect(command).toBe('/wasm/evb-pdf-page-ops.wasm');
            if (args[0] === 'inspect-scan-cleanup-pdf') {
                activeListings += 1;
                peakListings = Math.max(peakListings, activeListings);
                await Promise.resolve();
                activeListings -= 1;
                const page = Number(args[args.indexOf('--pages') + 1]);
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        pageCount: 35,
                        pages: [
                            page === 11
                                ? makeI1MrcPage({
                                      pageNumber: 11,
                                      bgObj: 1,
                                      fgObj: 2,
                                      maskObj: 20,
                                      bgLen: bg11.byteLength,
                                      fgLen: fg11.byteLength,
                                      maskLen: mask11.byteLength,
                                      decodePolarity: 'inverted',
                                  })
                                : makeI1MrcPage({
                                      pageNumber: 35,
                                      bgObj: 3,
                                      fgObj: 4,
                                      maskObj: 40,
                                      bgLen: bg35.byteLength,
                                      fgLen: fg35.byteLength,
                                      maskLen: mask35.byteLength,
                                      decodePolarity: 'default',
                                  }),
                        ],
                    }),
                };
            }
            if (args[0] === 'extract-mrc-layer') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                const descriptor = JSON.parse(args[args.indexOf('--request-json') + 1]!) as {pageNumber: number; role: string};
                const bytes =
                    descriptor.pageNumber === 11
                        ? descriptor.role === 'background'
                            ? bg11
                            : descriptor.role === 'foreground'
                              ? fg11
                              : mask11
                        : descriptor.role === 'background'
                          ? bg35
                          : descriptor.role === 'foreground'
                            ? fg35
                            : mask35;
                await writeFile(outputPath, bytes);
                return {exitCode: 0, stderr: '', stdout: JSON.stringify({status: 'extracted', byteLength: bytes.byteLength})};
            }
            if (args[0] === 'render-scan-cleanup-raster') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                await writeFile(outputPath, validPpm16x24);
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        status: 'rendered',
                        compatibility: 'exact',
                        format: 'ppm',
                        width: 16,
                        height: 24,
                        byteLength: validPpm16x24.byteLength,
                    }),
                };
            }
            throw new Error(`Unexpected command: ${command} ${args.join(' ')}`);
        });

        const targets = [11, 35].map((pageNumber) => ({
            pageNumber,
            backgroundOutputPath: join(scratch, `background-${String(pageNumber)}.ppm`),
            foregroundOutputPath: join(scratch, `foreground-${String(pageNumber)}.jp2`),
            selectionMaskOutputPath: join(scratch, `selection-${String(pageNumber)}.jb2e`),
        }));

        const result = await extractPdfMrcLayersBatch({
            pdfPath: '/source.pdf',
            targets,
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            pdfImageCombineBinary: '/wasm/evb-pdf-image-combine-host.wasm',
            combineImagesToPdf: async ({inputPaths, outputPath, dpi}) => {
                combinedCalls.push({inputPaths, outputPath, dpi});
                await writeFile(outputPath, '%PDF-1.7\n%%EOF\n');
            },
            runCommand,
            log: vi.fn(),
            rasterConcurrency: 2,
            onProgress: (completed, total) => progress.push([completed, total]),
        });

        expect([...result.keys()].sort((left, right) => left - right)).toEqual([11, 35]);
        expect(combinedCalls).toHaveLength(2);
        expect(peakListings).toBe(2);
        expect(runCommand.mock.calls.every(([, , options]) => (options?.timeoutMs ?? 0) > 0)).toBe(true);
        expect(progress).toEqual([
            [1, 2],
            [2, 2],
        ]);
        expect(await readFile(targets[0]!.foregroundOutputPath, 'utf8')).toBe('FOREGROUND-11');
        expect(await readFile(targets[1]!.selectionMaskOutputPath, 'utf8')).toBe('MASK-35');
        expect(result.get(11)?.selectionMaskDecode).toBe('inverted');
        expect(result.get(35)?.selectionMaskDecode).toBe('default');
    });

    it('propagates aborted I1 inspection without logging a warning fallback', async () => {
        const scratch = await createScratch();
        const controller = new AbortController();
        const abortError = new DOMException('MRC inspection canceled', 'AbortError');
        const log = vi.fn();
        const runCommand = vi.fn<typeof runNativeToolCommand>(async () => {
            controller.abort(abortError);
            throw abortError;
        });

        const extraction = extractPdfMrcLayersBatch({
            pdfPath: '/source.pdf',
            targets: [
                {
                    pageNumber: 1,
                    backgroundOutputPath: join(scratch, 'background-1.ppm'),
                    foregroundOutputPath: join(scratch, 'foreground-1.jp2'),
                    selectionMaskOutputPath: join(scratch, 'selection-1.jb2e'),
                },
            ],
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            pdfImageCombineBinary: '/wasm/evb-pdf-image-combine-host.wasm',
            combineImagesToPdf: vi.fn(),
            runCommand,
            log,
            rasterConcurrency: 2,
            signal: controller.signal,
        });

        await expect(extraction).rejects.toBe(abortError);
        expect(log).not.toHaveBeenCalledWith('warn', expect.any(String));
    });

    it('keeps successful chunks when a sibling chunk fails', async () => {
        const scratch = await createScratch();
        const log = vi.fn();
        const progress: Array<[number, number]> = [];
        const bg1 = Buffer.from('BACKGROUND-1');
        const fg1 = Buffer.from('FOREGROUND-1');
        const mask1 = Buffer.from('MASK-1');
        const validPpm16x24 = Buffer.concat([Buffer.from('P6\n16 24\n255\n', 'ascii'), Buffer.alloc(16 * 24 * 3, 210)]);

        const runCommand = vi.fn<typeof runNativeToolCommand>(async (_command, args) => {
            if (args[0] === 'inspect-scan-cleanup-pdf') {
                const page = Number(args[args.indexOf('--pages') + 1]);
                if (page === 30) {
                    throw new Error('chunk 30 failed');
                }
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        pageCount: 30,
                        pages: [
                            makeI1MrcPage({
                                pageNumber: 1,
                                bgObj: 1,
                                fgObj: 2,
                                maskObj: 20,
                                bgLen: bg1.byteLength,
                                fgLen: fg1.byteLength,
                                maskLen: mask1.byteLength,
                            }),
                        ],
                    }),
                };
            }
            if (args[0] === 'extract-mrc-layer') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                const descriptor = JSON.parse(args[args.indexOf('--request-json') + 1]!) as {role: string};
                const bytes = descriptor.role === 'background' ? bg1 : descriptor.role === 'foreground' ? fg1 : mask1;
                await writeFile(outputPath, bytes);
                return {exitCode: 0, stderr: '', stdout: JSON.stringify({status: 'extracted'})};
            }
            if (args[0] === 'render-scan-cleanup-raster') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                await writeFile(outputPath, validPpm16x24);
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        status: 'rendered',
                        compatibility: 'exact',
                        format: 'ppm',
                        width: 16,
                        height: 24,
                        byteLength: validPpm16x24.byteLength,
                    }),
                };
            }
            throw new Error(`Unexpected command: ${args.join(' ')}`);
        });

        const targets = [1, 30].map((pageNumber) => ({
            pageNumber,
            backgroundOutputPath: join(scratch, `background-${String(pageNumber)}.ppm`),
            foregroundOutputPath: join(scratch, `foreground-${String(pageNumber)}.jp2`),
            selectionMaskOutputPath: join(scratch, `selection-${String(pageNumber)}.jb2e`),
        }));

        const result = await extractPdfMrcLayersBatch({
            pdfPath: '/source.pdf',
            targets,
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            pdfImageCombineBinary: '/wasm/evb-pdf-image-combine-host.wasm',
            combineImagesToPdf: async ({outputPath}) => {
                await writeFile(outputPath, '%PDF-1.7\n%%EOF\n');
            },
            runCommand,
            log,
            rasterConcurrency: 2,
            onProgress: (completed, total) => progress.push([completed, total]),
        });

        expect([...result.keys()]).toEqual([1]);
        expect(await readFile(targets[0]!.foregroundOutputPath, 'utf8')).toBe('FOREGROUND-1');
        expect(log).toHaveBeenCalledWith('warn', expect.stringContaining('page(s) 30'));
        expect(progress.at(-1)).toEqual([2, 2]);
    });

    it('discards JBIG2Globals pages from both I1 flag and I2 unsupported verdict and writes zero .jb2e files (D24)', async () => {
        const scratch = await createScratch();
        const bgBytes = Buffer.from('BG-3');
        const fgBytes = Buffer.from('FG-3');
        const maskBytes = Buffer.from('MASK-3');
        const validPpm16x24 = Buffer.concat([Buffer.from('P6\n16 24\n255\n', 'ascii'), Buffer.alloc(16 * 24 * 3, 200)]);
        const extractedRoles: Array<{page: number; role: string}> = [];

        const runCommand = vi.fn<typeof runNativeToolCommand>(async (_command, args) => {
            if (args[0] === 'inspect-scan-cleanup-pdf') {
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        pageCount: 3,
                        pages: [
                            // Page 1: I1 flags hasJbig2Globals: true -> rejected before I2 even starts.
                            makeI1MrcPage({
                                pageNumber: 1,
                                bgObj: 1,
                                fgObj: 2,
                                maskObj: 3,
                                bgLen: bgBytes.byteLength,
                                fgLen: fgBytes.byteLength,
                                maskLen: maskBytes.byteLength,
                                hasJbig2Globals: true,
                            }),
                            // Page 2: I1 omits flag, but I2 returns unsupported: jbig2-globals on selectionMask -> discards before bg/fg!
                            makeI1MrcPage({
                                pageNumber: 2,
                                bgObj: 4,
                                fgObj: 5,
                                maskObj: 6,
                                bgLen: bgBytes.byteLength,
                                fgLen: fgBytes.byteLength,
                                maskLen: maskBytes.byteLength,
                                hasJbig2Globals: false,
                            }),
                            // Page 3: clean straight JBIG2 without globals -> admitted.
                            makeI1MrcPage({
                                pageNumber: 3,
                                bgObj: 7,
                                fgObj: 8,
                                maskObj: 9,
                                bgLen: bgBytes.byteLength,
                                fgLen: fgBytes.byteLength,
                                maskLen: maskBytes.byteLength,
                                hasJbig2Globals: false,
                            }),
                        ],
                    }),
                };
            }
            if (args[0] === 'extract-mrc-layer') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                const descriptor = JSON.parse(args[args.indexOf('--request-json') + 1]!) as {pageNumber: number; role: string};
                extractedRoles.push({page: descriptor.pageNumber, role: descriptor.role});
                if (descriptor.pageNumber === 2) {
                    return {exitCode: 0, stderr: '', stdout: JSON.stringify({status: 'unsupported', reason: 'jbig2-globals'})};
                }
                const bytes = descriptor.role === 'background' ? bgBytes : descriptor.role === 'foreground' ? fgBytes : maskBytes;
                await writeFile(outputPath, bytes);
                return {exitCode: 0, stderr: '', stdout: JSON.stringify({status: 'extracted', byteLength: bytes.byteLength})};
            }
            if (args[0] === 'render-scan-cleanup-raster') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                await writeFile(outputPath, validPpm16x24);
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        status: 'rendered',
                        compatibility: 'exact',
                        format: 'ppm',
                        width: 16,
                        height: 24,
                        byteLength: validPpm16x24.byteLength,
                    }),
                };
            }
            throw new Error(`Unexpected command: ${args.join(' ')}`);
        });

        const targets = [1, 2, 3].map((pageNumber) => ({
            pageNumber,
            backgroundOutputPath: join(scratch, `background-${String(pageNumber)}.ppm`),
            foregroundOutputPath: join(scratch, `foreground-${String(pageNumber)}.jp2`),
            selectionMaskOutputPath: join(scratch, `selection-${String(pageNumber)}.jb2e`),
        }));

        const result = await extractPdfMrcLayersBatch({
            pdfPath: '/source.pdf',
            targets,
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            pdfImageCombineBinary: '/wasm/evb-pdf-image-combine-host.wasm',
            combineImagesToPdf: async ({outputPath}) => {
                await writeFile(outputPath, '%PDF-1.7\n%%EOF\n');
            },
            runCommand,
            log: vi.fn(),
            rasterConcurrency: 1,
        });

        expect([...result.keys()]).toEqual([3]);
        // Page 1 never entered I2; page 2 stopped at selectionMask before touching bg/fg.
        expect(extractedRoles).toEqual([
            {page: 2, role: 'selectionMask'},
            {page: 3, role: 'selectionMask'},
            {page: 3, role: 'background'},
            {page: 3, role: 'foreground'},
        ]);
        expect(existsSync(targets[0]!.selectionMaskOutputPath)).toBe(false);
        expect(existsSync(targets[1]!.selectionMaskOutputPath)).toBe(false);
        expect(await readFile(targets[2]!.selectionMaskOutputPath, 'utf8')).toBe('MASK-3');
        // Zero leftover .jb2e files for declined pages in scratch.
        const jb2eFiles = (await readdir(scratch)).filter((name) => name.endsWith('.jb2e'));
        expect(jb2eFiles).toEqual(['selection-3.jb2e']);
    });

    it('uses Op 47 exact verification for 72-DPI MRC backgrounds and declines non-exact or dimension-mismatched pages before commit (D25)', async () => {
        const scratch = await createScratch();
        const bgBytes = Buffer.from('BG-JP2-DATA');
        const fgBytes = Buffer.from('FG-JP2-DATA');
        const maskBytes = Buffer.from('MASK-JB2E-DATA');
        const validPpm16x24 = Buffer.concat([Buffer.from('P6\n16 24\n255\n', 'ascii'), Buffer.alloc(16 * 24 * 3, 210)]);
        const wrongDimPpm = Buffer.concat([Buffer.from('P6\n15 24\n255\n', 'ascii'), Buffer.alloc(15 * 24 * 3, 210)]);
        const op47Payloads: Array<{pageNumber: number; dpi: number; renderBox: string; includeAnnotations: boolean; region?: unknown}> = [];

        const runCommand = vi.fn<typeof runNativeToolCommand>(async (binary, args) => {
            expect(binary).toBe('/wasm/evb-pdf-page-ops.wasm');
            if (args[0] === 'inspect-scan-cleanup-pdf') {
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        pageCount: 3,
                        pages: [1, 2, 3].map((pageNumber) =>
                            makeI1MrcPage({
                                pageNumber,
                                bgObj: pageNumber * 10 + 1,
                                fgObj: pageNumber * 10 + 2,
                                maskObj: pageNumber * 10 + 3,
                                bgLen: bgBytes.byteLength,
                                fgLen: fgBytes.byteLength,
                                maskLen: maskBytes.byteLength,
                            }),
                        ),
                    }),
                };
            }
            if (args[0] === 'extract-mrc-layer') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                const descriptor = JSON.parse(args[args.indexOf('--request-json') + 1]!) as {role: string};
                const bytes = descriptor.role === 'background' ? bgBytes : descriptor.role === 'foreground' ? fgBytes : maskBytes;
                await writeFile(outputPath, bytes);
                return {exitCode: 0, stderr: '', stdout: JSON.stringify({status: 'extracted'})};
            }
            if (args[0] === 'render-scan-cleanup-raster') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                const req = JSON.parse(args[args.indexOf('--request-json') + 1]!) as (typeof op47Payloads)[number];
                op47Payloads.push(req);
                if (req.pageNumber === 1) {
                    await writeFile(outputPath, validPpm16x24);
                    return {
                        exitCode: 0,
                        stderr: '',
                        stdout: JSON.stringify({
                            status: 'rendered',
                            compatibility: 'exact',
                            format: 'ppm',
                            width: 16,
                            height: 24,
                            byteLength: validPpm16x24.byteLength,
                        }),
                    };
                }
                if (req.pageNumber === 2) {
                    await writeFile(outputPath, validPpm16x24);
                    return {
                        exitCode: 0,
                        stderr: '',
                        stdout: JSON.stringify({
                            status: 'rendered',
                            compatibility: 'fallback',
                            format: 'ppm',
                            width: 16,
                            height: 24,
                            byteLength: validPpm16x24.byteLength,
                        }),
                    };
                }
                await writeFile(outputPath, wrongDimPpm);
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        status: 'rendered',
                        compatibility: 'exact',
                        format: 'ppm',
                        width: 15,
                        height: 24,
                        byteLength: wrongDimPpm.byteLength,
                    }),
                };
            }
            throw new Error(`Unexpected command ${binary} ${args.join(' ')}`);
        });

        const targets = [1, 2, 3].map((pageNumber) => ({
            pageNumber,
            backgroundOutputPath: join(scratch, `bg-${String(pageNumber)}.ppm`),
            foregroundOutputPath: join(scratch, `fg-${String(pageNumber)}.jp2`),
            selectionMaskOutputPath: join(scratch, `mask-${String(pageNumber)}.jb2e`),
        }));

        const result = await extractPdfMrcLayersBatch({
            pdfPath: '/source.pdf',
            targets,
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            pdfImageCombineBinary: '/wasm/evb-pdf-image-combine-host.wasm',
            combineImagesToPdf: async ({outputPath}) => {
                await writeFile(outputPath, '%PDF-1.7\n');
            },
            runCommand,
            log: vi.fn(),
            rasterConcurrency: 1,
        });

        expect(op47Payloads).toHaveLength(3);
        for (const call of op47Payloads) {
            expect(call.dpi).toBe(72);
            expect(call.renderBox).toBe('cropBox');
            expect(call.includeAnnotations).toBe(false);
            expect(call.region).toBeUndefined();
        }
        expect([...result.keys()]).toEqual([1]);
        expect(existsSync(targets[0]!.backgroundOutputPath)).toBe(true);
        expect(existsSync(targets[0]!.foregroundOutputPath)).toBe(true);
        expect(existsSync(targets[0]!.selectionMaskOutputPath)).toBe(true);
        for (const declined of [targets[1]!, targets[2]!]) {
            expect(existsSync(declined.backgroundOutputPath)).toBe(false);
            expect(existsSync(declined.foregroundOutputPath)).toBe(false);
            expect(existsSync(declined.selectionMaskOutputPath)).toBe(false);
        }
    });

    it('retains wrapper and decoded scratch files on D25 Op 47 K1 unproven termination without deleting them in finally (S1)', async () => {
        const scratch = await createScratch();
        const writtenScratchPaths: string[] = [];
        const bgBytes = Buffer.from('BG-JP2-K1');
        const fgBytes = Buffer.from('FG-JP2-K1');
        const maskBytes = Buffer.from('MASK-JB2E-K1');

        const runCommand = vi.fn<typeof runNativeToolCommand>(async (_binary, args) => {
            if (args[0] === 'inspect-scan-cleanup-pdf') {
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: JSON.stringify({
                        pageCount: 1,
                        pages: [
                            makeI1MrcPage({
                                pageNumber: 1,
                                bgObj: 11,
                                fgObj: 12,
                                maskObj: 13,
                                bgLen: bgBytes.byteLength,
                                fgLen: fgBytes.byteLength,
                                maskLen: maskBytes.byteLength,
                            }),
                        ],
                    }),
                };
            }
            if (args[0] === 'extract-mrc-layer') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                const descriptor = JSON.parse(args[args.indexOf('--request-json') + 1]!) as {role: string};
                const bytes = descriptor.role === 'background' ? bgBytes : descriptor.role === 'foreground' ? fgBytes : maskBytes;
                await writeFile(outputPath, bytes);
                writtenScratchPaths.push(outputPath);
                return {exitCode: 0, stderr: '', stdout: JSON.stringify({status: 'extracted'})};
            }
            if (args[0] === 'render-scan-cleanup-raster') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                await writeFile(outputPath, 'partial-op47-output');
                writtenScratchPaths.push(outputPath);
                throw markUnprovenNativeTermination(new Error('op47 mrc kill unproven'), 'op47 mrc teardown unproven');
            }
            throw new Error(`Unexpected command ${args.join(' ')}`);
        });

        let wrapperPdfPath = '';
        const target = {
            pageNumber: 1,
            backgroundOutputPath: join(scratch, 'bg-1.ppm'),
            foregroundOutputPath: join(scratch, 'fg-1.jp2'),
            selectionMaskOutputPath: join(scratch, 'mask-1.jb2e'),
        };

        const failure = await extractPdfMrcLayersBatch({
            pdfPath: '/source.pdf',
            targets: [target],
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            pdfImageCombineBinary: '/wasm/evb-pdf-image-combine-host.wasm',
            combineImagesToPdf: async ({outputPath}) => {
                wrapperPdfPath = outputPath;
                await writeFile(outputPath, '%PDF-1.7\n');
            },
            runCommand,
            log: vi.fn(),
            rasterConcurrency: 1,
        }).catch((error: unknown) => error);

        expect(getUnprovenNativeTerminationDetail(failure)).toContain('op47 mrc teardown unproven');
        expect(wrapperPdfPath).not.toBe('');
        expect(existsSync(wrapperPdfPath)).toBe(true);
        expect(writtenScratchPaths.length).toBeGreaterThanOrEqual(4);
        for (const scratchPath of writtenScratchPaths) {
            expect(existsSync(scratchPath)).toBe(true);
        }
        expect(existsSync(target.backgroundOutputPath)).toBe(false);
        expect(existsSync(target.foregroundOutputPath)).toBe(false);
        expect(existsSync(target.selectionMaskOutputPath)).toBe(false);
    });
});

describe('single-page decoded MRC preview extraction (I3 extract-mrc-decoded)', () => {
    it('promotes ONE verified directory holding the tuple instead of renaming three files independently', async () => {
        const scratch = await createScratch();
        const bgPayload = Buffer.from('PNG-BG-BYTES');
        const fgPayload = Buffer.from('JP2-FG-BYTES');
        const maskPayload = Buffer.from('PNG-MASK-BYTES');
        let observedStageDir = '';

        const runCommand = vi.fn<typeof runNativeToolCommand>(async (binary, args) => {
            expect(binary).toBe('/wasm/evb-pdf-page-ops.wasm');
            expect(args[0]).toBe('extract-mrc-decoded');
            const bgTarget = args[args.indexOf('--background-output') + 1]!;
            const fgTarget = args[args.indexOf('--foreground-output') + 1]!;
            const maskTarget = args[args.indexOf('--selection-mask-output') + 1]!;
            observedStageDir = dirname(bgTarget);
            expect(dirname(fgTarget)).toBe(observedStageDir);
            expect(dirname(maskTarget)).toBe(observedStageDir);
            expect(observedStageDir).not.toBe(scratch);

            const bgPartial = join(observedStageDir, '.bg.partial.tmp');
            const fgPartial = join(observedStageDir, '.fg.partial.tmp');
            const maskPartial = join(observedStageDir, '.mask.partial.tmp');
            await Promise.all([writeFile(bgPartial, bgPayload), writeFile(fgPartial, fgPayload), writeFile(maskPartial, maskPayload)]);
            return {
                exitCode: 0,
                stderr: '',
                stdout: JSON.stringify({
                    status: 'extracted',
                    pageNumber: 1,
                    userUnit: 1,
                    selectionMaskDecode: 'default',
                    sourceDecodePolarity: 'inverted',
                    background: {
                        dpi: 120,
                        widthPx: 706,
                        heightPx: 1067,
                        sampleCompatibility: 'exact',
                        byteLength: bgPayload.byteLength,
                        partialPath: bgPartial,
                    },
                    foreground: {
                        dpi: 360,
                        widthPx: 2119,
                        heightPx: 3204,
                        byteLength: fgPayload.byteLength,
                        partialPath: fgPartial,
                    },
                    selectionMask: {
                        dpi: 360,
                        widthPx: 2119,
                        heightPx: 3204,
                        byteLength: maskPayload.byteLength,
                        partialPath: maskPartial,
                    },
                }),
            };
        });

        const bgRequested = join(scratch, 'source-mrc-background.png');
        const fgRequested = join(scratch, 'source-mrc-foreground.jp2');
        const maskRequested = join(scratch, 'source-mrc-selection.png');

        const layers = await extractPdfMrcLayers({
            pdfPath: '/source.pdf',
            pageNumber: 1,
            backgroundOutputPath: bgRequested,
            foregroundOutputPath: fgRequested,
            selectionMaskOutputPath: maskRequested,
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            runCommand,
            log: vi.fn(),
        });

        expect(layers).not.toBeNull();
        expect(layers!.backgroundDpi).toBe(120);
        expect(layers!.foregroundDpi).toBe(360);
        expect(layers!.foregroundWidth).toBe(2119);
        expect(layers!.foregroundHeight).toBe(3204);
        expect(layers!.selectionMaskDecode).toBe('default');

        // All three files live together inside ONE promoted tuple directory; never scattered into scratch root.
        const promotedDir = dirname(layers!.backgroundPath);
        expect(dirname(layers!.foregroundPath)).toBe(promotedDir);
        expect(dirname(layers!.selectionMaskPath)).toBe(promotedDir);
        expect(promotedDir).not.toBe(scratch);
        expect(dirname(promotedDir)).toBe(scratch);
        expect(existsSync(observedStageDir)).toBe(false);
        expect(existsSync(bgRequested)).toBe(false);
        expect(existsSync(fgRequested)).toBe(false);
        expect(existsSync(maskRequested)).toBe(false);
        expect(await readFile(layers!.backgroundPath)).toEqual(bgPayload);
        expect(await readFile(layers!.foregroundPath)).toEqual(fgPayload);
        expect(await readFile(layers!.selectionMaskPath)).toEqual(maskPayload);
    });

    it('returns null and cleans up staging dir on unsupported: jbig2-globals with zero .jb2e written (D24)', async () => {
        const scratch = await createScratch();
        const runCommand = vi.fn<typeof runNativeToolCommand>(async () => ({
            exitCode: 0,
            stderr: '',
            stdout: JSON.stringify({status: 'unsupported', reason: 'jbig2-globals'}),
        }));

        const layers = await extractPdfMrcLayers({
            pdfPath: '/jbig2-globals.pdf',
            pageNumber: 1,
            backgroundOutputPath: join(scratch, 'bg.png'),
            foregroundOutputPath: join(scratch, 'fg.jp2'),
            selectionMaskOutputPath: join(scratch, 'mask.png'),
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            runCommand,
            log: vi.fn(),
        });

        expect(layers).toBeNull();
        expect(await readdir(scratch)).toEqual([]);
    });

    it('retains unpromoted staging dir on K1 unproven termination and removes it on proven cancellation', async () => {
        const scratch = await createScratch();
        let unprovenStageDir = '';
        const unprovenRun = vi.fn<typeof runNativeToolCommand>(async (_binary, args) => {
            unprovenStageDir = dirname(args[args.indexOf('--background-output') + 1]!);
            await writeFile(join(unprovenStageDir, 'partial.tmp'), 'partial-data');
            throw markUnprovenNativeTermination(new Error('i3 worker stuck'), 'i3 worker exit not proven');
        });

        const unprovenError = await extractPdfMrcLayers({
            pdfPath: '/source.pdf',
            pageNumber: 1,
            backgroundOutputPath: join(scratch, 'bg.png'),
            foregroundOutputPath: join(scratch, 'fg.jp2'),
            selectionMaskOutputPath: join(scratch, 'mask.png'),
            pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
            runCommand: unprovenRun,
            log: vi.fn(),
        }).catch((error: unknown) => error);

        expect(getUnprovenNativeTerminationDetail(unprovenError)).toBe('i3 worker exit not proven');
        expect(existsSync(unprovenStageDir)).toBe(true);

        const scratchCancel = await createScratch();
        const controller = new AbortController();
        const cancelError = new DOMException('canceled', 'AbortError');
        const cancelRun = vi.fn<typeof runNativeToolCommand>(async (_binary, args) => {
            const dir = dirname(args[args.indexOf('--background-output') + 1]!);
            await writeFile(join(dir, 'partial.tmp'), 'partial-data');
            controller.abort(cancelError);
            throw cancelError;
        });

        await expect(
            extractPdfMrcLayers({
                pdfPath: '/source.pdf',
                pageNumber: 1,
                backgroundOutputPath: join(scratchCancel, 'bg.png'),
                foregroundOutputPath: join(scratchCancel, 'fg.jp2'),
                selectionMaskOutputPath: join(scratchCancel, 'mask.png'),
                pdfPageOpsBinary: '/wasm/evb-pdf-page-ops.wasm',
                runCommand: cancelRun,
                log: vi.fn(),
                signal: controller.signal,
            }),
        ).rejects.toBe(cancelError);
        expect(await readdir(scratchCancel)).toEqual([]);
    });
});
