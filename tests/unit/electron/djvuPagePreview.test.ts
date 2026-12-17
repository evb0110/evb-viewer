import { basename } from 'node:path';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';
import type * as TDdjvuConversionModule from '@electron/features/djvu/main/ddjvuConversion';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => {
    const tinyPixels = Buffer.from([255, 0, 0, 0, 255, 0, 0, 0, 255, 10, 20, 30, 40, 50, 60, 70, 80, 90]);
    const tinyPpm = Buffer.concat([Buffer.from('P6\n3 2\n255\n', 'ascii'), tinyPixels]);
    return {
        tinyPixels,
        tinyPpm,
        currentPpm: tinyPpm,
        convertDjvuPageToImage: vi.fn(async (_inputPath: string, outputPath: string) => ({
            success: true,
            outputPath,
            fileSize: tinyPpm.byteLength,
        })),
        open: vi.fn(async () => ({
            read: async (buffer: Uint8Array, offset: number, length: number, position: number) => {
                const source = mocks.currentPpm;
                const bytesRead = Math.max(0, Math.min(length, source.byteLength - position));
                buffer.set(source.subarray(position, position + bytesRead), offset);
                return { bytesRead };
            },
            stat: async () => ({
                ctimeMs: 1,
                dev: 1,
                ino: 1,
                mtimeMs: 1,
                size: mocks.currentPpm.byteLength,
            }),
            close: async () => undefined,
        })),
        runDjvuEngine: vi.fn(),
        mkdtemp: vi.fn(async () => '/tmp/djvu-preview-test'),
        readFile: vi.fn(async () => tinyPpm),
        rm: vi.fn(async () => undefined),
        stat: vi.fn(async (_path?: string) => ({
            isFile: () => true,
            mtimeMs: 1,
            size: mocks.currentPpm.byteLength,
        })),
    };
});

vi.mock('fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
    const isEnginePath = (path: unknown) => typeof path === 'string' && basename(path) === 'evb-djvulibre.wasm';
    return {
        mkdir: vi.fn(),
        writeFile: vi.fn(),
        lstat: vi.fn(async () => ({
            isDirectory: () => true,
            isSymbolicLink: () => false,
        })),
        mkdtemp: mocks.mkdtemp,
        open: mocks.open,
        readFile: (path: string, ...args: unknown[]) =>
            isEnginePath(path)
                ? Reflect.apply(actual.readFile, undefined, [path, ...args])
                : path.endsWith('.evb-scratch-record')
                  ? Promise.reject(Object.assign(new Error('no scratch record'), { code: 'ENOENT' }))
                  : Reflect.apply(mocks.readFile, undefined, [path, ...args]),
        rm: mocks.rm,
        stat: (path: string, ...args: unknown[]) =>
            Reflect.apply(isEnginePath(path) ? actual.stat : mocks.stat, undefined, [path, ...args]),
    };
});
vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({ runDjvuEngine: mocks.runDjvuEngine }));
vi.mock('@electron/features/djvu/main/ddjvuConversion', async (importOriginal) => ({
    ...(await importOriginal<typeof TDdjvuConversionModule>()),
    convertDjvuPageToImage: mocks.convertDjvuPageToImage,
}));

const {
    clearDjvuPageSizeCacheForTests,
    getDjvuPageSizesForViewing,
    getDjvuPageSizeWindowsForViewing,
    getDjvuPageSourceInfoForViewing,
    renderDjvuPagePreview,
} = await import('@electron/features/djvu/main/pagePreview');

