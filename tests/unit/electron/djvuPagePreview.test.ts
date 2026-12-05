import {basename, join} from 'node:path';
import {decode as decodePng} from 'fast-png';
import {escapeRegExp} from 'es-toolkit/string';
import type * as TDdjvuConversionModule from '@electron/features/djvu/main/ddjvuConversion';
import type {IJobBrokerRunContext} from '@electron/resources/jobBroker';
import {beforeEach, describe, expect, it, vi} from 'vitest';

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
                return {bytesRead};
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
                  ? Promise.reject(Object.assign(new Error('no scratch record'), {code: 'ENOENT'}))
                  : Reflect.apply(mocks.readFile, undefined, [path, ...args]),
        rm: mocks.rm,
        stat: (path: string, ...args: unknown[]) =>
            Reflect.apply(isEnginePath(path) ? actual.stat : mocks.stat, undefined, [path, ...args]),
    };
});
vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({runDjvuEngine: mocks.runDjvuEngine}));
vi.mock('@electron/features/djvu/main/ddjvuConversion', async (importOriginal) => ({
    ...(await importOriginal<typeof TDdjvuConversionModule>()),
    convertDjvuPageToImage: mocks.convertDjvuPageToImage,
}));

const {
    clearDjvuPageSizeCacheForTests,
    DJVU_PAGE_SIZE_ARRAY_MAX_PAGES,
    DjvuPageSizeArrayLimitError,
    getDjvuPageSizeForViewing,
    getDjvuPageSizeWindowsForViewing,
    getDjvuPageSizesForViewing,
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
        mocks.runDjvuEngine.mockImplementation(async (request: {type: string; pageNumbers?: readonly number[]}) => {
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
                return Array.from({length: count}, () => ({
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

    it('raises unsafe full-resolution preview requests to the minimum subsample floor', async () => {
        mocks.runDjvuEngine.mockImplementation(async (request: {type: string}) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 1,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            return [
                {
                    width: 10_000,
                    height: 10_000,
                    dpi: 300,
                },
            ];
        });

        await renderDjvuPagePreview('/tmp/book.djvu', 1, {subsample: 1});

        expect(mocks.convertDjvuPageToImage).toHaveBeenCalledWith(
            '/tmp/book.djvu',
            expect.stringMatching(new RegExp(`^${escapeRegExp(join('/tmp/djvu-preview-test', 'page-1-'))}.+\\.ppm$`, 'u')),
            1,
            expect.stringMatching(/^djvu-preview-page-1-/u),
            {
                format: 'ppm',
                subsample: 2,
            },
        );
    });

    it('ignores over-native target size for previews', async () => {
        mocks.runDjvuEngine.mockImplementation(async (request: {type: string}) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 1,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            return [
                {
                    width: 1293,
                    height: 1966,
                    dpi: 300,
                },
            ];
        });

        await renderDjvuPagePreview('/tmp/book.djvu', 1, {targetWidthPx: 2484});

        expect(mocks.convertDjvuPageToImage).toHaveBeenCalledWith(
            '/tmp/book.djvu',
            expect.stringMatching(new RegExp(`^${escapeRegExp(join('/tmp/djvu-preview-test', 'page-1-'))}.+\\.ppm$`, 'u')),
            1,
            expect.stringMatching(/^djvu-preview-page-1-/u),
            {format: 'ppm'},
        );
    });

    it('downsamples viewport previews directly in the DjVuLibre engine', async () => {
        mocks.runDjvuEngine.mockImplementation(async (request: {type: string}) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 1,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            return [
                {
                    width: 1293,
                    height: 1966,
                    dpi: 300,
                },
            ];
        });

        await renderDjvuPagePreview('/tmp/book.djvu', 1, {targetWidthPx: 400});

        expect(mocks.convertDjvuPageToImage).toHaveBeenCalledWith(
            '/tmp/book.djvu',
            expect.stringMatching(new RegExp(`^${escapeRegExp(join('/tmp/djvu-preview-test', 'page-1-'))}.+\\.ppm$`, 'u')),
            1,
            expect.stringMatching(/^djvu-preview-page-1-/u),
            {
                format: 'ppm',
                targetHeightPx: 608,
                targetWidthPx: 400,
            },
        );
    });

    it('reuses the page metrics loaded at open instead of probing per preview', async () => {
        mocks.runDjvuEngine.mockResolvedValueOnce([
            {
                width: 1293,
                height: 1966,
                dpi: 300,
            },
        ]);
        await getDjvuPageSizesForViewing('/tmp/book.djvu', 1);

        await renderDjvuPagePreview('/tmp/book.djvu', 1, {targetWidthPx: 400});

        expect(mocks.runDjvuEngine).toHaveBeenCalledOnce();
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

    it('refuses dense page-size arrays above the bounded compatibility ceiling', async () => {
        await expect(getDjvuPageSizesForViewing('/tmp/too-many.djvu', DJVU_PAGE_SIZE_ARRAY_MAX_PAGES + 1)).rejects.toBeInstanceOf(
            DjvuPageSizeArrayLimitError,
        );
    });

    it('invalidates cached page metrics when the file revision changes at the same path', async () => {
        let revisionMtime = 1;
        mocks.stat.mockImplementation(async () => ({
            isFile: () => true,
            mtimeMs: revisionMtime,
            size: 100 + revisionMtime,
        }));

        await getDjvuPageSizeForViewing('/tmp/book.djvu', 1);
        const callsAfterFirst = mocks.runDjvuEngine.mock.calls.length;
        await getDjvuPageSizeForViewing('/tmp/book.djvu', 1);
        expect(mocks.runDjvuEngine.mock.calls.length).toBe(callsAfterFirst);

        revisionMtime = 2;
        await getDjvuPageSizeForViewing('/tmp/book.djvu', 1);
        expect(mocks.runDjvuEngine.mock.calls.length).toBeGreaterThan(callsAfterFirst);
    });

    it('rejects oversized PPM output before reading it into memory', async () => {
        mocks.stat.mockImplementation(async (targetPath?: string) => ({
            isFile: () => true,
            mtimeMs: 1,
            size: targetPath?.endsWith('.ppm') ? 256 * 1024 * 1024 : 100,
        }));

        await expect(renderDjvuPagePreview('/tmp/book.djvu', 1)).rejects.toThrow('DjVu preview output exceeds safe read limit');
    });

    it('encodes PPM preview pixels directly into a valid lossless RGB PNG without spawning native tools', async () => {
        const preview = await renderDjvuPagePreview('/tmp/book.djvu', 1);

        expect(preview.width).toBe(3);
        expect(preview.height).toBe(2);
        const decoded = decodePng(preview.bytes);
        expect(decoded.width).toBe(3);
        expect(decoded.height).toBe(2);
        expect(decoded.channels).toBe(3);
        expect(Buffer.from(decoded.data)).toEqual(mocks.tinyPixels);
    });

    it('forwards active brokerRun and onTerminationProof so preview decode reuses the preview lease', async () => {
        const onTerminationProof = vi.fn();
        const brokerRun = {
            broker: {} as IJobBrokerRunContext['broker'],
            lease: {} as IJobBrokerRunContext['lease'],
            onTerminationProof,
        };

        await renderDjvuPagePreview('/tmp/book.djvu', 1, {subsample: 1}, {brokerRun, onTerminationProof});

        expect(mocks.convertDjvuPageToImage).toHaveBeenCalledWith(
            '/tmp/book.djvu',
            expect.stringMatching(new RegExp(`^${escapeRegExp(join('/tmp/djvu-preview-test', 'page-1-'))}.+\\.ppm$`, 'u')),
            1,
            expect.stringMatching(/^djvu-preview-page-1-/u),
            {
                format: 'ppm',
                brokerRun,
                onTerminationProof,
            },
        );
    });

    it('S3: admits and completes a 45 MP preview under a 2-core / 4 GiB / 600 MiB available real JobBroker without nested leaf stalls', async () => {
        const {EventEmitter} = await import('node:events');
        const {estimateDjvuRenderResidentBytes} = await import('@contracts/djvuEngine');
        const {DJVU_PREVIEW_MAX_PIXELS, resolveDjvuPreviewResidentBytes} = await import('@electron/features/djvu/main/djvuPreviewBudget');
        const MIB = 1024 * 1024;
        const GIB = 1024 * MIB;

        vi.resetModules();
        class FakePreviewWorker extends EventEmitter {
            public postMessage(message: {id: number; type: string; outputPath?: string}) {
                queueMicrotask(() => {
                    if (message.type === 'getDocInfo') {
                        this.emit('message', {
                            id: message.id,
                            ok: true,
                            heapBytes: 16 * MIB,
                            result: {pageCount: 1, sourceDpi: 300, isIndirect: false, files: []},
                        });
                    } else if (message.type === 'getPageSizes') {
                        this.emit('message', {
                            id: message.id,
                            ok: true,
                            heapBytes: 16 * MIB,
                            result: [{width: 7_500, height: 6_000, dpi: 300}],
                        });
                    } else if (message.type === 'renderPageToFile') {
                        this.emit('message', {
                            id: message.id,
                            ok: true,
                            heapBytes: 64 * MIB,
                            result: {width: 3, height: 2, present: true},
                        });
                    }
                });
            }

            public terminate() {
                queueMicrotask(() => this.emit('exit', 0));
                return Promise.resolve(0);
            }
        }
        vi.doMock('node:worker_threads', async (importOriginal) => {
            const actual = await importOriginal<typeof import('node:worker_threads')>();
            return {
                ...actual,
                Worker: FakePreviewWorker,
            };
        });
        const lowTierProfile = {
            logicalCpus: 2,
            totalRamBytes: 4 * GIB,
            safeMode: false,
            detectedTier: 'low' as const,
            performanceMode: 'auto' as const,
            tier: 'low' as const,
        };
        vi.doMock('@electron/resources/hostResourceProfile', () => ({
            getHostResourceProfileSnapshot: () => lowTierProfile,
        }));
        vi.doUnmock('@electron/features/djvu/main/djvuEnginePool');
        vi.doUnmock('@electron/features/djvu/main/ddjvuConversion');

        const jobBrokerModule = await import('@electron/resources/jobBroker');
        const {JobBroker, resolveMainJobBrokerCapacity} = jobBrokerModule;
        const capacity = resolveMainJobBrokerCapacity(lowTierProfile);
        const testBroker = new JobBroker(capacity, {
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes: 600 * MIB,
                freeBytes: 600 * MIB,
                platform: 'darwin',
            }),
        });
        const acquireSpy = vi.spyOn(testBroker, 'acquire');
        const brokerSpy = vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(testBroker);
        const realPool = await import('@electron/features/djvu/main/djvuEnginePool');
        const realPagePreview = await import('@electron/features/djvu/main/pagePreview');

        try {
            const previewResidentBytes = resolveDjvuPreviewResidentBytes(capacity);
            expect(previewResidentBytes).toBeGreaterThanOrEqual(estimateDjvuRenderResidentBytes(DJVU_PREVIEW_MAX_PIXELS));

            const preview = await testBroker.run(
                {
                    ownerId: 'djvu-preview:1',
                    kind: 'djvu-preview',
                    priority: 'visible',
                    perOwnerLimit: 1,
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: previewResidentBytes,
                        nativeProcesses: 0,
                        ioWeight: 1,
                    },
                },
                (brokerRun) =>
                    realPagePreview.renderDjvuPagePreview(
                        '/tmp/book-45mp.djvu',
                        1,
                        {subsample: 1},
                        {
                            brokerRun,
                            onTerminationProof: brokerRun.onTerminationProof,
                        },
                    ),
            );

            expect(preview.width).toBe(3);
            expect(preview.height).toBe(2);
            // Only the outer djvu-preview lease was acquired; no nested leaf lease stalled under 600 MiB available.
            expect(acquireSpy).toHaveBeenCalledTimes(1);
            expect(testBroker.getSnapshot().active).toBe(0);
        } finally {
            realPool.shutdownDjvuEnginePool();
            realPagePreview.clearDjvuPageSizeCacheForTests();
            brokerSpy.mockRestore();
            vi.doUnmock('@electron/resources/hostResourceProfile');
            vi.doUnmock('node:worker_threads');
        }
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

        await expect(renderDjvuPagePreview('/tmp/book.djvu', 1, undefined, {signal: controller.signal})).rejects.toThrow('Scroll canceled');
        expect(mocks.open).not.toHaveBeenCalled();
    });
});
