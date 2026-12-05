import {createHash} from 'node:crypto';
import {execFileSync, spawnSync} from 'node:child_process';
import {
    closeSync,
    existsSync,
    ftruncateSync,
    linkSync,
    mkdirSync,
    mkdtempSync,
    openSync,
    readdirSync,
    readFileSync,
    readSync,
    rmSync,
    statSync,
    symlinkSync,
    writeFileSync,
    writeSync,
} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {Worker} from 'node:worker_threads';
import {PDFDocument} from 'pdf-lib';
import UTIF from 'utif';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {buildTiffImageIfd, writeClassicUncompressedIfds} from '@pdf-core';
import type {TPdfImageCombineProgress} from '@contracts/pdfImageCombineProgress';
import {PDF_COMBINE_MAX_OUTPUT_BYTES} from '@contracts/pdfCombineOutputPolicy';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {
    createPdfImageCombineHostWasmRunner,
    loadPdfImageCombineHostWasmModuleSync,
    PDF_IMAGE_COMBINE_HOST_ABI_VERSION,
    PdfImageCombineHostNativeError,
    runPdfImageCombineHostConvertImageInWorker,
    runPdfImageCombineHostInWorker,
    runPdfImageCombineHostProbeNetpbmInWorker,
    runPdfImageCombineHostTiffInWorker,
    tryResolvePdfImageCombineHostWasmPath,
    type IHostWasmParallelDispatchEvent,
    type IPdfImageCombineHostWasmRunner,
} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {ensureHostWasmBuilt} from './ensureHostWasmFixture';

const PROJECT_ROOT = resolve(process.cwd());
const FOUR_GIB = 4 * 1024 * 1024 * 1024;
const TEN_GIB = 10 * 1024 * 1024 * 1024;
const MAX_CLASSIC_XREF_OFFSET = 9_999_999_999;

function hasBinary(command: string, versionArg = '--version'): boolean {
    const result = spawnSync(command, [versionArg], {stdio: 'ignore'});
    return result.error === undefined && result.status === 0;
}

function resolveNativeCombinerBinary(): string | null {
    const ext = process.platform === 'win32' ? '.exe' : '';
    const candidates = [
        join(PROJECT_ROOT, 'native', 'target', 'release', `evb-pdf-image-combine${ext}`),
        join(PROJECT_ROOT, 'native', 'target', 'debug', `evb-pdf-image-combine${ext}`),
    ];
    for (const candidate of candidates) {
        if (existsSync(candidate)) {
            return candidate;
        }
    }
    return null;
}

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

function createTwoFrameTiffBytes(): Uint8Array {
    const pages = [
        {
            width: 2,
            height: 2,
            dataLength: 12,
        },
        {
            width: 3,
            height: 1,
            dataLength: 9,
        },
    ];
    const buildRgbIfd = (page: (typeof pages)[number], dataOffset: number) => {
        const {t338: _extraSamples, ...ifd} = buildTiffImageIfd(page, dataOffset);
        return {
            ...ifd,
            t258: [8, 8, 8],
            t262: [2],
            t277: [3],
        };
    };
    const header = writeClassicUncompressedIfds(
        pages.map((page) => buildRgbIfd(page, 0)),
    );
    const encoded = writeClassicUncompressedIfds(
        pages.map((page, index) =>
            buildRgbIfd(
                page,
                header.byteLength + pages.slice(0, index).reduce((sum, prev) => sum + prev.dataLength, 0),
            ),
        ),
    );
    const bytes = new Uint8Array(encoded.byteLength + 21);
    bytes.set(encoded);
    bytes.set(
        Uint8Array.of(255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0),
        encoded.byteLength,
    );
    bytes.set(
        Uint8Array.of(10, 20, 30, 40, 50, 60, 70, 80, 90),
        encoded.byteLength + 12,
    );
    return bytes;
}

function readTailBytes(filePath: string, maxLen: number): Buffer {
    const st = statSync(filePath);
    const length = Math.min(st.size, maxLen);
    const offset = Math.max(0, st.size - length);
    const fd = openSync(filePath, 'r');
    try {
        const buf = Buffer.alloc(length);
        readSync(fd, buf, 0, length, BigInt(offset));
        return buf;
    } finally {
        closeSync(fd);
    }
}

function readRangeSync(filePath: string, offset: number, length: number): Buffer {
    const fd = openSync(filePath, 'r');
    try {
        const buf = Buffer.alloc(length);
        readSync(fd, buf, 0, length, BigInt(offset));
        return buf;
    } finally {
        closeSync(fd);
    }
}

function listStagedTempFiles(directory: string): string[] {
    return readdirSync(directory).filter((name) => name.includes('.evb-combine-wasm-') && name.endsWith('.tmp'));
}

