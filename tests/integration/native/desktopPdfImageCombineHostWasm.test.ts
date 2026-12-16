import { createHash } from 'node:crypto';
import {
    existsSync,
    linkSync,
    mkdirSync,
    mkdtempSync,
    readdirSync,
    readFileSync,
    rmSync,
    symlinkSync,
    writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import UTIF from 'utif';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { hasDjvuCompactForegroundColor } from '@contracts/djvuConversionPolicy';
import type { TPdfImageCombineProgress } from '@contracts/pdfImageCombineProgress';
import { analyzeForegroundColorRaster, encodePpmP6 } from '@djvu-core/djvuPnm';
import {
    createPdfImageCombineHostWasmRunner,
    PdfImageCombineHostNativeError,
    runPdfImageCombineHostConvertImageInWorker,
    runPdfImageCombineHostInWorker,
    runPdfImageCombineHostProbeNetpbmInWorker,
    runPdfImageCombineHostTiffInWorker,
    tryResolvePdfImageCombineHostWasmPath,
    type IPdfImageCombineHostWasmRunner,
} from '@node-runtime/pdfImageCombineHostWasmRunner';
import { loadStagedWasmFixture } from '../stagedWasmFixture';

function createPgmBytes(width: number, height: number, value: number): Uint8Array {
    const header = Buffer.from(`P5\n${width} ${height}\n255\n`, 'ascii');
    const body = Buffer.alloc(width * height, value);
    return new Uint8Array(Buffer.concat([header, body]));
}

function createPpmBytes(width: number, height: number, r: number, g: number, b: number): Uint8Array {
    const header = Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii');
    const body = Buffer.alloc(width * height * 3);
    for (let i = 0; i < width * height; i += 1) {
        body[i * 3] = r;
        body[i * 3 + 1] = g;
        body[i * 3 + 2] = b;
    }
    return new Uint8Array(Buffer.concat([header, body]));
}

function createPbmBytes(width: number, height: number, fillByte: number): Uint8Array {
    const header = Buffer.from(`P4\n${width} ${height}\n`, 'ascii');
    const rowStride = Math.ceil(width / 8);
    const body = Buffer.alloc(rowStride * height, fillByte);
    return new Uint8Array(Buffer.concat([header, body]));
}

function listStagedTempFiles(directory: string): string[] {
    return readdirSync(directory).filter((name) => name.includes('.evb-combine-wasm-') && name.endsWith('.tmp'));
}

describe('desktopPdfImageCombineHostWasm (W04-M1)', () => {
    let workDir: string;
    let wasmPath: string;
    let runner: IPdfImageCombineHostWasmRunner;

    beforeAll(() => {
        workDir = mkdtempSync(join(tmpdir(), 'evb-w04m1-test-'));
        const artifact = loadStagedWasmFixture('resources/wasm/evb-pdf-image-combine-host.wasm');
        wasmPath = artifact.path;
        runner = createPdfImageCombineHostWasmRunner(artifact.module);
    });

    afterAll(() => {
        runner?.dispose();
        if (workDir) {
            rmSync(workDir, { recursive: true, force: true });
        }
    });

    it('resolves the host WASM in unpackaged and packaged desktop resources', () => {
        const devRoot = join(workDir, 'dev-resolution');
        mkdirSync(join(devRoot, 'public', 'wasm'), { recursive: true });
        mkdirSync(join(devRoot, 'resources', 'wasm'), { recursive: true });
        writeFileSync(join(devRoot, 'public', 'wasm', 'evb-pdf-image-combine-host.wasm'), 'stale');
        writeFileSync(join(devRoot, 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm'), 'desktop');
        expect(
            tryResolvePdfImageCombineHostWasmPath({
                projectRoot: devRoot,
                currentDir: join(devRoot, 'electron', 'image'),
                isPackaged: false,
            }),
        ).toBe(join(devRoot, 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm'));

        const packagedResources = join(workDir, 'packaged-resources');
        mkdirSync(join(packagedResources, 'app.asar.unpacked', 'resources', 'wasm'), { recursive: true });
        writeFileSync(join(packagedResources, 'app.asar.unpacked', 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm'), 'unpacked');
        expect(
            tryResolvePdfImageCombineHostWasmPath({
                currentDir: join(packagedResources, 'app.asar', 'dist-electron'),
                isPackaged: true,
                resourcesPath: packagedResources,
            }),
        ).toBe(join(packagedResources, 'app.asar.unpacked', 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm'));
    });

    it('rejects late same-file, hard-link, and symlink aliases without touching destination or leaving staged files', () => {
        const pgm1 = join(workDir, 'alias-p1.pgm');
        const pgm2 = join(workDir, 'alias-p2.pgm');
        writeFileSync(pgm1, createPgmBytes(2, 2, 50));
        writeFileSync(pgm2, createPgmBytes(2, 2, 100));

        const originalSentinel = Buffer.from('%PDF-1.4\n%ORIGINAL-DESTINATION-SENTINEL\n%%EOF\n', 'ascii');
        const destPath = join(workDir, 'alias-destination.pgm');
        const hardLinkPath = join(workDir, 'alias-hardlink.pgm');
        const symlinkPath = join(workDir, 'alias-symlink.pgm');
        writeFileSync(destPath, originalSentinel);
        linkSync(destPath, hardLinkPath);
        symlinkSync(destPath, symlinkPath);

        for (const [label, lateAliasedInput] of [
            ['direct same-file', destPath],
            ['hard-link', hardLinkPath],
            ['symlink', symlinkPath],
        ] as const) {
            let caught: unknown;
            try {
                runner.combineImagesToFile({
                    inputPaths: [pgm1, pgm2, lateAliasedInput],
                    outputPath: destPath,
                });
            } catch (error) {
                caught = error;
            }
            expect(caught, label).toBeInstanceOf(PdfImageCombineHostNativeError);
            expect((caught as PdfImageCombineHostNativeError).code, label).toBe('native-failure');
            expect((caught as PdfImageCombineHostNativeError).message, label).toContain('Output aliases an input file');
            // Original destination MUST remain completely intact!
            expect(readFileSync(destPath).equals(originalSentinel), label).toBe(true);
            // Staged temp output MUST be cleaned up!
            expect(listStagedTempFiles(workDir), label).toEqual([]);
        }
    });

    it('fails with a typed io error on disk full (ENOSPC) without publishing partial output', () => {
        const pgm1 = join(workDir, 'enospc-p1.pgm');
        const pgm2 = join(workDir, 'enospc-p2.pgm');
        writeFileSync(pgm1, createPgmBytes(32, 32, 80));
        writeFileSync(pgm2, createPgmBytes(32, 32, 160));

        const existingDest = join(workDir, 'enospc-existing.pdf');
        const sentinel = Buffer.from('%PDF-1.4\n%INTACT-BEFORE-ENOSPC\n%%EOF\n', 'ascii');
        writeFileSync(existingDest, sentinel);

        let caught: unknown;
        try {
            runner.combineImagesToFile({
                inputPaths: [pgm1, pgm2],
                outputPath: existingDest,
                injectSinkWriteError: (_offset, _len) => {
                    const err = new Error('ENOSPC: no space left on device, write') as NodeJS.ErrnoException;
                    err.code = 'ENOSPC';
                    return err;
                },
            });
        } catch (error) {
            caught = error;
        }
        expect(caught).toBeInstanceOf(PdfImageCombineHostNativeError);
        expect((caught as PdfImageCombineHostNativeError).code).toBe('io');
        expect((caught as PdfImageCombineHostNativeError).message).toContain('ENOSPC');
        expect(readFileSync(existingDest).equals(sentinel)).toBe(true);
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('never overwrites an existing destination when aborted from the final progress callback (S2)', async () => {
        const inputs = [join(workDir, 'final-abort-p1.pgm'), join(workDir, 'final-abort-p2.pgm')];
        writeFileSync(inputs[0]!, createPgmBytes(16, 16, 60));
        writeFileSync(inputs[1]!, createPgmBytes(16, 16, 200));

        const existingDest = join(workDir, 'final-abort-destination.pdf');
        const sentinel = Buffer.from('%PDF-1.4\n%ORIGINAL-SENTINEL-MUST-SURVIVE-FINAL-ABORT\n%%EOF\n', 'ascii');
        writeFileSync(existingDest, sentinel);

        const abortController = new AbortController();
        let sawFinalProgress = false;
        let caught: unknown;
        try {
            await runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath: existingDest,
                signal: abortController.signal,
                onProgress: (event) => {
                    if (event.processed === event.total) {
                        sawFinalProgress = true;
                        abortController.abort();
                    }
                },
            });
        } catch (error) {
            caught = error;
        }

        expect(sawFinalProgress).toBe(true);
        expect(caught).toBeInstanceOf(PdfImageCombineHostNativeError);
        const abortErr = caught as PdfImageCombineHostNativeError;
        expect(abortErr.name).toBe('AbortError');
        expect(abortErr.cancelled).toBe(true);
        // Existing destination bytes MUST remain completely untouched!
        expect(readFileSync(existingDest).equals(sentinel)).toBe(true);
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('does not delete a pre-existing caller-supplied stagedOutputPath on EEXIST (S3)', () => {
        const pgm = join(workDir, 's3-input.pgm');
        writeFileSync(pgm, createPgmBytes(4, 4, 90));

        const preExistingStaged = join(workDir, 'pre-existing-staged-file.tmp');
        const sentinel = Buffer.from('DO-NOT-DELETE-PREEXISTING-STAGED-FILE', 'ascii');
        writeFileSync(preExistingStaged, sentinel);

        const outPath = join(workDir, 's3-out.pdf');
        let caught: unknown;
        try {
            runner.combineImagesToFile({
                inputPaths: [pgm],
                outputPath: outPath,
                stagedOutputPath: preExistingStaged,
            });
        } catch (error) {
            caught = error;
        }

        expect((caught as NodeJS.ErrnoException | undefined)?.code).toBe('EEXIST');
        expect(existsSync(preExistingStaged)).toBe(true);
        expect(readFileSync(preExistingStaged).equals(sentinel)).toBe(true);
        expect(existsSync(outPath)).toBe(false);
    });

    it('fans out multi-page image and compact-manifest jobs across worker_threads with byte-for-byte parity (W04-M2a)', async () => {
        const inputs: string[] = [];
        for (let i = 0; i < 12; i += 1) {
            const p = join(workDir, `par-page-${i}.ppm`);
            writeFileSync(p, createPpmBytes(32 + i * 2, 24 + i, (i * 19) % 255, (i * 41) % 255, (i * 73) % 255));
            inputs.push(p);
        }

        const singleOut = join(workDir, 'par-images-1t.pdf');
        const parallelOut = join(workDir, 'par-images-4t.pdf');
        const progressEvents: TPdfImageCombineProgress[] = [];

        const singleRes = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: inputs,
            outputPath: singleOut,
            maxWorkers: 1,
            defaultDpi: 150,
        });
        const parallelRes = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: inputs,
            outputPath: parallelOut,
            maxWorkers: 4,
            defaultDpi: 150,
            onProgress: (ev) => progressEvents.push(ev),
        });

        expect(singleRes.workerCount).toBe(1);
        expect(parallelRes.workerCount).toBeGreaterThan(1);
        expect(parallelRes.pageCount).toBe(12);
        const singleSha = createHash('sha256').update(readFileSync(singleOut)).digest('hex');
        const parallelSha = createHash('sha256').update(readFileSync(parallelOut)).digest('hex');
        expect(parallelSha).toBe(singleSha);
        expect(progressEvents.length).toBeGreaterThan(0);
        expect(progressEvents.at(-1)?.processed).toBe(12);
        expect(progressEvents.at(-1)?.total).toBe(12);

        const maskPath = join(workDir, 'par-mask.pbm');
        const bgPath = join(workDir, 'par-bg.ppm');
        writeFileSync(maskPath, createPbmBytes(32, 32, 0xaa));
        writeFileSync(bgPath, createPpmBytes(16, 16, 200, 180, 160));
        const lines: string[] = [];
        for (let i = 0; i < 10; i += 1) {
            if (i % 3 === 0) {
                lines.push(`mask\t72.0000\t72.0000\t${maskPath}`);
            } else if (i % 3 === 1) {
                lines.push(`layered-jpeg\t144.0000\t144.0000\t80\t${bgPath}\t${maskPath}`);
            } else {
                lines.push(`photo-jpeg\t144.0000\t144.0000\t85\t150\t${inputs[i]!}`);
            }
        }
        lines.push(`image\t144\t144\t${maskPath}\t12\t25\t120\t100`, `image-jpeg\t144\t144\t85\t${bgPath}\t9\t7\t123\t129`);
        const alphaPath = join(workDir, 'par-alpha.pgm');
        writeFileSync(alphaPath, Buffer.concat([Buffer.from('P5\n32 32\n255\n'), Buffer.alloc(32 * 32, 127)]));
        lines.push(
            `layered-jpeg\t144\t144\t85\t${bgPath}\t${maskPath}\t11\t21\t121\t101`,
            `soft-layered-jpeg\t144\t144\t85\t${bgPath}\t${alphaPath}\t12\t22\t122\t102`,
        );
        const manifestPath = join(workDir, 'par-compact.jsonl');
        writeFileSync(
            manifestPath,
            `${JSON.stringify({
                format: 'evb-pdf-image-combine-jsonl',
                schemaVersion: 1,
                pageCount: lines.length,
                provenanceStampHex: 'deadbeef',
            })}\n${lines.join('\n')}\n`,
        );

        const compactSingleOut = join(workDir, 'par-compact-1t.pdf');
        const compactParallelOut = join(workDir, 'par-compact-4t.pdf');
        await runPdfImageCombineHostInWorker({
            wasmPath,
            compactManifestPath: manifestPath,
            outputPath: compactSingleOut,
            maxWorkers: 1,
        });
        const compactParallelRes = await runPdfImageCombineHostInWorker({
            wasmPath,
            compactManifestPath: manifestPath,
            outputPath: compactParallelOut,
            maxWorkers: 4,
        });
        expect(compactParallelRes.workerCount).toBeGreaterThan(1);
        expect(createHash('sha256').update(readFileSync(compactParallelOut)).digest('hex')).toBe(
            createHash('sha256').update(readFileSync(compactSingleOut)).digest('hex'),
        );
        const saved = readFileSync(compactParallelOut).toString('latin1');
        expect(saved).toContain('/EVBScanCleanup (deadbeef)');
        expect(saved).toContain('120.0000 0 0 100.0000 12.0000 25.0000 cm');
        expect(saved).toContain('123.0000 0 0 129.0000 9.0000 7.0000 cm');
        expect(saved.split('121.0000 0 0 101.0000 11.0000 21.0000 cm')).toHaveLength(3);
        expect(saved.split('122.0000 0 0 102.0000 12.0000 22.0000 cm')).toHaveLength(3);
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('supports host-I/O multi-page TIFF combine, PNG/JPEG/single-TIFF encode with DPI, and Netpbm probe (W04-M2a)', async () => {
        const ppm1 = join(workDir, 'op-page-1.ppm');
        const ppm2 = join(workDir, 'op-page-2.ppm');
        const pbm = join(workDir, 'op-mask.pbm');
        const pgm = join(workDir, 'op-gray.pgm');
        writeFileSync(ppm1, createPpmBytes(16, 12, 220, 40, 20));
        writeFileSync(ppm2, createPpmBytes(12, 16, 30, 180, 90));
        writeFileSync(pbm, createPbmBytes(16, 8, 0xf0));
        writeFileSync(pgm, createPgmBytes(10, 10, 128));

        const tiffOutSync = join(workDir, 'op-combined-sync.tif');
        const tiffRes = runner.combineTiffToFile({
            inputPaths: [ppm1, ppm2],
            outputPath: tiffOutSync,
            dpi: 300,
        });
        expect(tiffRes.pageCount).toBe(2);
        const tiffBytes = readFileSync(tiffOutSync);
        const readIfdNumber = (ifd: unknown, tag: string): number | undefined => {
            const value = (ifd as Record<string, unknown> | undefined)?.[tag];
            return Array.isArray(value) && typeof value[0] === 'number' ? value[0] : undefined;
        };
        const ifds = UTIF.decode(tiffBytes);
        expect(ifds).toHaveLength(2);
        expect(readIfdNumber(ifds[0], 't256')).toBe(16);
        expect(readIfdNumber(ifds[0], 't257')).toBe(12);
        expect(readIfdNumber(ifds[1], 't256')).toBe(12);
        expect(readIfdNumber(ifds[1], 't257')).toBe(16);

        const tiffOutWorker = join(workDir, 'op-combined-worker.tif');
        const tiffWorkerRes = await runPdfImageCombineHostTiffInWorker({
            wasmPath,
            inputPaths: [ppm1, ppm2],
            outputPath: tiffOutWorker,
            dpi: 300,
        });
        expect(tiffWorkerRes.pageCount).toBe(2);
        expect(readFileSync(tiffOutWorker).equals(tiffBytes)).toBe(true);

        const pngOut = join(workDir, 'op-single.png');
        const pngRes = await runPdfImageCombineHostConvertImageInWorker({
            wasmPath,
            inputPath: ppm1,
            outputPath: pngOut,
            format: 'png',
            dpi: 300,
        });
        expect(pngRes.bytesWritten).toBeGreaterThan(24);
        const pngBytes = readFileSync(pngOut);
        expect(pngBytes.subarray(0, 8)).toEqual(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
        expect(pngBytes.includes(Buffer.from('pHYs', 'ascii'))).toBe(true);

        const jpgOut = join(workDir, 'op-single.jpg');
        const jpgRes = await runPdfImageCombineHostConvertImageInWorker({
            wasmPath,
            inputPath: ppm1,
            outputPath: jpgOut,
            format: 'jpeg',
            dpi: 240,
            jpegQuality: 85,
        });
        expect(jpgRes.bytesWritten).toBeGreaterThan(20);
        const jpgBytes = readFileSync(jpgOut);
        expect(jpgBytes[0]).toBe(0xff);
        expect(jpgBytes[1]).toBe(0xd8);

        const singleTiffOut = join(workDir, 'op-single.tif');
        const singleTiffRes = await runPdfImageCombineHostConvertImageInWorker({
            wasmPath,
            inputPath: ppm2,
            outputPath: singleTiffOut,
            format: 'tiff-single',
            dpi: 200,
        });
        expect(singleTiffRes.width).toBe(12);
        expect(singleTiffRes.height).toBe(16);
        expect(singleTiffRes.channels).toBe(3);
        const singleIfds = UTIF.decode(readFileSync(singleTiffOut));
        expect(singleIfds).toHaveLength(1);
        expect(readIfdNumber(singleIfds[0], 't256')).toBe(12);
        expect(readIfdNumber(singleIfds[0], 't257')).toBe(16);

        // S8 regression: 3x2 colorful RGB PPM -> tiff-single returns exact {width: 3, height: 2, channels: 3}
        const ppm3x2Path = join(workDir, 'op-3x2-rgb.ppm');
        const ppm3x2Header = Buffer.from('P6\n3 2\n255\n', 'ascii');
        const ppm3x2Body = Buffer.from([
            240, 10, 20, 220, 45, 30, 200, 80, 40,
            180, 115, 50, 160, 150, 60, 140, 185, 70,
        ]);
        writeFileSync(ppm3x2Path, Buffer.concat([ppm3x2Header, ppm3x2Body]));
        const tinyTiffWorkerOut = join(workDir, 'op-3x2-worker.tif');
        const tinyTiffWorkerRes = await runPdfImageCombineHostConvertImageInWorker({
            wasmPath,
            inputPath: ppm3x2Path,
            outputPath: tinyTiffWorkerOut,
            format: 'tiff-single',
            dpi: 300,
        });
        expect({
            width: tinyTiffWorkerRes.width,
            height: tinyTiffWorkerRes.height,
            channels: tinyTiffWorkerRes.channels,
        }).toEqual({ width: 3, height: 2, channels: 3 });
        expect(tinyTiffWorkerRes.bytesWritten).toBeGreaterThan(0);
        const tinyTiffSyncOut = join(workDir, 'op-3x2-sync.tif');
        const tinyTiffSyncRes = runner.convertImageToFile({
            inputPath: ppm3x2Path,
            outputPath: tinyTiffSyncOut,
            format: 'tiff-single',
            dpi: 300,
        });
        expect({
            width: tinyTiffSyncRes.width,
            height: tinyTiffSyncRes.height,
            channels: tinyTiffSyncRes.channels,
        }).toEqual({ width: 3, height: 2, channels: 3 });
        expect(readFileSync(tinyTiffWorkerOut).equals(readFileSync(tinyTiffSyncOut))).toBe(true);

        const p4Stats = runner.probeNetpbmFile({ inputPath: pbm });
        expect(p4Stats.magic).toBe('P4');
        expect(p4Stats.width).toBe(16);
        expect(p4Stats.height).toBe(8);
        expect(p4Stats.blackRatio).toBeCloseTo(0.5, 4);

        const p5Stats = await runPdfImageCombineHostProbeNetpbmInWorker({
            wasmPath,
            inputPath: pgm,
        });
        expect(p5Stats.magic).toBe('P5');
        expect(p5Stats.width).toBe(10);
        expect(p5Stats.height).toBe(10);
        expect(p5Stats.minChannel).toBe(128);
        expect(p5Stats.maxChannel).toBe(128);

        const p6Stats = runner.probeNetpbmFile({ inputPath: ppm1 });
        expect(p6Stats.magic).toBe('P6');
        expect(p6Stats.width).toBe(16);
        expect(p6Stats.height).toBe(12);
        expect(p6Stats.colorRatio).toBeCloseTo(1.0, 4);
        expect(p6Stats.dominantColor).toEqual([220, 40, 20]);

        const boundaryRgb = new Uint8Array([80, 55, 55, 80, 55, 55, 79, 55, 55]);
        const boundaryPath = join(workDir, 'dominant-rounding-boundary.ppm');
        writeFileSync(boundaryPath, encodePpmP6(3, 1, boundaryRgb));
        const rustBoundary = runner.probeNetpbmFile({ inputPath: boundaryPath });
        const tsBoundary = analyzeForegroundColorRaster(boundaryRgb, 3, 1);
        expect(tsBoundary).not.toBeNull();
        expect(rustBoundary.dominantColor).toEqual(tsBoundary!.dominantColor);
        expect(rustBoundary.dominantColor).toEqual([80, 55, 55]);
        expect(hasDjvuCompactForegroundColor(rustBoundary)).toBe(true);
        expect(hasDjvuCompactForegroundColor(tsBoundary!)).toBe(true);

        expect(listStagedTempFiles(workDir)).toEqual([]);
    });
});
