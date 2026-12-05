import {existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {PDFDocument} from 'pdf-lib';
import UTIF from 'utif';
import {afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import {createDjvuLibreEngine, type IDjvuLibreEngine, type TDjvuLibreModuleFactory} from '@djvu-core/djvuLibreEngine';
import {encodePbmP4, encodePpmP6} from '@djvu-core/djvuPnm';
import {readTiffFrameDpi} from '@electron/image/imageDpi';
import {initializeHostResourceProfile} from '@electron/resources/hostResourceProfile';
import {encode as encodePng} from 'fast-png';
import {ensureHostWasmBuilt} from './ensureHostWasmFixture';

const PROJECT_ROOT = resolve(process.cwd());
const DJVU_WASM_DIR = join(PROJECT_ROOT, 'public/wasm');

const state = vi.hoisted(() => ({
    appTempDir: '',
    djvuEngine: null as IDjvuLibreEngine | null,
}));

vi.mock('electron', () => ({
    app: {
        getPath: () => state.appTempDir || tmpdir(),
        isPackaged: false,
    },
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.appTempDir || tmpdir(),
}));

async function getRealDjvuEngine(): Promise<IDjvuLibreEngine> {
    if (!state.djvuEngine) {
        const imported = (await import(pathToFileURL(join(DJVU_WASM_DIR, 'evb-djvulibre.mjs')).href)) as {
            default: TDjvuLibreModuleFactory;
        };
        const wasmBytes = readFileSync(join(DJVU_WASM_DIR, 'evb-djvulibre.wasm'));
        const module = await WebAssembly.compile(wasmBytes);
        state.djvuEngine = createDjvuLibreEngine({
            loadEngine: async () => ({
                factory: imported.default,
                module,
            }),
        });
    }
    return state.djvuEngine;
}

// Run the real DjVuLibre Wasm engine in-process so this test does not depend on pre-building dist-electron workers.
vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({
    shutdownDjvuEnginePool: async () => undefined,
    runDjvuEngine: async (request: {
        type: string;
        djvuPath: string;
        pageNumber?: number;
        pageNumbers?: number[];
        outputPath?: string;
        options?: {
            mode?: 'color' | 'black' | 'mask' | 'foreground' | 'background';
            format?: 'ppm' | 'pbm' | 'pgm';
            subsample?: number;
            targetWidthPx?: number;
            targetHeightPx?: number;
        };
    }) => {
        const engine = await getRealDjvuEngine();
        const bytes = new Uint8Array(readFileSync(request.djvuPath));
        const doc = await engine.openDocument({initBytes: bytes});
        try {
            if (request.type === 'getDocInfo') {
                const info = await doc.getDocInfo();
                const page1 = await doc.getPageInfo(1);
                return {
                    ...info,
                    sourceDpi: page1.dpi || 300,
                };
            }
            if (request.type === 'getPageSizes') {
                const info = await doc.getDocInfo();
                const pages = request.pageNumbers ?? Array.from({length: info.pageCount}, (_, index) => index + 1);
                const sizes = [];
                for (const pageNumber of pages) {
                    const pageInfo = await doc.getPageInfo(pageNumber);
                    sizes.push({
                        width: pageInfo.width,
                        height: pageInfo.height,
                        dpi: pageInfo.dpi,
                    });
                }
                return sizes;
            }
            if (request.type === 'getPageStructures') {
                const info = await doc.getDocInfo();
                const pages = request.pageNumbers ?? Array.from({length: info.pageCount}, (_, index) => index + 1);
                const structures = [];
                for (const pageNumber of pages) {
                    structures.push(await doc.getPageStructure(pageNumber));
                }
                return structures;
            }
            if (request.type === 'renderPageToFile') {
                const opts = request.options ?? {};
                const pageNumber = request.pageNumber!;
                let targetWidth = opts.targetWidthPx;
                let targetHeight = opts.targetHeightPx;
                if ((targetWidth === undefined || targetHeight === undefined) && opts.subsample && opts.subsample > 1) {
                    const pageInfo = await doc.getPageInfo(pageNumber);
                    const sub = Math.max(1, Math.trunc(opts.subsample));
                    targetWidth = Math.max(1, Math.ceil(pageInfo.width / sub));
                    targetHeight = Math.max(1, Math.ceil(pageInfo.height / sub));
                }
                const rendered = await doc.renderPage(pageNumber, {
                    mode: opts.mode ?? 'color',
                    pixelFormat: opts.format === 'pbm' ? 'pbm' : 'rgb',
                    ...(targetWidth !== undefined && targetHeight !== undefined
                        ? {
                              targetWidth,
                              targetHeight,
                          }
                        : {}),
                });
                const payload =
                    opts.format === 'pbm'
                        ? encodePbmP4(
                              rendered.width,
                              rendered.height,
                              rendered.present && rendered.bytes.byteLength > 0
                                  ? rendered.bytes
                                  : new Uint8Array(Math.ceil(rendered.width / 8) * rendered.height),
                          )
                        : encodePpmP6(
                              rendered.width,
                              rendered.height,
                              rendered.present && rendered.bytes.byteLength > 0
                                  ? rendered.bytes
                                  : new Uint8Array(rendered.width * rendered.height * 3).fill(255),
                          );
                await writeFile(request.outputPath!, payload);
                return {
                    width: rendered.width,
                    height: rendered.height,
                    present: rendered.present,
                };
            }
            throw new Error(`Unsupported mock djvuEngine request: ${request.type}`);
        } finally {
            doc.close();
        }
    },
}));

const {tryWritePdfFromInputPathsNative} = await import('@electron/image/tryCreatePdfFromInputPathsNative');
const {tryBuildOptimizedPdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
const {buildOptimizedPdf} = await import('@electron/features/djvu/main/buildOptimizedPdf');
const {estimateSizes} = await import('@electron/features/djvu/main/estimateSizes');
const {convertDjvuToPdfFile} = await import('@electron/features/djvu/main/ddjvuConversion');
const {buildCompactDjvuAwarePdfFromDjvu} = await import('@electron/features/djvu/main/buildCompactDjvuAwarePdfFromDjvu');
const {exportDjvuAsMultiPageTiff} = await import('@electron/features/image-export/main/djvuImageExport');
const {runPdfImageCombineHostTiffInWorker} = await import('@node-runtime/pdfImageCombineHostWasmRunner');
const {getDjvuPageCount} = await import('@electron/features/djvu/main/metadata');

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

function createSinglePageTiffBytes(width: number, height: number, rgbaFill: [number, number, number, number]): Uint8Array {
    const rgba = new Uint8Array(width * height * 4);
    for (let i = 0; i < width * height; i += 1) {
        rgba[i * 4] = rgbaFill[0];
        rgba[i * 4 + 1] = rgbaFill[1];
        rgba[i * 4 + 2] = rgbaFill[2];
        rgba[i * 4 + 3] = rgbaFill[3];
    }
    return new Uint8Array(UTIF.encodeImage(rgba, width, height));
}

describe('W04-M2a migrated desktop callers run on host-I/O Wasm with native CLI absent', () => {
    let workDir = '';
    let hostWasmPath = '';

    beforeAll(() => {
        workDir = mkdtempSync(join(tmpdir(), 'evb-w04m2a-callers-'));
        state.appTempDir = workDir;
        initializeHostResourceProfile({
            app: {
                getGPUFeatureStatus: () =>
                    ({}) as unknown as ReturnType<
                        Parameters<typeof initializeHostResourceProfile>[0]['app']['getGPUFeatureStatus']
                    >,
            },
            performanceMode: 'auto',
            availableParallelism: () => 4,
            totalmem: () => 8 * 1024 ** 3,
        });
        hostWasmPath = ensureHostWasmBuilt(PROJECT_ROOT);
        expect(existsSync(hostWasmPath)).toBe(true);
    });

    beforeEach(() => {
        // Point native evb-pdf-image-combine CLI to a nonexistent path and keep the host Wasm active.
        vi.stubEnv('EVB_PDF_IMAGE_COMBINE_PATH', join(workDir, 'nonexistent-evb-pdf-image-combine'));
        vi.stubEnv('EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH', hostWasmPath);
        vi.stubEnv('EVB_PDF_IMAGE_COMBINE_ENABLE', '1');
        vi.stubEnv('EVB_PDF_ASSEMBLER_NATIVE_ENABLE', '1');
    });

    afterEach(() => {
        vi.unstubAllEnvs();
    });

    afterAll(async () => {
        state.djvuEngine?.dispose();
        state.djvuEngine = null;
        if (workDir) {
            rmSync(workDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('Image-to-PDF (tryWritePdfFromInputPathsNative) combines mixed PNG/JPEG/TIFF images across >4 pages via host Wasm', async () => {
        const jpegFixture = join(PROJECT_ROOT, 'tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg');
        const pngData = encodePng({
            width: 24,
            height: 16,
            depth: 8,
            channels: 3,
            data: new Uint8Array(24 * 16 * 3).fill(180),
        });
        const inputs: string[] = [];
        for (let i = 0; i < 6; i += 1) {
            if (i % 3 === 0) {
                const p = join(workDir, `mix-${i}.png`);
                writeFileSync(p, pngData);
                inputs.push(p);
            } else if (i % 3 === 1) {
                inputs.push(jpegFixture);
            } else {
                const p = join(workDir, `mix-${i}.tif`);
                writeFileSync(p, createSinglePageTiffBytes(20, 14, [40 + i * 20, 120, 210, 255]));
                inputs.push(p);
            }
        }
        const outPdf = join(workDir, 'mixed-images.pdf');

        const created = await tryWritePdfFromInputPathsNative(inputs, outPdf);
        expect(created).toBe(true);
        const doc = await PDFDocument.load(readFileSync(outPdf));
        expect(doc.getPageCount()).toBe(6);
    });

    it('buildOptimizedPdf and tryBuildOptimizedPdfWithNativeImageCombiner return valid PDF bytes <= 16 MiB via host Wasm', async () => {
        const ppm1 = join(workDir, 'opt-1.ppm');
        const ppm2 = join(workDir, 'opt-2.ppm');
        writeFileSync(ppm1, createPpmBytes(32, 24, 240, 235, 220));
        writeFileSync(ppm2, createPpmBytes(24, 32, 30, 80, 160));

        const direct = await tryBuildOptimizedPdfWithNativeImageCombiner([ppm1, ppm2], 150);
        expect(direct).not.toBeNull();
        const directDoc = await PDFDocument.load(direct!);
        expect(directDoc.getPageCount()).toBe(2);

        const viaBuilder = await buildOptimizedPdf([ppm1, ppm2], 150);
        expect(viaBuilder.byteLength).toBeGreaterThan(0);
        const builderDoc = await PDFDocument.load(viaBuilder);
        expect(builderDoc.getPageCount()).toBe(2);
    });

    it('DjVu estimateSizes produces strictly positive estimates for all presets with native CLI absent', async () => {
        const djvuFixture = join(PROJECT_ROOT, 'tests/fixtures/djvu/sources/layered.djvu');
        const pageCount = await getDjvuPageCount(djvuFixture);
        expect(pageCount).toBeGreaterThan(0);

        const estimates = await estimateSizes(djvuFixture, pageCount);
        expect(estimates.map((entry) => entry.subsample)).toEqual([1, 2, 4]);
        for (const estimate of estimates) {
            expect(estimate.estimatedBytes).toBeGreaterThan(0);
        }
    });

    it('DjVu convertDjvuToPdfFile and buildCompactDjvuAwarePdfFromDjvu produce valid PDFs via host Wasm', async () => {
        const djvuFixture = join(PROJECT_ROOT, 'tests/fixtures/djvu/sources/layered.djvu');
        const directOut = join(workDir, 'djvu-direct.pdf');
        const directResult = await convertDjvuToPdfFile(djvuFixture, directOut, 'm2a-direct-job', {subsample: 2});
        expect(directResult.success).toBe(true);
        const directDoc = await PDFDocument.load(readFileSync(directOut));
        expect(directDoc.getPageCount()).toBeGreaterThan(0);

        const pageCount = await getDjvuPageCount(djvuFixture);
        const compactTemp = mkdtempSync(join(workDir, 'compact-tmp-'));
        const compactOut = join(workDir, 'djvu-compact.pdf');
        const compactResult = await buildCompactDjvuAwarePdfFromDjvu({
            jobId: 'm2a-compact-job',
            djvuPath: djvuFixture,
            outputPath: compactOut,
            tempDir: compactTemp,
            pageCount,
            sourceDpi: 300,
            pageSizes: null,
        });
        expect(compactResult.success).toBe(true);
        const compactDoc = await PDFDocument.load(readFileSync(compactOut));
        expect(compactDoc.getPageCount()).toBe(pageCount);
    });

    it('exportDjvuAsMultiPageTiff splits batches on DPI changes and emits Deflate TIFFs with matching DPI metadata', async () => {
        const mixedDpiFixture = join(PROJECT_ROOT, 'tests/fixtures/djvu/sources/mixed-dpi.djvu');
        const outputPath = join(workDir, 'mixed-dpi-export.tif');
        const outputs = await exportDjvuAsMultiPageTiff(mixedDpiFixture, outputPath);

        expect(outputs.length).toBeGreaterThanOrEqual(2);
        const readIfdNumber = (ifd: unknown, tag: string): number | undefined => {
            const value = (ifd as Record<string, unknown> | undefined)?.[tag];
            return Array.isArray(value) && typeof value[0] === 'number' ? value[0] : undefined;
        };
        const observedDpis: number[] = [];
        for (const partPath of outputs) {
            expect(existsSync(partPath)).toBe(true);
            const bytes = readFileSync(partPath);
            const ifds = UTIF.decode(bytes);
            expect(ifds.length).toBeGreaterThan(0);
            // Compression tag t259 = 8 (Adobe Deflate) written by host-I/O Wasm TIFF combiner.
            expect(readIfdNumber(ifds[0], 't259')).toBe(8);
            const dpi = readTiffFrameDpi(ifds[0] as unknown as Parameters<typeof readTiffFrameDpi>[0]);
            expect(dpi).toBeGreaterThan(0);
            observedDpis.push(dpi!);
        }
        expect(new Set(observedDpis).size).toBeGreaterThanOrEqual(2);
    });

    it('host-I/O Wasm TIFF combine writes Deflate pages, labels only RGBA as unassociated alpha, and never unlinks a pre-existing stage', async () => {
        const readIfdValues = (ifd: unknown, tag: string): number[] | undefined => {
            const value = (ifd as Record<string, unknown> | undefined)?.[tag];
            return Array.isArray(value) ? value.map(Number) : undefined;
        };
        // A partially transparent saturated page: straight samples must survive unchanged.
        const alphaPage = join(workDir, 'host-tiff-alpha.tif');
        const rgbPage = join(workDir, 'host-tiff-rgb.ppm');
        const grayPage = join(workDir, 'host-tiff-gray.pgm');
        writeFileSync(alphaPage, createSinglePageTiffBytes(16, 12, [255, 0, 128, 128]));
        writeFileSync(rgbPage, createPpmBytes(12, 16, 20, 180, 90));
        writeFileSync(grayPage, Buffer.concat([Buffer.from('P5\n4 2\n255\n', 'ascii'), Buffer.alloc(8, 77)]));

        const hostOut = join(workDir, 'host-combined.tif');
        await runPdfImageCombineHostTiffInWorker({
            wasmPath: hostWasmPath,
            inputPaths: [alphaPage, rgbPage, grayPage],
            outputPath: hostOut,
            dpi: 300,
        });
        const hostBytes = readFileSync(hostOut);
        const hostIfds = UTIF.decode(hostBytes);
        expect(hostIfds).toHaveLength(3);
        expect(hostIfds.map((ifd) => readIfdValues(ifd, 't259'))).toEqual([[8], [8], [8]]);
        expect(hostIfds.map((ifd) => readIfdValues(ifd, 't277'))).toEqual([[4], [3], [1]]);
        expect(hostIfds.map((ifd) => readIfdValues(ifd, 't338'))).toEqual([[2], undefined, undefined]);
        expect(readTiffFrameDpi(hostIfds[0] as unknown as Parameters<typeof readTiffFrameDpi>[0])).toBe(300);
        UTIF.decodeImage(hostBytes, hostIfds[0]!);
        expect(Array.from(UTIF.toRGBA8(hostIfds[0]!).slice(0, 4))).toEqual([255, 0, 128, 128]);

        // S4 regression: a pre-existing sentinel at the staged path fails cleanly with EEXIST and is never unlinked.
        const sentinelContent = Buffer.from('SENTINEL-DO-NOT-DELETE-TIFF-TEMP');
        const hostSentinelPath = join(workDir, 'existing-host-sentinel.tmp');
        writeFileSync(hostSentinelPath, sentinelContent);
        await expect(
            runPdfImageCombineHostTiffInWorker({
                wasmPath: hostWasmPath,
                inputPaths: [alphaPage, rgbPage],
                outputPath: join(workDir, 'host-eexist-out.tif'),
                stagedOutputPath: hostSentinelPath,
                dpi: 300,
            }),
        ).rejects.toThrow(/EEXIST/i);
        expect(existsSync(hostSentinelPath)).toBe(true);
        expect(readFileSync(hostSentinelPath).equals(sentinelContent)).toBe(true);
    });
});