describe('desktopPdfImageCombineHostWasm (W04-M1)', () => {
    let workDir: string;
    let wasmPath: string;
    let wasmModule: WebAssembly.Module;
    let runner: IPdfImageCombineHostWasmRunner;
    let jp2Bytes: Uint8Array;
    let jpegBytes: Uint8Array;

    beforeAll(() => {
        workDir = mkdtempSync(join(tmpdir(), 'evb-w04m1-test-'));
        wasmPath = ensureHostWasmBuilt(PROJECT_ROOT);
        wasmModule = loadPdfImageCombineHostWasmModuleSync(wasmPath);
        runner = createPdfImageCombineHostWasmRunner(wasmModule);
        jp2Bytes = new Uint8Array(
            Buffer.from(
                readFileSync(join(PROJECT_ROOT, 'tests/fixtures/electron/jp2-rgb-scan.jp2.b64'), 'utf8').trim(),
                'base64',
            ),
        );
        jpegBytes = new Uint8Array(
            readFileSync(join(PROJECT_ROOT, 'tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg')),
        );
    });

    afterAll(() => {
        runner?.dispose();
        if (workDir) {
            rmSync(workDir, {recursive: true, force: true});
        }
    });

    it('keeps browser artifact zero-import while exposing host-I/O ABI on host artifact', () => {
        const browserWasmPath = join(PROJECT_ROOT, 'public/wasm/evb-pdf-image-combine.wasm');
        if (existsSync(browserWasmPath)) {
            const browserMod = new WebAssembly.Module(readFileSync(browserWasmPath));
            expect(WebAssembly.Module.imports(browserMod)).toEqual([]);
            const browserInstance = new WebAssembly.Instance(browserMod);
            expect(typeof browserInstance.exports.evb_pdf_image_combine_build_pdf).toBe('function');
        }
        const hostImports = WebAssembly.Module.imports(wasmModule);
        expect(hostImports.every((entry) => entry.module === 'evb_host')).toBe(true);
        expect(hostImports.map((entry) => entry.name).sort()).toEqual([
            'evb_host_input_close',
            'evb_host_input_len',
            'evb_host_input_open',
            'evb_host_input_read',
            'evb_host_last_error',
            'evb_host_progress',
            'evb_host_sink_write',
            'evb_host_sink_zero_fill',
        ]);
        const hostExports = new Set(WebAssembly.Module.exports(wasmModule).map((entry) => entry.name));
        expect(hostExports.has('evb_pdf_image_combine_host_abi_version')).toBe(true);
        expect(hostExports.has('evb_pdf_image_combine_build_pdf_host')).toBe(true);
        expect(PDF_IMAGE_COMBINE_HOST_ABI_VERSION).toBe(1);

        // Desktop packages its copy from resources/wasm; the browser deploys the same build from public/wasm and
        // desktop never resolves that one.
        const publicHostPath = join(PROJECT_ROOT, 'public/wasm/evb-pdf-image-combine-host.wasm');
        const desktopHostPath = join(PROJECT_ROOT, 'resources/wasm/evb-pdf-image-combine-host.wasm');
        if (existsSync(publicHostPath) && existsSync(desktopHostPath)) {
            expect(readFileSync(publicHostPath).equals(readFileSync(desktopHostPath))).toBe(true);
        }
        const devRoot = join(workDir, 'dev-resolution');
        mkdirSync(join(devRoot, 'public', 'wasm'), {recursive: true});
        mkdirSync(join(devRoot, 'resources', 'wasm'), {recursive: true});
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
        mkdirSync(join(packagedResources, 'app.asar.unpacked', 'resources', 'wasm'), {recursive: true});
        writeFileSync(join(packagedResources, 'app.asar.unpacked', 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm'), 'unpacked');
        expect(
            tryResolvePdfImageCombineHostWasmPath({
                currentDir: join(packagedResources, 'app.asar', 'dist-electron'),
                isPackaged: true,
                resourcesPath: packagedResources,
            }),
        ).toBe(join(packagedResources, 'app.asar.unpacked', 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm'));
    });

    it('reads synthetically past 4 GiB and writes a file-backed PDF past 4 GiB across the 32-bit boundary', () => {
        // 1. Synthetic host read straddling 4 GiB (0x1_0000_0000).
        const sparseInputPath = join(workDir, 'sparse-4gib-read.bin');
        const payload = Buffer.from('LOWER-SIDE-OF-4GIB-BOUNDARY|UPPER-SIDE-OF-4GIB-BOUNDARY', 'ascii');
        const readStart = FOUR_GIB - 27;
        const fd = openSync(sparseInputPath, 'w+');
        try {
            ftruncateSync(fd, FOUR_GIB + 8192);
            writeSync(fd, payload, 0, payload.byteLength, readStart);
        } finally {
            closeSync(fd);
        }
        const readBack = runner.readHostSourceRange({
            path: sparseInputPath,
            offset: readStart,
            length: payload.byteLength,
        });
        expect(Buffer.from(readBack).equals(payload)).toBe(true);

        // 2. File-backed PDF write straddling 4 GiB: page 1 below 4 GiB, sparse gap crossing 4 GiB, page 2 above 4 GiB.
        const page1Path = join(workDir, 'before-4gib.pgm');
        const page2Path = join(workDir, 'after-4gib.pgm');
        const out4GibPath = join(workDir, 'combined-over-4gib.pdf');
        writeFileSync(page1Path, createPgmBytes(4, 4, 42));
        writeFileSync(page2Path, createPgmBytes(6, 4, 210));

        const result = runner.combineImagesToFile({
            inputPaths: [page1Path, page2Path],
            outputPath: out4GibPath,
            maxOutputBytes: Number.MAX_SAFE_INTEGER,
            allowLargeOutput: true,
            sparseFiller: {
                afterPageSpecs: 1,
                byteLength: FOUR_GIB + 4096,
            },
        });

        expect(result.pageCount).toBe(2);
        expect(result.logicalOutputBytes).toBeGreaterThan(FOUR_GIB);
        expect(result.bytesWritten).toBe(result.logicalOutputBytes);
        expect(result.allocatedOutputDiskBytes).toBeLessThan(2 * 1024 * 1024);
        expect(result.wasmLinearMemoryHighWaterBytes).toBeLessThan(64 * 1024 * 1024);

        // Verify bytes on BOTH sides of the 32-bit boundary.
        const head = readRangeSync(out4GibPath, 0, 512).toString('latin1');
        expect(head.startsWith('%PDF-1.4\n')).toBe(true);
        expect(head).toContain('/MediaBox [0 0 4.0000 4.0000]');
        const tail = readTailBytes(out4GibPath, 2048).toString('latin1');
        expect(tail).toContain('/MediaBox [0 0 6.0000 4.0000]');
        expect(tail).toContain('/Count 2');
        expect(tail).toContain('xref\n');
        expect(tail).toContain('%%EOF\n');

        if (hasBinary('qpdf')) {
            const check = spawnSync('qpdf', ['--check', out4GibPath], {encoding: 'utf8'});
            expect(check.status, check.stderr).toBe(0);
        }
        const info = execFileSync(resolveExternalPdfOracle('pdfinfo'), [out4GibPath], {encoding: 'utf8'});
        expect(info).toMatch(/Pages:\s+2/u);
    });

    it('guards classic xref at <= 9,999,999,999 vs PDF 1.5 xref stream above 9,999,999,999 and opens in independent readers', async () => {
        const pgmPath = join(workDir, 'xref-page.pgm');
        writeFileSync(pgmPath, createPgmBytes(2, 2, 128));

        // Probe exact overhead with a 10-digit filler (9,000,000,000) so digit counts match at boundary.
        const probePath = join(workDir, 'xref-probe.pdf');
        const probeResult = runner.combineImagesToFile({
            inputPaths: [pgmPath],
            outputPath: probePath,
            maxOutputBytes: Number.MAX_SAFE_INTEGER,
            allowLargeOutput: true,
            sparseFiller: {
                afterPageSpecs: 0,
                byteLength: 9_000_000_000,
            },
        });
        const overhead = probeResult.bytesWritten - 9_000_000_000;
        const exactClassicFiller = MAX_CLASSIC_XREF_OFFSET - overhead;

        // Lower side: exact 9,999,999,999 bytes -> classic xref table preserved.
        const lowerPath = join(workDir, 'xref-exact-classic.pdf');
        const lowerResult = runner.combineImagesToFile({
            inputPaths: [pgmPath],
            outputPath: lowerPath,
            maxOutputBytes: Number.MAX_SAFE_INTEGER,
            allowLargeOutput: true,
            sparseFiller: {
                afterPageSpecs: 0,
                byteLength: exactClassicFiller,
            },
        });
        expect(lowerResult.bytesWritten).toBe(MAX_CLASSIC_XREF_OFFSET);
        expect(lowerResult.logicalOutputBytes).toBe(MAX_CLASSIC_XREF_OFFSET);
        const lowerTail = readTailBytes(lowerPath, 2048).toString('latin1');
        expect(lowerTail).toContain('\nxref\n');
        expect(lowerTail).not.toContain('/Type /XRef');

        // Upper side: +1 byte past classic limit -> PDF 1.5 /Type /XRef stream with /W [1 8 2].
        const upperPath = join(workDir, 'xref-stream-upper.pdf');
        const upperResult = runner.combineImagesToFile({
            inputPaths: [pgmPath],
            outputPath: upperPath,
            maxOutputBytes: Number.MAX_SAFE_INTEGER,
            allowLargeOutput: true,
            sparseFiller: {
                afterPageSpecs: 0,
                byteLength: exactClassicFiller + 1,
            },
        });
        expect(upperResult.bytesWritten).toBeGreaterThan(MAX_CLASSIC_XREF_OFFSET);
        const upperTail = readTailBytes(upperPath, 2048).toString('latin1');
        expect(upperTail).toContain('/Type /XRef');
        expect(upperTail).toContain('/W [1 8 2]');
        expect(upperTail).toContain('/Version /1.5');
        expect(upperTail).not.toContain('\nxref\n');

        // >10 GiB sparse stream-form output opened in independent readers: qpdf, pdfinfo, and pdfjs-dist!
        const over10GibPath = join(workDir, 'xref-stream-10gib.pdf');
        const over10GibResult = runner.combineImagesToFile({
            inputPaths: [pgmPath],
            outputPath: over10GibPath,
            maxOutputBytes: Number.MAX_SAFE_INTEGER,
            allowLargeOutput: true,
            provenanceStampHex: '0123456789abcdef',
            sparseFiller: {
                afterPageSpecs: 0,
                byteLength: TEN_GIB + 4096,
            },
        });
        expect(over10GibResult.logicalOutputBytes).toBeGreaterThan(TEN_GIB);
        expect(over10GibResult.allocatedOutputDiskBytes).toBeLessThan(2 * 1024 * 1024);

        if (hasBinary('qpdf')) {
            const check = spawnSync('qpdf', ['--check', over10GibPath], {encoding: 'utf8'});
            expect(check.status, check.stderr).toBe(0);
        }
        const info = execFileSync(resolveExternalPdfOracle('pdfinfo'), [over10GibPath], {encoding: 'utf8'});
        expect(info).toMatch(/Pages:\s+1/u);

        // Independent reader #3: pdfjs-dist positional range transport reading the >10 GiB file directly from disk!
        const pdfjsLib = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const fileLen = statSync(over10GibPath).size;
        const rangeFd = openSync(over10GibPath, 'r');
        try {
            const transport = new pdfjsLib.PDFDataRangeTransport(fileLen, null);
            transport.requestDataRange = (begin: number, end: number) => {
                const chunkLen = Math.max(0, end - begin);
                const chunk = new Uint8Array(chunkLen);
                if (chunkLen > 0) {
                    readSync(rangeFd, chunk, 0, chunkLen, BigInt(begin));
                }
                transport.onDataRange(begin, chunk);
            };
            const loadingTask = pdfjsLib.getDocument({
                range: transport,
                disableStream: true,
                disableAutoFetch: true,
                useSystemFonts: false,
            });
            const doc = await loadingTask.promise;
            expect(doc.numPages).toBe(1);
            const page = await doc.getPage(1);
            const viewport = page.getViewport({scale: 1});
            expect(viewport.width).toBe(2);
            expect(viewport.height).toBe(2);
            await loadingTask.destroy();
        } finally {
            closeSync(rangeFd);
        }
    });

    it('preserves caller size policy: 512 MiB per-input cap, 16 MiB byte-return cap, and exclusive large-page admission', () => {
        // 1. Normal import refuses a >512 MiB file upfront (sparse 512 MiB + 1 byte file -> 0 disk blocks).
        const oversizedInputPath = join(workDir, 'oversized-513mib.jpg');
        const fd = openSync(oversizedInputPath, 'w+');
        try {
            ftruncateSync(fd, 512 * 1024 * 1024 + 1);
        } finally {
            closeSync(fd);
        }
        const oversizedOutPath = join(workDir, 'oversized-out.pdf');
        let caughtOversized: unknown;
        try {
            runner.combineImagesToFile({
                inputPaths: [oversizedInputPath],
                outputPath: oversizedOutPath,
            });
        } catch (error) {
            caughtOversized = error;
        }
        expect(caughtOversized).toBeInstanceOf(PdfImageCombineHostNativeError);
        expect((caughtOversized as PdfImageCombineHostNativeError).code).toBe('too-large');
        expect(existsSync(oversizedOutPath)).toBe(false);
        expect(listStagedTempFiles(workDir)).toEqual([]);

        // 2. Returned-byte caller enforces the shared 16 MiB cap (allowLargeOutput: false).
        // Construct a valid >16 MiB JPEG by inserting COM comment segments (same pattern as wasm.rs tests).
        const chunks: Buffer[] = [Buffer.from(jpegBytes.subarray(0, 2))];
        const comHeader = Buffer.from([0xff, 0xfe, 0xff, 0xff]);
        const comBody = Buffer.alloc(65533, 0x41);
        for (let i = 0; i < 270; i += 1) {
            chunks.push(comHeader, comBody);
        }
        chunks.push(Buffer.from(jpegBytes.subarray(2)));
        const bigJpegPath = join(workDir, 'big-17mib.jpg');
        writeFileSync(bigJpegPath, Buffer.concat(chunks));
        expect(statSync(bigJpegPath).size).toBeGreaterThan(PDF_COMBINE_MAX_OUTPUT_BYTES);

        let caughtByteCap: unknown;
        try {
            runner.combineImagesToBytes({
                inputPaths: [bigJpegPath],
                stagingDir: workDir,
            });
        } catch (error) {
            caughtByteCap = error;
        }
        expect(caughtByteCap).toBeInstanceOf(PdfImageCombineHostNativeError);
        expect((caughtByteCap as PdfImageCombineHostNativeError).code).toBe('too-large');

        // Same >16 MiB input SUCCEEDS in file-backed mode (allowLargeOutput: true)!
        const fileBackedBigOut = join(workDir, 'big-17mib-file-backed.pdf');
        const bigFileResult = runner.combineImagesToFile({
            inputPaths: [bigJpegPath],
            outputPath: fileBackedBigOut,
            allowLargeOutput: true,
        });
        expect(bigFileResult.pageCount).toBe(1);
        expect(bigFileResult.logicalOutputBytes).toBeGreaterThan(PDF_COMBINE_MAX_OUTPUT_BYTES);

        // 3. Exclusive large-page admission (`lib.rs:1853`) vs wasm32 per-instance allocation ceiling.
        const largePpmPath = join(workDir, 'exclusive-page.ppm');
        writeFileSync(largePpmPath, createPpmBytes(256, 256, 90, 140, 200));
        const exclusiveOutPath = join(workDir, 'exclusive-admitted.pdf');
        const exclusiveResult = runner.combineImagesToFile({
            inputPaths: [largePpmPath],
            outputPath: exclusiveOutPath,
            maxInFlightBytes: 64 * 1024, // 64 KiB ordinary share -> 256x256 RGB page needs exclusive admission
            maxExclusivePageBytes: 32 * 1024 * 1024,
        });
        expect(exclusiveResult.pageCount).toBe(1);
        expect(exclusiveResult.exclusiveAdmissions).toBe(1);
        expect(exclusiveResult.peakInFlightBytes).toBeGreaterThan(64 * 1024);
        expect(exclusiveResult.peakOpenFds).toBeLessThanOrEqual(2);

        // Same page rejected cleanly with `too-large` when above `maxExclusivePageBytes` ceiling.
        const ceilingOutPath = join(workDir, 'exclusive-ceiling-refused.pdf');
        let caughtCeiling: unknown;
        try {
            runner.combineImagesToFile({
                inputPaths: [largePpmPath],
                outputPath: ceilingOutPath,
                maxInFlightBytes: 64 * 1024,
                maxExclusivePageBytes: 128 * 1024,
            });
        } catch (error) {
            caughtCeiling = error;
        }
        expect(caughtCeiling).toBeInstanceOf(PdfImageCombineHostNativeError);
        expect((caughtCeiling as PdfImageCombineHostNativeError).code).toBe('too-large');
        expect(existsSync(ceilingOutPath)).toBe(false);
    });

    it('matches native CLI for JPEG/JPX pass-through, first/late JPX PDF 1.5 structure, masks, and multi-frame TIFF', async () => {
        const nativeCli = resolveNativeCombinerBinary();
        const jpegPath = join(workDir, 'photo.jpg');
        const jp2Path = join(workDir, 'scan.jp2');
        const pgmPath = join(workDir, 'gray.pgm');
        const pbmPath = join(workDir, 'mask.pbm');
        const ppmPath = join(workDir, 'bg.ppm');
        const tiffPath = join(workDir, 'two-frame.tiff');
        writeFileSync(jpegPath, jpegBytes);
        writeFileSync(jp2Path, jp2Bytes);
        writeFileSync(pgmPath, createPgmBytes(16, 16, 110));
        writeFileSync(pbmPath, createPbmBytes(16, 16, 0xaa));
        writeFileSync(ppmPath, createPpmBytes(16, 16, 200, 180, 160));
        writeFileSync(tiffPath, createTwoFrameTiffBytes());

        // 1. First-JPX (%PDF-1.5 header) + JPEG + multi-frame TIFF + progress reporting.
        const progressEvents: TPdfImageCombineProgress[] = [];
        const wasmFirstJpxOut = join(workDir, 'wasm-first-jpx.pdf');
        const firstJpxResult = runner.combineImagesToFile({
            inputPaths: [jp2Path, jpegPath, tiffPath],
            outputPath: wasmFirstJpxOut,
            onProgress: (event) => progressEvents.push(event),
        });
        expect(firstJpxResult.pageCount).toBe(4); // 1 JP2 + 1 JPEG + 2 TIFF frames
        expect(firstJpxResult.processedSpecs).toBe(3);
        expect(progressEvents.map((e) => e.processed)).toEqual([1, 2, 3]);
        expect(progressEvents.at(-1)?.percent).toBe(100);

        const wasmFirstJpxBytes = readFileSync(wasmFirstJpxOut);
        expect(wasmFirstJpxBytes.subarray(0, 9).toString('latin1')).toBe('%PDF-1.5\n');
        expect(wasmFirstJpxBytes.includes(Buffer.from(jp2Bytes))).toBe(true);
        expect(wasmFirstJpxBytes.includes(Buffer.from(jpegBytes))).toBe(true);
        const firstDoc = await PDFDocument.load(wasmFirstJpxBytes);
        expect(firstDoc.getPageCount()).toBe(4);
        expect(firstDoc.getPage(2).getSize()).toEqual({width: 2, height: 2});
        expect(firstDoc.getPage(3).getSize()).toEqual({width: 3, height: 1});

        if (nativeCli) {
            const cliFirstJpxOut = join(workDir, 'cli-first-jpx.pdf');
            execFileSync(nativeCli, ['--output', cliFirstJpxOut, jp2Path, jpegPath, tiffPath], {
                env: {...process.env, EVB_PDF_COMBINE_OUTPUT_MODE: 'file-backed'},
            });
            expect(Buffer.compare(wasmFirstJpxBytes, readFileSync(cliFirstJpxOut))).toBe(0);
        }

        // 2. Late-JPX: %PDF-1.4 header + /Version /1.5 replacement catalog + trailer /Root + classic xref.
        const wasmLateJpxOut = join(workDir, 'wasm-late-jpx.pdf');
        runner.combineImagesToFile({
            inputPaths: [pgmPath, jp2Path],
            outputPath: wasmLateJpxOut,
        });
        const wasmLateJpxBytes = readFileSync(wasmLateJpxOut);
        const lateText = wasmLateJpxBytes.toString('latin1');
        expect(lateText.startsWith('%PDF-1.4\n')).toBe(true);
        expect(lateText).toContain('/Type /Catalog /Version /1.5 /Pages 2 0 R');
        expect(lateText).toContain('\nxref\n');
        expect(lateText).not.toContain('/Root 1 0 R');
        expect(wasmLateJpxBytes.includes(Buffer.from(jp2Bytes))).toBe(true);

        if (nativeCli) {
            const cliLateJpxOut = join(workDir, 'cli-late-jpx.pdf');
            execFileSync(nativeCli, ['--output', cliLateJpxOut, pgmPath, jp2Path], {
                env: {...process.env, EVB_PDF_COMBINE_OUTPUT_MODE: 'file-backed'},
            });
            expect(Buffer.compare(wasmLateJpxBytes, readFileSync(cliLateJpxOut))).toBe(0);
        }

        // 3. Compact manifest (masks, layered-jpeg, layered-color-jpeg, soft-layered-jpeg, image-bilevel) parity vs CLI.
        const manifestLines = [
            `mask\t72.0000\t72.0000\t${pbmPath}`,
            `image-bilevel\t72.0000\t72.0000\t${pbmPath}`,
            `layered-jpeg\t72.0000\t72.0000\t85\t${ppmPath}\t${pbmPath}`,
            `layered-color-jpeg\t72.0000\t72.0000\t85\t${ppmPath}\t${pbmPath}\t12\t34\t56`,
            `soft-layered-jpeg\t72.0000\t72.0000\t85\t${ppmPath}\t${pgmPath}`,
        ];
        const jsonlManifestPath = join(workDir, 'compact-manifest.jsonl');
        writeFileSync(
            jsonlManifestPath,
            `${JSON.stringify({
                format: 'evb-pdf-image-combine-jsonl',
                schemaVersion: 1,
                pageCount: manifestLines.length,
                provenanceStampHex: 'deadbeef',
            })}\n${manifestLines.join('\n')}\n`,
        );
        const wasmManifestOut = join(workDir, 'wasm-manifest.pdf');
        const manifestResult = runner.combineCompactManifestFileToFile(jsonlManifestPath, {
            outputPath: wasmManifestOut,
        });
        expect(manifestResult.pageCount).toBe(5);
        const wasmManifestBytes = readFileSync(wasmManifestOut);
        expect(wasmManifestBytes.toString('latin1')).toContain('/EVBScanCleanup (deadbeef)');

        if (nativeCli) {
            const cliManifestOut = join(workDir, 'cli-manifest.pdf');
            execFileSync(nativeCli, ['--compact-manifest', jsonlManifestPath, '--output', cliManifestOut], {
                env: {...process.env, EVB_PDF_COMBINE_OUTPUT_MODE: 'file-backed'},
            });
            expect(Buffer.compare(wasmManifestBytes, readFileSync(cliManifestOut))).toBe(0);
        }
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

    it('removes staged output only after cancellation/worker termination settles (K1)', async () => {
        const inputs = Array.from({length: 6}, (_, idx) => {
            const p = join(workDir, `cancel-p${idx + 1}.pgm`);
            writeFileSync(p, createPgmBytes(32, 32, (idx * 35) % 256));
            return p;
        });

        // 1. Synchronous cooperative cancellation after page 2.
        const coopOut = join(workDir, 'cancel-coop.pdf');
        let seenProgress = 0;
        let caughtCoop: unknown;
        try {
            runner.combineImagesToFile({
                inputPaths: inputs,
                outputPath: coopOut,
                onProgress: (event) => {
                    seenProgress = event.processed;
                },
                isCancelled: () => seenProgress >= 2,
            });
        } catch (error) {
            caughtCoop = error;
        }
        expect(caughtCoop).toBeInstanceOf(PdfImageCombineHostNativeError);
        expect((caughtCoop as PdfImageCombineHostNativeError).cancelled).toBe(true);
        expect(existsSync(coopOut)).toBe(false);
        expect(listStagedTempFiles(workDir)).toEqual([]);

        // 2. Killable worker-thread cancellation: abort after first progress event, wait for worker.terminate(), verify cleanup.
        const workerOut = join(workDir, 'cancel-worker.pdf');
        const abortController = new AbortController();
        let workerProgressCount = 0;
        await expect(
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath: workerOut,
                signal: abortController.signal,
                debugDelayPerPageMs: 150,
                onProgress: (event) => {
                    workerProgressCount = event.processed;
                    if (event.processed >= 1 && !abortController.signal.aborted) {
                        abortController.abort();
                    }
                },
            }),
        ).rejects.toThrow(/cancelled/iu);

        expect(workerProgressCount).toBeGreaterThanOrEqual(1);
        expect(existsSync(workerOut)).toBe(false);
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('resolves ordinary worker success and surfaces missing input without exit-code masking (S1)', async () => {
        const pgm1 = join(workDir, 'worker-ok-p1.pgm');
        const pgm2 = join(workDir, 'worker-ok-p2.pgm');
        writeFileSync(pgm1, createPgmBytes(8, 6, 75));
        writeFileSync(pgm2, createPgmBytes(10, 4, 180));

        // 1. Ordinary worker success must publish output and resolve cleanly.
        const successOut = join(workDir, 'worker-ok.pdf');
        const progressEvents: TPdfImageCombineProgress[] = [];
        const result = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: [pgm1, pgm2],
            outputPath: successOut,
            onProgress: (event) => progressEvents.push(event),
        });
        expect(result.outputPath).toBe(successOut);
        expect(result.pageCount).toBe(2);
        expect(result.processedSpecs).toBe(2);
        expect(progressEvents.map((event) => event.processed)).toEqual([1, 2]);
        expect(existsSync(successOut)).toBe(true);
        expect(listStagedTempFiles(workDir)).toEqual([]);
        const doc = await PDFDocument.load(readFileSync(successOut));
        expect(doc.getPageCount()).toBe(2);

        // 2. Missing input must reject with typed io/ENOENT error, never masked as unexpected exit code 1.
        const missingInput = join(workDir, 'does-not-exist-s1.pgm');
        const missingOut = join(workDir, 'worker-missing-out.pdf');
        let caughtMissing: unknown;
        try {
            await runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: [missingInput],
                outputPath: missingOut,
            });
        } catch (error) {
            caughtMissing = error;
        }
        expect(caughtMissing).toBeInstanceOf(PdfImageCombineHostNativeError);
        const missingErr = caughtMissing as PdfImageCombineHostNativeError;
        expect(missingErr.code).toBe('io');
        expect(missingErr.message).toMatch(/ENOENT|no such file/iu);
        expect(missingErr.message).not.toContain('exited unexpectedly');
        expect(existsSync(missingOut)).toBe(false);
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

    it('accepts 64-bit desktop policy limits above u32::MAX on wasm32 (S4)', async () => {
        const pbmPath = join(workDir, 's4-tiny.pbm');
        writeFileSync(pbmPath, createPbmBytes(8, 4, 0xaa));

        const outPath = join(workDir, 's4-high-limits.pdf');
        const result = runner.combineImagesToFile({
            inputPaths: [pbmPath],
            outputPath: outPath,
            maxPages: Number.MAX_SAFE_INTEGER,
            maxInputBytes: 4_294_967_296,
        });
        expect(result.pageCount).toBe(1);
        const doc = await PDFDocument.load(readFileSync(outPath));
        expect(doc.getPageCount()).toBe(1);
    });

    it('preserves per-page memory ceiling refusal and compact manifest /EVBScanCleanup stamp in worker mode (S5)', async () => {
        // 1. Small per-page exclusive memory ceiling refusal through runPdfImageCombineHostInWorker.
        const largePpm = join(workDir, 's5-worker-large.ppm');
        writeFileSync(largePpm, createPpmBytes(256, 256, 40, 120, 210));
        const refusedOut = join(workDir, 's5-worker-refused.pdf');

        let caughtCeiling: unknown;
        try {
            await runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: [largePpm],
                outputPath: refusedOut,
                maxInFlightBytes: 64 * 1024,
                maxExclusivePageBytes: 128 * 1024,
            });
        } catch (error) {
            caughtCeiling = error;
        }
        expect(caughtCeiling).toBeInstanceOf(PdfImageCombineHostNativeError);
        expect((caughtCeiling as PdfImageCombineHostNativeError).code).toBe('too-large');
        expect(existsSync(refusedOut)).toBe(false);
        expect(listStagedTempFiles(workDir)).toEqual([]);

        // 2. Stamped compact manifest /EVBScanCleanup preservation through runPdfImageCombineHostInWorker.
        const pbmPath = join(workDir, 's5-worker-mask.pbm');
        writeFileSync(pbmPath, createPbmBytes(16, 16, 0x55));
        const manifestLines = [`image-bilevel\t72.0000\t72.0000\t${pbmPath}`];
        const jsonlManifestPath = join(workDir, 's5-worker-stamped.jsonl');
        writeFileSync(
            jsonlManifestPath,
            `${JSON.stringify({
                format: 'evb-pdf-image-combine-jsonl',
                schemaVersion: 1,
                pageCount: manifestLines.length,
                provenanceStampHex: 'cafebabe',
            })}\n${manifestLines.join('\n')}\n`,
        );

        const stampedFromFileOut = join(workDir, 's5-worker-stamped-file.pdf');
        const stampedFileResult = await runPdfImageCombineHostInWorker({
            wasmPath,
            compactManifestPath: jsonlManifestPath,
            outputPath: stampedFromFileOut,
        });
        expect(stampedFileResult.pageCount).toBe(1);
        expect(readFileSync(stampedFromFileOut).toString('latin1')).toContain('/EVBScanCleanup (cafebabe)');

        const stampedFromLinesOut = join(workDir, 's5-worker-stamped-lines.pdf');
        const stampedLinesResult = await runPdfImageCombineHostInWorker({
            wasmPath,
            compactManifestLines: manifestLines,
            provenanceStampHex: '0123abcd',
            outputPath: stampedFromLinesOut,
        });
        expect(stampedLinesResult.pageCount).toBe(1);
        expect(readFileSync(stampedFromLinesOut).toString('latin1')).toContain('/EVBScanCleanup (0123abcd)');
        expect(listStagedTempFiles(workDir)).toEqual([]);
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
        expect(readFileSync(compactParallelOut).toString('latin1')).toContain('/EVBScanCleanup (deadbeef)');
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('enforces K1 proven worker exit on parallel abort and K4 alias rejection (W04-M2a)', async () => {
        const inputs: string[] = [];
        for (let i = 0; i < 12; i += 1) {
            const p = join(workDir, `par-k1-${i}.ppm`);
            writeFileSync(p, createPpmBytes(64, 64, 50 + i * 10, 120, 200));
            inputs.push(p);
        }

        await expect(
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath: inputs[3]!,
                maxWorkers: 4,
            }),
        ).rejects.toThrow(/alias/iu);

        const dest = join(workDir, 'par-k1-dest.pdf');
        const sentinel = Buffer.from('%PDF-1.4\n%PAR-SENTINEL\n%%EOF\n', 'ascii');
        writeFileSync(dest, sentinel);
        const controller = new AbortController();
        const proofs: Array<Promise<boolean>> = [];
        await expect(
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath: dest,
                maxWorkers: 4,
                signal: controller.signal,
                onTerminationProof: (proof) => proofs.push(proof),
                onProgress: (ev) => {
                    if (ev.processed >= 1) {
                        controller.abort();
                    }
                },
            }),
        ).rejects.toMatchObject({
            name: 'AbortError',
            cancelled: true,
        });
        expect(proofs.length).toBeGreaterThan(0);
        expect((await Promise.all(proofs)).every(Boolean)).toBe(true);
        expect(readFileSync(dest).equals(sentinel)).toBe(true);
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
        }).toEqual({width: 3, height: 2, channels: 3});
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
        }).toEqual({width: 3, height: 2, channels: 3});
        expect(readFileSync(tinyTiffWorkerOut).equals(readFileSync(tinyTiffSyncOut))).toBe(true);

        const p4Stats = runner.probeNetpbmFile({inputPath: pbm});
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

        const p6Stats = runner.probeNetpbmFile({inputPath: ppm1});
        expect(p6Stats.magic).toBe('P6');
        expect(p6Stats.width).toBe(16);
        expect(p6Stats.height).toBe(12);
        expect(p6Stats.colorRatio).toBeCloseTo(1.0, 4);
        expect(p6Stats.dominantColor).toEqual([220, 40, 20]);
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('S1: serializes oversized pages exclusively with zero concurrent sibling prep and reports aggregate peak', async () => {
        // With maxWorkers=4 and maxInFlightBytes=4 MiB, ordinary per-page cap is 1 MiB.
        // 700x700 RGB PPM has ~1.47 MiB raw raster (~2.94 MiB prepare footprint > 1 MiB cap).
        // 32x32 RGB PPM has 3 KiB raw raster (~6 KiB + Flate overhead < 1 MiB cap).
        const smallPaths: string[] = [];
        const largePaths: string[] = [];
        for (let i = 0; i < 4; i += 1) {
            const sp = join(workDir, `s1-small-${i}.ppm`);
            writeFileSync(sp, createPpmBytes(32, 32, 30 + i * 40, 110, 200));
            smallPaths.push(sp);
            const lp = join(workDir, `s1-large-${i}.ppm`);
            writeFileSync(lp, createPpmBytes(700, 700, 200, 40 + i * 30, 80));
            largePaths.push(lp);
        }
        const inputs = [
            smallPaths[0]!,
            smallPaths[1]!,
            largePaths[0]!,
            largePaths[1]!,
            smallPaths[2]!,
            largePaths[2]!,
            smallPaths[3]!,
            largePaths[3]!,
        ];

        const events: IHostWasmParallelDispatchEvent[] = [];
        const parallelOut = join(workDir, 's1-parallel.pdf');
        const singleOut = join(workDir, 's1-single.pdf');

        const parallelRes = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: inputs,
            outputPath: parallelOut,
            maxWorkers: 4,
            maxInFlightBytes: 4 * 1024 * 1024,
            debugDelayPerPageMs: 15,
            debugOnDispatch: (event) => {
                events.push({...event});
            },
        });
        const singleRes = runner.combineImagesToFile({
            inputPaths: inputs,
            outputPath: singleOut,
            maxInFlightBytes: 4 * 1024 * 1024,
        });

        expect(parallelRes.pageCount).toBe(inputs.length);
        expect(singleRes.pageCount).toBe(inputs.length);
        expect(parallelRes.exclusiveAdmissions).toBeGreaterThanOrEqual(4);
        // Every oversized page MUST start with activeCount === 1 (zero concurrent siblings)
        // AND bufferedReorderBytes === 0 (outstanding buffers drained first).
        let exclusiveActive = false;
        let exclusiveStarts = 0;
        let ordinaryStarts = 0;
        for (const event of events) {
            if (event.phase === 'start') {
                expect(exclusiveActive).toBe(false);
                if (event.exclusive) {
                    exclusiveStarts += 1;
                    expect(event.activeCount).toBe(1);
                    expect(event.bufferedReorderBytes).toBe(0);
                    exclusiveActive = true;
                } else {
                    ordinaryStarts += 1;
                }
            } else if (event.exclusive) {
                exclusiveActive = false;
            }
        }
        expect(exclusiveStarts).toBe(4);
        expect(ordinaryStarts).toBe(4);
        // Aggregate peak must be at least the oversized page footprint (700*700*3*2 ~ 2.94 MiB).
        expect(parallelRes.peakInFlightBytes).toBeGreaterThanOrEqual(700 * 700 * 3);
        expect(readFileSync(parallelOut).equals(readFileSync(singleOut))).toBe(true);
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('S2: routes 5+ input jobs containing a multi-frame TIFF through bounded streaming with byte-identical PDF output', async () => {
        const multiTiffPath = join(workDir, 's2-multi-frame.tif');
        const frameA = join(workDir, 's2-frame-a.ppm');
        const frameB = join(workDir, 's2-frame-b.ppm');
        const frameC = join(workDir, 's2-frame-c.ppm');
        writeFileSync(frameA, createPpmBytes(16, 12, 220, 40, 30));
        writeFileSync(frameB, createPpmBytes(12, 16, 40, 200, 60));
        writeFileSync(frameC, createPpmBytes(20, 10, 50, 80, 220));
        runner.combineTiffToFile({
            inputPaths: [frameA, frameB, frameC],
            outputPath: multiTiffPath,
            dpi: 150,
        });

        const inputs = [
            frameA,
            frameB,
            multiTiffPath,
            frameC,
            join(workDir, 's2-extra-1.ppm'),
            join(workDir, 's2-extra-2.ppm'),
        ];
        writeFileSync(inputs[4]!, createPpmBytes(14, 14, 120, 180, 40));
        writeFileSync(inputs[5]!, createPpmBytes(14, 14, 180, 60, 140));

        const workerOut = join(workDir, 's2-worker.pdf');
        const syncOut = join(workDir, 's2-sync.pdf');
        const workerRes = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: inputs,
            outputPath: workerOut,
            maxWorkers: 4,
        });
        const syncRes = runner.combineImagesToFile({
            inputPaths: inputs,
            outputPath: syncOut,
        });

        expect(workerRes.workerCount).toBe(1);
        expect(workerRes.pageCount).toBe(8);
        expect(syncRes.pageCount).toBe(8);
        expect(readFileSync(workerOut).equals(readFileSync(syncOut))).toBe(true);
        const doc = await PDFDocument.load(readFileSync(workerOut));
        expect(doc.getPageCount()).toBe(8);
        expect(listStagedTempFiles(workDir)).toEqual([]);
    });

    it('S4: fails cleanly on EEXIST stagedOutputPath and NEVER unlinks a pre-existing sentinel file', async () => {
        const sentinelContent = Buffer.from('SENTINEL-MUST-SURVIVE-EEXIST');
        const inputs: string[] = [];
        for (let i = 0; i < 6; i += 1) {
            const p = join(workDir, `s4-page-${i}.ppm`);
            writeFileSync(p, createPpmBytes(8, 8, 50 + i * 25, 120, 180));
            inputs.push(p);
        }

        const verifySentinelPreserved = async (label: string, invoke: (stagedPath: string) => Promise<unknown>) => {
            const sentinelPath = join(workDir, `s4-sentinel-${label}.tmp`);
            writeFileSync(sentinelPath, sentinelContent);
            await expect(invoke(sentinelPath)).rejects.toThrow(/EEXIST/i);
            expect(existsSync(sentinelPath)).toBe(true);
            expect(readFileSync(sentinelPath).equals(sentinelContent)).toBe(true);
        };

        // 1. Single-worker PDF combine
        await verifySentinelPreserved('pdf-single', (stagedOutputPath) =>
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs.slice(0, 2),
                outputPath: join(workDir, 's4-pdf-single.pdf'),
                stagedOutputPath,
                maxWorkers: 1,
            }),
        );

        // 2. Parallel (>4-page) PDF combine
        await verifySentinelPreserved('pdf-parallel', (stagedOutputPath) =>
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath: join(workDir, 's4-pdf-parallel.pdf'),
                stagedOutputPath,
                maxWorkers: 3,
            }),
        );

        // 3. Multi-page TIFF worker
        await verifySentinelPreserved('tiff-worker', (stagedOutputPath) =>
            runPdfImageCombineHostTiffInWorker({
                wasmPath,
                inputPaths: inputs.slice(0, 2),
                outputPath: join(workDir, 's4-tiff.tif'),
                stagedOutputPath,
            }),
        );

        // 4. ConvertImage worker
        await verifySentinelPreserved('convert-worker', (stagedOutputPath) =>
            runPdfImageCombineHostConvertImageInWorker({
                wasmPath,
                inputPath: inputs[0]!,
                outputPath: join(workDir, 's4-convert.png'),
                stagedOutputPath,
                format: 'png',
            }),
        );
    });

    it('S5: terminates already-started workers with K1 exit proof when constructing worker N throws synchronously', async () => {
        const inputs: string[] = [];
        for (let i = 0; i < 6; i += 1) {
            const p = join(workDir, `s5-page-${i}.ppm`);
            writeFileSync(p, createPpmBytes(8, 8, 60 + i * 20, 140, 210));
            inputs.push(p);
        }
        const stagedPath = join(workDir, 's5-init-fail-staged.tmp');
        const outputPath = join(workDir, 's5-init-fail.pdf');
        let spawnedCount = 0;
        let firstWorkerExited = false;
        let proofSettledAfterExit = false;
        const proofs: Array<Promise<boolean>> = [];

        await expect(
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath,
                stagedOutputPath: stagedPath,
                maxWorkers: 3,
                onTerminationProof: (proof) => {
                    proofs.push(
                        proof.then((proven) => {
                            proofSettledAfterExit = proven && firstWorkerExited;
                            return proven;
                        }),
                    );
                },
                createWorker: (script, workerOptions) => {
                    spawnedCount += 1;
                    if (spawnedCount === 2) {
                        const err = new Error('Simulated ERR_WORKER_INIT_FAILED on worker #2');
                        (err as NodeJS.ErrnoException).code = 'ERR_WORKER_INIT_FAILED';
                        throw err;
                    }
                    const worker = new Worker(script, workerOptions);
                    worker.once('exit', () => {
                        firstWorkerExited = true;
                    });
                    return worker;
                },
            }),
        ).rejects.toThrow(/ERR_WORKER_INIT_FAILED/);

        expect(spawnedCount).toBe(2);
        expect(firstWorkerExited).toBe(true);
        expect(proofs).toHaveLength(1);
        expect(await proofs[0]).toBe(true);
        expect(proofSettledAfterExit).toBe(true);
        expect(existsSync(stagedPath)).toBe(false);
        expect(existsSync(outputPath)).toBe(false);
    });

    it('S1/R2-01/R2-02: releases buffered reorder pages before exclusive retry, never raises caller maxExclusivePageBytes, and honors maxOpenInputFds', async () => {
        const jpgPath = join(workDir, 'r2-fixture.jpg');
        const ppmSrc = join(workDir, 'r2-fixture.ppm');
        writeFileSync(ppmSrc, createPpmBytes(32, 32, 180, 90, 40));
        runner.convertImageToFile({
            inputPath: ppmSrc,
            outputPath: jpgPath,
            format: 'jpeg',
            jpegQuality: 85,
            dpi: 150,
        });
        const inputs = [jpgPath, jpgPath, jpgPath, jpgPath, jpgPath];

        // R2-01: Caller's 1,024-byte maxExclusivePageBytes MUST reject in parallel just like serial.
        await expect(
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath: join(workDir, 'r2-01-serial.pdf'),
                maxWorkers: 1,
                maxExclusivePageBytes: 1024,
            }),
        ).rejects.toMatchObject({code: 'too-large'});
        await expect(
            runPdfImageCombineHostInWorker({
                wasmPath,
                inputPaths: inputs,
                outputPath: join(workDir, 'r2-01-parallel.pdf'),
                maxWorkers: 2,
                maxExclusivePageBytes: 1024,
            }),
        ).rejects.toMatchObject({code: 'too-large'});

        // R2-02: maxOpenInputFds: 1 MUST clamp parallel workerCount to 1 and keep peakOpenFds <= 1.
        const fdOut = join(workDir, 'r2-02-fd1.pdf');
        const fdRes = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: inputs,
            outputPath: fdOut,
            maxWorkers: 2,
            maxOpenInputFds: 1,
        });
        expect(fdRes.workerCount).toBe(1);
        expect(fdRes.peakOpenFds).toBeLessThanOrEqual(1);
        expect(fdRes.pageCount).toBe(5);

        // S1: Unpredicted exclusive retry when later pages are buffered releases buffered bytes first (no deadlock, 0 buffered bytes at exclusive start).
        const s1Out = join(workDir, 'r2-s1-retry.pdf');
        const s1Events: Array<{seq: number; phase: string; activeCount: number; exclusive: boolean; bufferedReorderBytes: number}> = [];
        const s1Res = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: inputs,
            outputPath: s1Out,
            maxWorkers: 2,
            maxInFlightBytes: 2048,
            maxExclusivePageBytes: 16 * 1024 * 1024,
            debugOnDispatch: (ev) => {
                s1Events.push({
                    seq: ev.seq,
                    phase: ev.phase,
                    activeCount: ev.activeCount,
                    exclusive: ev.exclusive,
                    bufferedReorderBytes: ev.bufferedReorderBytes,
                });
            },
        });
        expect(s1Res.pageCount).toBe(5);
        const exclusiveStarts = s1Events.filter((ev) => ev.phase === 'start' && ev.exclusive);
        expect(exclusiveStarts.length).toBeGreaterThan(0);
        for (const ev of exclusiveStarts) {
            expect(ev.activeCount).toBe(1);
            expect(ev.bufferedReorderBytes).toBe(0);
        }
        expect(createHash('sha256').update(readFileSync(s1Out)).digest('hex')).toBe(
            createHash('sha256').update(readFileSync(fdOut)).digest('hex'),
        );

        // S1 R3 regression: mixed [JPEG, PPM, JPEG, JPEG, PPM] with 4 workers & 2 MiB budget preserves
        // exclusive admission when an already-retried page is evicted and redispatched.
        const largePpm = join(workDir, 'r3-large.ppm');
        writeFileSync(largePpm, createPpmBytes(400, 400, 110, 140, 170));
        const mixedInputs = [jpgPath, largePpm, jpgPath, jpgPath, largePpm];
        const mixedSerialOut = join(workDir, 'r3-mixed-serial.pdf');
        const mixedParallelOut = join(workDir, 'r3-mixed-parallel.pdf');
        await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: mixedInputs,
            outputPath: mixedSerialOut,
            maxWorkers: 1,
            maxInFlightBytes: 2 * 1024 * 1024,
            maxExclusivePageBytes: 16 * 1024 * 1024,
        });
        const mixedParallelRes = await runPdfImageCombineHostInWorker({
            wasmPath,
            inputPaths: mixedInputs,
            outputPath: mixedParallelOut,
            maxWorkers: 4,
            maxInFlightBytes: 2 * 1024 * 1024,
            maxExclusivePageBytes: 16 * 1024 * 1024,
        });
        expect(mixedParallelRes.pageCount).toBe(5);
        expect(createHash('sha256').update(readFileSync(mixedParallelOut)).digest('hex')).toBe(
            createHash('sha256').update(readFileSync(mixedSerialOut)).digest('hex'),
        );
    });
});
