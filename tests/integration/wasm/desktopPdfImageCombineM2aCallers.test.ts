import {mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import UTIF from 'utif';
import {afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import {readTiffFrameDpi} from '@electron/image/imageDpi';
import {initializeHostResourceProfile} from '@electron/resources/hostResourceProfile';
import {runPdfImageCombineHostTiffInWorker} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {loadStagedWasmFixture} from '../stagedWasmFixture';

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
        initializeHostResourceProfile({
            app: {
                getGPUFeatureStatus: () =>
                    ({}) as unknown as ReturnType<Parameters<typeof initializeHostResourceProfile>[0]['app']['getGPUFeatureStatus']>,
            },
            performanceMode: 'auto',
            availableParallelism: () => 4,
            totalmem: () => 8 * 1024 ** 3,
        });
        hostWasmPath = loadStagedWasmFixture('resources/wasm/evb-pdf-image-combine-host.wasm').path;
    });

    beforeEach(() => {
        // Point native evb-pdf-image-combine CLI to a nonexistent path and keep the host Wasm active.
        vi.stubEnv('EVB_PDF_IMAGE_COMBINE_PATH', join(workDir, 'nonexistent-evb-pdf-image-combine'));
        vi.stubEnv('EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH', undefined);
        vi.stubEnv('EVB_PDF_IMAGE_COMBINE_ENABLE', '1');
        vi.stubEnv('EVB_PDF_ASSEMBLER_NATIVE_ENABLE', '1');
    });

    afterEach(() => {
        vi.unstubAllEnvs();
    });

    afterAll(() => {
        if (workDir) {
            rmSync(workDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('host-I/O Wasm TIFF combine writes Deflate pages and labels only RGBA as unassociated alpha', async () => {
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
    });
});