describe('DjVu page preview helpers (DjVuLibre WASM)', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        clearDjvuPageSizeCacheForTests();
        mocks.currentPpm = mocks.tinyPpm;
        mocks.convertDjvuPageToImage.mockResolvedValue({
            success: true,
            outputPath: '/tmp/djvu-preview-test/page.ppm',
            fileSize: mocks.tinyPpm.byteLength,
        });
        mocks.mkdtemp.mockResolvedValue('/tmp/djvu-preview-test');
        mocks.readFile.mockResolvedValue(mocks.tinyPpm);
        mocks.runDjvuEngine.mockImplementation(async (request: { type: string; pageNumbers?: readonly number[] }) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 1,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            if (request.type === 'getPageSizes') {
                const count = request.pageNumbers?.length ?? 1;
                return Array.from({ length: count }, () => ({
                    width: 100,
                    height: 200,
                    dpi: 300,
                }));
            }
            throw new Error(`Unexpected DjVu engine request: ${request.type}`);
        });
        mocks.stat.mockResolvedValue({
            isFile: () => true,
            mtimeMs: 1,
            size: mocks.tinyPpm.byteLength,
        });
    });

    it('probes page sizes through bounded windows and selected page ranges', async () => {
        const windows: Array<{
            firstPage: number;
            count: number;
        }> = [];
        for await (const window of getDjvuPageSizeWindowsForViewing('/tmp/huge.djvu', 2050, { memoryAdmissionTimeoutMs: null })) {
            windows.push({
                firstPage: window.firstPage,
                count: window.sizes.length,
            });
        }
        expect(windows).toEqual([
            {
                firstPage: 1,
                count: 1024,
            },
            {
                firstPage: 1025,
                count: 1024,
            },
            {
                firstPage: 2049,
                count: 2,
            },
        ]);

        const selectedWindows: number[] = [];
        for await (const window of getDjvuPageSizeWindowsForViewing('/tmp/huge.djvu', 2050, {
            pageNumbers: [2050, 5, 6],
            memoryAdmissionTimeoutMs: null,
        })) {
            selectedWindows.push(window.firstPage);
        }
        expect(selectedWindows).toEqual([5, 2050]);
    });

    it('rejects oversized PPM output before reading it into memory', async () => {
        mocks.stat.mockImplementation(async (targetPath?: string) => ({
            isFile: () => true,
            mtimeMs: 1,
            size: targetPath?.endsWith('.ppm') ? 256 * 1024 * 1024 : 100,
        }));

        await expect(renderDjvuPagePreview('/tmp/book.djvu', 1, undefined, { memoryAdmissionTimeoutMs: null })).rejects.toThrow(
            'DjVu preview output exceeds safe read limit',
        );
    });

    it('encodes PPM preview pixels directly into a valid lossless RGB PNG without spawning native tools', async () => {
        const preview = await renderDjvuPagePreview('/tmp/book.djvu', 1, undefined, { memoryAdmissionTimeoutMs: null });

        expect(preview.width).toBe(3);
        expect(preview.height).toBe(2);
        const decoded = decodePng(preview.bytes);
        expect(decoded.width).toBe(3);
        expect(decoded.height).toBe(2);
        expect(decoded.channels).toBe(3);
        expect(Buffer.from(decoded.data)).toEqual(mocks.tinyPixels);
    });

    it('stops cooperatively between decode and PNG encode when aborted right after decode', async () => {
        const controller = new AbortController();
        mocks.convertDjvuPageToImage.mockImplementationOnce(async (_inputPath, outputPath) => {
            controller.abort(new DOMException('Scroll canceled', 'AbortError'));
            return {
                success: true,
                outputPath,
                fileSize: mocks.tinyPpm.byteLength,
            };
        });

        await expect(
            renderDjvuPagePreview('/tmp/book.djvu', 1, undefined, { signal: controller.signal, memoryAdmissionTimeoutMs: null }),
        ).rejects.toThrow('Scroll canceled');
        expect(mocks.open).not.toHaveBeenCalled();
    });

    it('forwards memoryAdmissionTimeoutMs to runDjvuEngine when probing viewing page sizes', async () => {
        mocks.runDjvuEngine.mockResolvedValueOnce([{ width: 800, height: 1200, dpi: 300 }]);
        const sizes = await getDjvuPageSizesForViewing('/tmp/bounded-sizes.djvu', 1, {
            memoryAdmissionTimeoutMs: 20_000,
        });
        expect(sizes).toEqual([{ width: 800, height: 1200, dpi: 300 }]);
        expect(mocks.runDjvuEngine).toHaveBeenCalledWith(
            { type: 'getPageSizes', djvuPath: '/tmp/bounded-sizes.djvu' },
            expect.objectContaining({ memoryAdmissionTimeoutMs: 20_000 }),
        );
    });

    it('forwards memoryAdmissionTimeoutMs to both outer lease and inner engine probe in getDjvuPageSourceInfoForViewing', async () => {
        mocks.runDjvuEngine.mockImplementationOnce(async () => ({
            pageCount: 2,
            sourceDpi: 300,
            isIndirect: false,
            files: [],
        }));
        mocks.runDjvuEngine.mockResolvedValueOnce([{ width: 800, height: 1200, dpi: 300 }]);
        const info = await getDjvuPageSourceInfoForViewing('/tmp/bounded-source-info.djvu', 1, {
            memoryAdmissionTimeoutMs: 20_000,
        });
        expect(info.pageCount).toBe(2);
        expect(mocks.runDjvuEngine).toHaveBeenCalledWith(
            { type: 'getPageSizes', djvuPath: '/tmp/bounded-source-info.djvu', pageNumbers: [1] },
            expect.objectContaining({ memoryAdmissionTimeoutMs: 20_000 }),
        );
    });
});
