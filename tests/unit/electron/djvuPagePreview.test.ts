import type * as TDdjvuConversionModule from '@electron/features/djvu/main/ddjvuConversion';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => {
    const tinyPng = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4]);
    return {
        tinyPng,
        convertDjvuPageToImage: vi.fn(async (_inputPath: string, outputPath: string) => ({
            success: true,
            outputPath,
            fileSize: tinyPng.byteLength,
            width: 3,
            height: 2,
            present: true,
        })),
        runDesktopEngine: vi.fn(),
        mkdtemp: vi.fn(async () => '/tmp/djvu-preview-test'),
        readFile: vi.fn(async () => tinyPng),
        rm: vi.fn(async () => undefined),
        stat: vi.fn(async (_path?: string) => ({
            isFile: () => true,
            mtimeMs: 1,
            size: tinyPng.byteLength,
        })),
    };
});

const fsPromisesMock = () => ({
    mkdir: vi.fn(),
    writeFile: vi.fn(),
    lstat: vi.fn(async () => ({
        isDirectory: () => true,
        isSymbolicLink: () => false,
    })),
    mkdtemp: mocks.mkdtemp,
    open: vi.fn(async () => {
        throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
    }),
    readFile: (path: string, ...args: unknown[]) =>
        path.endsWith('.evb-scratch-record')
            ? Promise.reject(Object.assign(new Error('no scratch record'), { code: 'ENOENT' }))
            : Reflect.apply(mocks.readFile, undefined, [path, ...args]),
    rm: mocks.rm,
    stat: mocks.stat,
});

vi.mock('node:fs/promises', () => fsPromisesMock());
vi.mock('fs/promises', () => fsPromisesMock());
vi.mock('@electron/engine', () => ({ runDesktopEngine: mocks.runDesktopEngine }));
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

describe('DjVu page preview helpers (desktop evb-engine)', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        clearDjvuPageSizeCacheForTests();
        mocks.convertDjvuPageToImage.mockResolvedValue({
            success: true,
            outputPath: '/tmp/djvu-preview-test/page.png',
            fileSize: mocks.tinyPng.byteLength,
            width: 3,
            height: 2,
            present: true,
        });
        mocks.mkdtemp.mockResolvedValue('/tmp/djvu-preview-test');
        mocks.readFile.mockResolvedValue(mocks.tinyPng);
        mocks.runDesktopEngine.mockImplementation(
            async (job: { kind: string; options: { task: { op: string; pageNumbers?: readonly number[] } } }) => {
                const task = job.options.task;
                if (task.op === 'doc-info') {
                    return {
                        output: null,
                        report: {
                            op: 'doc-info',
                            value: {
                                pageCount: 1,
                                sourceDpi: 300,
                                docType: 'single',
                                hasOutline: false,
                                files: [],
                            },
                        },
                    };
                }
                if (task.op === 'page-sizes') {
                    const count = task.pageNumbers?.length ?? 1;
                    return {
                        output: null,
                        report: {
                            op: 'page-sizes',
                            value: Array.from({ length: count }, () => ({
                                width: 100,
                                height: 200,
                                dpi: 300,
                            })),
                        },
                    };
                }
                throw new Error(`Unexpected DjVu engine request: ${task.op}`);
            },
        );
        mocks.stat.mockResolvedValue({
            isFile: () => true,
            mtimeMs: 1,
            size: mocks.tinyPng.byteLength,
        });
    });

    it('probes page sizes through bounded windows and selected page ranges', async () => {
        const windows: Array<{
            firstPage: number;
            count: number;
        }> = [];
        for await (const window of getDjvuPageSizeWindowsForViewing('/tmp/huge.djvu', 2050)) {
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
        })) {
            selectedWindows.push(window.firstPage);
        }
        expect(selectedWindows).toEqual([5, 2050]);
    });

    it('rejects oversized staged PNG output before reading it into memory', async () => {
        mocks.stat.mockImplementation(async (targetPath?: string) => ({
            isFile: () => true,
            mtimeMs: 1,
            size: targetPath?.endsWith('.png') ? 256 * 1024 * 1024 : 100,
        }));

        await expect(renderDjvuPagePreview('/tmp/book.djvu', 1, undefined)).rejects.toThrow('DjVu preview output exceeds safe read limit');
        expect(mocks.readFile).not.toHaveBeenCalled();
    });

    it('reads staged PNG preview bytes directly with rendered dimensions', async () => {
        const preview = await renderDjvuPagePreview('/tmp/book.djvu', 1, undefined);

        expect(preview.width).toBe(3);
        expect(preview.height).toBe(2);
        expect(Buffer.from(preview.bytes)).toEqual(mocks.tinyPng);
        expect(mocks.convertDjvuPageToImage).toHaveBeenCalledWith(
            '/tmp/book.djvu',
            expect.stringMatching(/\.png$/u),
            1,
            expect.any(String),
            expect.objectContaining({ format: 'png' }),
        );
    });

    it('stops cooperatively between decode and PNG read when aborted right after decode', async () => {
        const controller = new AbortController();
        mocks.convertDjvuPageToImage.mockImplementationOnce(async (_inputPath, outputPath) => {
            controller.abort(new DOMException('Scroll canceled', 'AbortError'));
            return {
                success: true,
                outputPath,
                fileSize: mocks.tinyPng.byteLength,
                width: 3,
                height: 2,
                present: true,
            };
        });

        await expect(renderDjvuPagePreview('/tmp/book.djvu', 1, undefined, { signal: controller.signal })).rejects.toThrow(
            'Scroll canceled',
        );
        expect(mocks.readFile).not.toHaveBeenCalled();
    });

    it('caches probed page sizes and source info per revision', async () => {
        mocks.runDesktopEngine.mockResolvedValueOnce({
            output: null,
            report: {
                op: 'page-sizes',
                value: [{ width: 800, height: 1200, dpi: 300 }],
            },
        });
        const sizes = await getDjvuPageSizesForViewing('/tmp/bounded-sizes.djvu', 1);
        expect(sizes).toEqual([{ width: 800, height: 1200, dpi: 300 }]);
        const info = await getDjvuPageSourceInfoForViewing('/tmp/bounded-sizes.djvu', 1);
        expect(info.pageCount).toBe(1);
        expect(info.pageSize).toEqual({ width: 800, height: 1200, dpi: 300 });
        expect(mocks.runDesktopEngine).toHaveBeenCalledTimes(1);
    });
});
