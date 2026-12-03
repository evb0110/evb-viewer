import type * as TViMockOriginalModule from '@electron/resources/jobBroker';
import type * as TImageExportModule from '@electron/features/image-export/main/export';
import type * as FsPromises from 'fs/promises';

import {mkdtemp, readdir, readFile, rm, writeFile} from 'node:fs/promises';
import {existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {usingManagedScratchScope} from '@electron/utils/managedScratchTemp';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {
    createStopPoint,
    listStagedNames,
    refuseCompletionAppend,
    restartAfterCrash,
} from '@tests/unit/electron/helpers/crashedExportRestart';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

const mocks = vi.hoisted(() => ({
    getPageCount: vi.fn(),
    getPageSizeWindows: vi.fn(),
    convertPage: vi.fn(),
    convertPpmToImage: vi.fn(),
    combineTiff: vi.fn(),
    // A real broker per test, so a lease kept for an unproven child stays in its test.
    broker: null as InstanceType<typeof TViMockOriginalModule.JobBroker> | null,
    promoteStagedFiles: vi.fn(),
    createStagedFilePublicationLedger: vi.fn<(scratchPath?: string | null) => {promotedFiles: unknown[]}>(() => ({promotedFiles: []})),
    commitStagedFilePublications: vi.fn(),
    rollbackStagedFilePublications: vi.fn(),
    estimateTask: vi.fn(),
    appTempDir: '',
    beforeAppend: null as ((path: string, data: string) => Promise<void>) | null,
}));

vi.mock('fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof FsPromises>();
    return {
        ...actual,
        appendFile: async (
            path: Parameters<typeof actual.appendFile>[0],
            data: string,
            options?: Parameters<typeof actual.appendFile>[2],
        ) => {
            await mocks.beforeAppend?.(String(path), data);
            return actual.appendFile(path, data, options);
        },
    };
});

// A flush matters only across a power cut, which no unit test can make. On a
// busy disk each one waits for the disk's whole journal, seconds at a time.
vi.mock('@electron/utils/fsyncPath', () => ({
    fsyncDirectory: async () => undefined,
    fsyncDirectorySync: () => undefined,
    fsyncFile: async () => undefined,
    fsyncFileSync: () => undefined,
}));
vi.mock('@electron/features/djvu/main/metadata', () => ({
    getDjvuPageCount: mocks.getPageCount,
    getDjvuResolution: async () => 300,
}));
vi.mock('@electron/features/djvu/main/buildOptimizedPdf', () => ({buildOptimizedPdf: mocks.estimateTask}));
vi.mock('@electron/features/djvu/public', () => ({
    cancelConversion: vi.fn(async () => undefined),
    convertDjvuPageToImage: mocks.convertPage,
    getDjvuPageCount: mocks.getPageCount,
    getDjvuPageSizeForViewing: async () => ({
        width: 1000,
        height: 1400,
    }),
    getDjvuPageSizeWindowsForViewing: mocks.getPageSizeWindows,
}));
vi.mock('@electron/utils/appTempDir', () => ({getAppTempDir: () => mocks.appTempDir}));
vi.mock('@electron/features/image-export/main/export', async () => ({
    validateImageExportPath: (await vi.importActual<typeof TImageExportModule>('@electron/features/image-export/main/export'))
        .validateImageExportPath,
    convertRenderedPpmToImage: mocks.convertPpmToImage,
    promoteStagedFiles: mocks.promoteStagedFiles,
    createStagedFilePublicationLedger: mocks.createStagedFilePublicationLedger,
    commitStagedFilePublications: mocks.commitStagedFilePublications,
    rollbackStagedFilePublications: mocks.rollbackStagedFilePublications,
}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        tryResolvePdfImageCombineHostWasmPath: () => '/wasm/evb-pdf-image-combine-host.wasm',
        runPdfImageCombineHostTiffInWorker: mocks.combineTiff,
    };
});
vi.mock('@electron/resources/jobBroker', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    mainJobBroker: new Proxy(
        {},
        {
            get: (_target, key) => {
                const broker = mocks.broker!;
                const value: unknown = Reflect.get(broker, key);
                return typeof value === 'function' ? value.bind(broker) : value;
            },
        },
    ),
}));

const LEASE_CAPACITY = {
    cpuTokens: 4,
    estimatedResidentBytes: 4 * 1024 ** 3,
    nativeProcesses: 4,
    ioWeight: 8,
};

describe('DjVu image export limits', () => {
    let tempDir = '';
    afterEach(async () =>
        rm(tempDir, {
            recursive: true,
            force: true,
        }),
    );

    beforeEach(async () => {
        vi.clearAllMocks();
        const {JobBroker} = await import('@electron/resources/jobBroker');
        mocks.broker = new JobBroker(LEASE_CAPACITY);
        mocks.beforeAppend = null;
        mocks.promoteStagedFiles.mockImplementation(
            async (
                files: Array<{
                    targetPath: string;
                    suffix: string;
                }>,
            ) => {
                const {buildOutputPathWithSuffix} = await import('@electron/utils/boundedPathComponent');
                return files.map((file) => buildOutputPathWithSuffix(file.targetPath, file.suffix));
            },
        );
        mocks.getPageCount.mockResolvedValue(1);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: [
                    {
                        width: 1_000,
                        height: 1_000,
                        dpi: 300,
                    },
                ],
            };
        });
    });

    it('refuses an oversized page before starting a PNG render process', async () => {
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: [
                    {
                        width: 8_193,
                        height: 100,
                        dpi: 300,
                    },
                ],
            };
        });
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        const blockingLease = await mocks.broker!.acquire({
            ownerId: 'saturate-broker',
            kind: 'blocking-test-lease',
            priority: 'user',
            resources: LEASE_CAPACITY,
        });
        try {
            await expect(exportDjvuPagesAsPng('/books/large.djvu', '/exports/page.png')).rejects.toThrow(
                'exceeds the image export raster limit',
            );
            expect(mocks.convertPage).not.toHaveBeenCalled();
            expect(mocks.broker!.getSnapshot()).toMatchObject({
                active: 1,
                queued: 0,
            });
        } finally {
            blockingLease.release();
        }
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('refuses a non-TIFF accepted destination without replacing either file', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-tiff-destination-'));
        const chosen = join(tempDir, 'doc.png');
        const unchosen = join(tempDir, 'doc.tif');
        await writeFile(chosen, 'chosen original');
        await writeFile(unchosen, 'unchosen original');
        const {exportDjvuAsMultiPageTiff} = await import('@electron/features/image-export/main/djvuImageExport');
        await expect(exportDjvuAsMultiPageTiff('/books/source.djvu', chosen)).rejects.toThrow('Choose a file name ending in .tif, .tiff');
        expect(await readFile(chosen, 'utf8')).toBe('chosen original');
        expect(await readFile(unchosen, 'utf8')).toBe('unchosen original');
    });

    it('allows multiple pages beyond the former aggregate raster budget', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-tiff-batch-test-'));
        mocks.getPageCount.mockResolvedValue(5);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 5}, () => ({
                    width: 8_000,
                    height: 8_000,
                    dpi: 300,
                })),
            };
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 3,
            };
        });
        mocks.combineTiff.mockResolvedValue(true);
        const {exportDjvuAsMultiPageTiff} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(
            exportDjvuAsMultiPageTiff('/books/large.djvu', join(tempDir, 'book.tiff'), {
                scratch: {using: async (_prefix, run) => run(tempDir)},
            }),
        ).resolves.toEqual([join(tempDir, 'book.tiff')]);
        expect(mocks.convertPage).toHaveBeenCalledTimes(5);
        expect(mocks.combineTiff).toHaveBeenCalledOnce();
    });

    it('splits large TIFF exports into bounded output files', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-tiff-split-test-'));
        mocks.getPageCount.mockResolvedValue(9);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 9}, () => ({
                    width: 1_000,
                    height: 1_000,
                    dpi: 300,
                })),
            };
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 3,
            };
        });
        const batchSizes: number[] = [];
        mocks.combineTiff.mockImplementation(async (options: {inputPaths: string[]}) => {
            batchSizes.push(options.inputPaths.length);
            return {
                outputPath: '',
                bytesWritten: 4,
                pageCount: options.inputPaths.length,
                wasmLinearMemoryBytes: 0,
            };
        });
        const {exportDjvuAsMultiPageTiff} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(
            exportDjvuAsMultiPageTiff('/books/large.djvu', join(tempDir, 'book.tiff'), {
                cancelGroup: 'djvu-tiff-cancel-group',
                scratch: {using: async (_prefix, run) => run(tempDir)},
            }),
        ).resolves.toEqual([join(tempDir, 'book-part-001.tiff'), join(tempDir, 'book-part-002.tiff')]);
        expect(batchSizes).toEqual([8, 1]);
        expect(mocks.combineTiff).toHaveBeenCalledWith(
            expect.objectContaining({
                wasmPath: '/wasm/evb-pdf-image-combine-host.wasm',
                inputPaths: expect.any(Array),
                outputPath: expect.stringContaining(tempDir),
                stagedOutputPath: expect.any(String),
                dpi: 300,
                onTerminationProof: expect.any(Function),
            }),
        );
        expect((await readdir(tempDir)).filter((name) => name.endsWith('.ppm'))).toEqual([]);
    });

    it('keeps the pages of a TIFF batch whose native writer may still read them', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-tiff-unproven-writer-test-'));
        mocks.appTempDir = tempDir;
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 3,
            };
        });
        let batchPaths: string[] = [];
        const writerGone = Promise.withResolvers<boolean>();
        mocks.combineTiff.mockImplementation(
            async (options: {inputPaths: string[]; onTerminationProof?: (proof: Promise<boolean>) => void}) => {
                batchPaths = options.inputPaths;
                options.onTerminationProof?.(writerGone.promise);
                throw markUnprovenNativeTermination(new Error('native TIFF writer timed out'), 'native TIFF writer was not proven dead');
            },
        );
        const {exportDjvuAsMultiPageTiff} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(exportDjvuAsMultiPageTiff('/books/book.djvu', join(tempDir, 'book.tif'))).rejects.toThrow(
            'native TIFF writer timed out',
        );

        expect(batchPaths).toHaveLength(1);
        await expect(readFile(batchPaths[0]!, 'utf8')).resolves.toBe('ppm');
        // The combine lease stays charged while the writer may be running,
        // and for good once its end is known to be unprovable.
        const combineCharge = {
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 3,
        };
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 1,
            used: combineCharge,
        });
        writerGone.resolve(false);
        await new Promise((resolve) => setImmediate(resolve));
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 1,
            used: combineCharge,
        });
    });

    it.each([
        ['exportDjvuPagesAsPng', 'page.png'],
        ['exportDjvuAsMultiPageTiff', 'book.tif'],
    ] as const)('%s keeps a page whose renderer may still write it', async (exportName, outputName) => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-unproven-render-test-'));
        mocks.appTempDir = tempDir;
        mocks.rollbackStagedFilePublications.mockResolvedValue(undefined);
        let ppmPath = '';
        const rendererGone = Promise.withResolvers<boolean>();
        mocks.convertPage.mockImplementation(
            async (
                _source: string,
                outputPath: string,
                _page: number,
                _jobId: string,
                options: {onTerminationProof?: (proof: Promise<boolean>) => void},
            ) => {
                ppmPath = outputPath;
                await writeFile(outputPath, 'partial ppm');
                options.onTerminationProof?.(rendererGone.promise);
                return {
                    success: false,
                    outputPath,
                    fileSize: 0,
                    error: 'ddjvu timed out',
                    cause: markUnprovenNativeTermination(new Error('ddjvu timed out'), 'ddjvu was not proven dead'),
                };
            },
        );
        const djvuImageExport = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(djvuImageExport[exportName]('/books/book.djvu', join(tempDir, outputName))).rejects.toThrow('ddjvu timed out');

        await expect(readFile(ppmPath, 'utf8')).resolves.toBe('partial ppm');
        // The page lease stays charged until the renderer is proven gone, using nativeProcesses: 0 for worker-thread renders.
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 1,
            used: {
                cpuTokens: 1,
                nativeProcesses: 0,
            },
        });
        rendererGone.resolve(true);
        await vi.waitFor(() =>
            expect(mocks.broker!.getSnapshot()).toMatchObject({
                active: 0,
                used: {
                    cpuTokens: 0,
                    nativeProcesses: 0,
                },
            }),
        );
        await vi.waitFor(() => expect(existsSync(ppmPath)).toBe(false));
    });

    it('does not promote an early PNG page when a later render fails', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-png-transaction-test-'));
        mocks.getPageCount.mockResolvedValue(2);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 2}, () => ({
                    width: 1_000,
                    height: 1_000,
                    dpi: 300,
                })),
            };
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string, page: number) => {
            if (page === 2) {
                throw new Error('second page failed');
            }
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 3,
            };
        });
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            const pngPath = `${ppmPath}.png`;
            await writeFile(pngPath, 'png');
            return pngPath;
        });
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(
            exportDjvuPagesAsPng('/books/failure.djvu', join(tempDir, 'page.png'), {
                scratch: {using: async (_prefix, run) => run(tempDir)},
            }),
        ).rejects.toThrow('second page failed');

        expect(mocks.promoteStagedFiles).not.toHaveBeenCalled();
    });

    it('rolls back an earlier PNG batch when a later render fails', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-png-rollback-test-'));
        mocks.getPageCount.mockResolvedValue(2);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 2}, () => ({
                    width: 1_000,
                    height: 1_000,
                    dpi: 300,
                })),
            };
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 1.5 * 1024 * 1024 * 1024,
            };
        });
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            if (ppmPath.includes('page-2.ppm')) {
                throw new Error('second page failed');
            }
            const pngPath = `${ppmPath}.png`;
            await writeFile(pngPath, 'png');
            return pngPath;
        });
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(
            exportDjvuPagesAsPng('/books/failure.djvu', join(tempDir, 'page.png'), {
                scratch: {using: async (_prefix, run) => run(tempDir)},
            }),
        ).rejects.toThrow('second page failed');

        expect(mocks.promoteStagedFiles).toHaveBeenCalledOnce();
        expect(mocks.rollbackStagedFilePublications).toHaveBeenCalledOnce();
        expect(mocks.commitStagedFilePublications).not.toHaveBeenCalled();
    });

    it('keeps the files of an unproven PNG writer when the earlier batch rollback also fails', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-png-unproven-rollback-test-'));
        mocks.appTempDir = tempDir;
        mocks.getPageCount.mockResolvedValue(2);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 2}, () => ({
                    width: 1_000,
                    height: 1_000,
                    dpi: 300,
                })),
            };
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 1.5 * 1024 * 1024 * 1024,
            };
        });
        let unresolvedInput = '';
        let unresolvedOutput = '';
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            const pngPath = `${ppmPath}.png`;
            if (!ppmPath.includes('page-2.ppm')) {
                await writeFile(pngPath, 'png');
                return pngPath;
            }
            // The encoder's tree was not proven dead, so it may still read the
            // input or write the output: the export must keep both files.
            unresolvedInput = ppmPath;
            unresolvedOutput = pngPath;
            await writeFile(pngPath, 'native partial output');
            throw markUnprovenNativeTermination(new Error('encoder not proven dead'), 'encoder owns both page files');
        });
        mocks.rollbackStagedFilePublications.mockRejectedValue(new Error('previous batch backup cannot be restored'));
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(exportDjvuPagesAsPng('/books/failure.djvu', join(tempDir, 'page.png'))).rejects.toThrow('rollback was incomplete');

        expect(await readFile(unresolvedInput, 'utf8')).toBe('ppm');
        expect(await readFile(unresolvedOutput, 'utf8')).toBe('native partial output');
    });

    it('resets PNG staged-byte accounting after each promoted batch', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-png-batch-test-'));
        mocks.getPageCount.mockResolvedValue(2);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 2}, () => ({
                    width: 1_000,
                    height: 1_000,
                    dpi: 300,
                })),
            };
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 1.5 * 1024 * 1024 * 1024,
            };
        });
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            const pngPath = `${ppmPath}.png`;
            await writeFile(pngPath, 'png');
            return pngPath;
        });
        const promotedBatchSizes: number[] = [];
        mocks.promoteStagedFiles.mockImplementation(
            async (
                stagedFiles: Array<{
                    targetPath: string;
                    suffix: string;
                }>,
            ) => {
                promotedBatchSizes.push(stagedFiles.length);
                const {buildOutputPathWithSuffix} = await import('@electron/utils/boundedPathComponent');
                return stagedFiles.map((file) => buildOutputPathWithSuffix(file.targetPath, file.suffix));
            },
        );
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(
            exportDjvuPagesAsPng('/books/large.djvu', join(tempDir, 'page.png'), {scratch: {using: async (_prefix, run) => run(tempDir)}}),
        ).resolves.toHaveLength(2);
        expect(promotedBatchSizes).toEqual([1, 1]);
    });

    it('preserves a derived page collision even when each publication batch holds one page', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-single-batch-collision-'));
        mocks.getPageCount.mockResolvedValue(2);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 2}, () => ({
                    width: 1000,
                    height: 1000,
                    dpi: 300,
                })),
            };
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 1.5 * 1024 ** 3,
            };
        });
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            await writeFile(`${ppmPath}.png`, 'new page bytes');
            return `${ppmPath}.png`;
        });
        const actual = await vi.importActual<typeof TImageExportModule>('@electron/features/image-export/main/export');
        mocks.promoteStagedFiles.mockImplementation(actual.promoteStagedFiles);
        mocks.createStagedFilePublicationLedger.mockImplementation(actual.createStagedFilePublicationLedger);
        mocks.commitStagedFilePublications.mockImplementation(actual.commitStagedFilePublications);
        mocks.rollbackStagedFilePublications.mockImplementation(actual.rollbackStagedFilePublications);
        const rival = join(tempDir, 'book-page-001.png');
        let publications = 0;
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');
        try {
            const paths = await exportDjvuPagesAsPng('/books/book.djvu', join(tempDir, 'book.png'), {
                scratch: {using: async (_prefix, run) => run(tempDir)},
                beforePublish: async () => {
                    if (publications++ === 0) {
                        await writeFile(rival, 'earlier page bytes');
                    }
                },
            });
            expect(paths).toEqual([join(tempDir, 'book-page-001-1.png'), join(tempDir, 'book-page-002.png')]);
            expect(await readFile(rival, 'utf8')).toBe('earlier page bytes');
            for (const path of paths) {
                expect(await readFile(path, 'utf8')).toBe('new page bytes');
            }
            expect(listStagedNames(tempDir)).toEqual([]);
        } finally {
            mocks.commitStagedFilePublications.mockReset();
            mocks.rollbackStagedFilePublications.mockReset();
            mocks.createStagedFilePublicationLedger.mockImplementation(() => ({promotedFiles: []}));
        }
    });

    it('exports selected pages above 100,000 without creating a dense page list', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-large-page-selection-test-'));
        mocks.getPageCount.mockResolvedValue(100_001);
        mocks.getPageSizeWindows.mockImplementation(async function* (_path: string, pageCount: number) {
            for (let firstPage = 1; firstPage <= pageCount;) {
                const lastPage = Math.min(pageCount, firstPage + 255);
                yield {
                    firstPage,
                    sizes: Array.from({length: lastPage - firstPage + 1}, () => ({
                        width: 1_000,
                        height: 1_000,
                        dpi: 300,
                    })),
                };
                firstPage = lastPage + 1;
            }
        });
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string, page: number) => {
            await writeFile(ppmPath, `ppm-${page}`);
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 3,
            };
        });
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            const pngPath = `${ppmPath}.png`;
            await writeFile(pngPath, 'png');
            return pngPath;
        });
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        const outputPaths = await exportDjvuPagesAsPng('/books/large.djvu', join(tempDir, 'page.png'), {
            pageNumbers: [100_000, 100_001],
            scratch: {using: async (_prefix, run) => run(tempDir)},
        });

        expect(outputPaths).toEqual([join(tempDir, 'page-page-100000.png'), join(tempDir, 'page-page-100001.png')]);
        expect(mocks.convertPage.mock.calls.map(([, , page]) => page)).toEqual([100_000, 100_001]);
        expect(mocks.getPageSizeWindows).toHaveBeenCalledWith('/books/large.djvu', 100_001, {pageNumbers: [100_000, 100_001]});
    });

    it('stops a million-page size scan as soon as cancellation arrives', async () => {
        mocks.getPageCount.mockResolvedValue(1_000_001);
        const controller = new AbortController();
        mocks.getPageSizeWindows.mockImplementation(async function* (_path: string, _pageCount: number, options?: {signal?: AbortSignal}) {
            yield {
                firstPage: 1,
                sizes: [
                    {
                        width: 1_000,
                        height: 1_000,
                        dpi: 300,
                    },
                ],
            };
            controller.abort();
            if (options?.signal?.aborted) {
                throw new Error('The operation was aborted');
            }
        });
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(exportDjvuPagesAsPng('/books/million-page.djvu', '/exports/page.png', {signal: controller.signal})).rejects.toThrow(
            'aborted',
        );
        expect(mocks.convertPage).not.toHaveBeenCalled();
    });

    it('removes the staged PNG of a DjVu export stopped before publishing, on the next start', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-png-crash-test-'));
        const appTempRoot = join(tempDir, 'app-temp');
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 3,
            };
        });
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            const pngPath = `${ppmPath}.png`;
            await writeFile(pngPath, 'png');
            return pngPath;
        });
        const outputPath = join(tempDir, 'crash.png');
        await writeFile(join(tempDir, '.fedcba9876543210.tmp'), 'not recorded');
        await writeFile(join(tempDir, 'unrelated.tmp'), 'keep');
        const publish = createStopPoint();
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');
        // The hook never settles, so the export stops there as a killed process would.
        void exportDjvuPagesAsPng('/books/crash.djvu', outputPath, {
            scratch: {using: (prefix, run) => usingManagedScratchScope(prefix, appTempRoot, run)},
            beforePublish: publish.stop,
        });
        await publish.reached;
        expect(listStagedNames(tempDir)).toHaveLength(2);

        await restartAfterCrash(appTempRoot);

        expect(listStagedNames(tempDir)).toEqual(['.fedcba9876543210.tmp']);
        await expect(readFile(join(tempDir, 'unrelated.tmp'), 'utf8')).resolves.toBe('keep');
        expect(existsSync(outputPath)).toBe(false);
    });

    it('removes the staged TIFF of a DjVu export stopped before publishing, on the next start', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-tiff-crash-test-'));
        const appTempRoot = join(tempDir, 'app-temp');
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
            await writeFile(ppmPath, 'ppm');
            return {
                success: true,
                outputPath: ppmPath,
                fileSize: 3,
            };
        });
        mocks.combineTiff.mockImplementation(async (options: {outputPath: string}) => {
            await writeFile(options.outputPath, 'tiff');
            return {
                outputPath: options.outputPath,
                bytesWritten: 4,
                pageCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });
        const outputPath = join(tempDir, 'crash.tif');
        await writeFile(join(tempDir, '.fedcba9876543210.tmp'), 'not recorded');
        await writeFile(join(tempDir, 'unrelated.tmp'), 'keep');
        const publish = createStopPoint();
        const {exportDjvuAsMultiPageTiff} = await import('@electron/features/image-export/main/djvuImageExport');
        void exportDjvuAsMultiPageTiff('/books/crash.djvu', outputPath, {
            scratch: {using: (prefix, run) => usingManagedScratchScope(prefix, appTempRoot, run)},
            beforePublish: publish.stop,
        });
        await publish.reached;
        expect(listStagedNames(tempDir)).toHaveLength(2);

        await restartAfterCrash(appTempRoot);

        expect(listStagedNames(tempDir)).toEqual(['.fedcba9876543210.tmp']);
        await expect(readFile(join(tempDir, 'unrelated.tmp'), 'utf8')).resolves.toBe('keep');
        expect(existsSync(outputPath)).toBe(false);
    });

    // A read-only record is refused by the filesystem, except on Windows or as root.
    it.skipIf(process.platform === 'win32' || process.getuid?.() === 0)(
        'preserves late originals and removes suffixed DjVu TIFF parts when recording completion fails',
        async () => {
            tempDir = await mkdtemp(join(tmpdir(), 'djvu-tiff-completion-test-'));
            const appTempRoot = join(tempDir, 'app-temp');
            const actualExport = await vi.importActual<typeof TImageExportModule>('@electron/features/image-export/main/export');
            mocks.promoteStagedFiles.mockImplementation(actualExport.promoteStagedFiles);
            mocks.createStagedFilePublicationLedger.mockImplementation(actualExport.createStagedFilePublicationLedger);
            mocks.commitStagedFilePublications.mockImplementation(actualExport.commitStagedFilePublications);
            mocks.getPageCount.mockResolvedValue(9);
            mocks.getPageSizeWindows.mockImplementation(async function* () {
                yield {
                    firstPage: 1,
                    sizes: Array.from({length: 9}, () => ({
                        width: 1_000,
                        height: 1_000,
                        dpi: 300,
                    })),
                };
            });
            mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string) => {
                await writeFile(ppmPath, 'ppm');
                return {
                    success: true,
                    outputPath: ppmPath,
                    fileSize: 3,
                };
            });
            mocks.combineTiff.mockImplementation(async (options: {outputPath: string}) => {
                await writeFile(options.outputPath, 'new-tiff');
                return {
                    outputPath: options.outputPath,
                    bytesWritten: 8,
                    pageCount: 1,
                    wasmLinearMemoryBytes: 0,
                };
            });
            const targets = [join(tempDir, 'book-part-001.tif'), join(tempDir, 'book-part-002.tif')];
            mocks.beforeAppend = refuseCompletionAppend;
            const {exportDjvuAsMultiPageTiff} = await import('@electron/features/image-export/main/djvuImageExport');
            try {
                await expect(
                    exportDjvuAsMultiPageTiff('/books/book.djvu', join(tempDir, 'book.tif'), {
                        scratch: {using: (prefix, run) => usingManagedScratchScope(prefix, appTempRoot, run)},
                        beforePublish: async () => {
                            await writeFile(targets[0]!, 'old-1');
                            await writeFile(targets[1]!, 'old-2');
                        },
                    }),
                ).rejects.toThrow('EACCES');
            } finally {
                mocks.promoteStagedFiles.mockReset();
                mocks.commitStagedFilePublications.mockReset();
                mocks.createStagedFilePublicationLedger.mockImplementation(() => ({promotedFiles: []}));
            }

            await expect(readFile(targets[0]!, 'utf8')).resolves.toBe('old-1');
            await expect(readFile(targets[1]!, 'utf8')).resolves.toBe('old-2');
            expect(listStagedNames(tempDir)).toEqual([]);
            await expect(readdir(appTempRoot)).resolves.toEqual([]);
            expect((await readdir(tempDir)).sort()).toEqual(['app-temp', 'book-part-001.tif', 'book-part-002.tif']);
        },
    );

    it('exports multi-page DjVu PNGs and TIFFs in bounded broker-sized parallel waves with deterministic page ordering', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-parallel-export-test-'));
        const {JobBroker, resolveMainJobBrokerCapacity} = await import('@electron/resources/jobBroker');
        const {exportDjvuAsMultiPageTiff, exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        mocks.getPageCount.mockResolvedValue(4);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 4}, () => ({
                    width: 1_000,
                    height: 1_000,
                    dpi: 300,
                })),
            };
        });

        let activeRenders = 0;
        let peakRenders = 0;
        let allowReverseFinish = true;
        const pageGates = new Map<number, PromiseWithResolvers<void>>();
        mocks.convertPage.mockImplementation(async (_source: string, ppmPath: string, page: number) => {
            activeRenders += 1;
            peakRenders = Math.max(peakRenders, activeRenders);
            try {
                // On parallel runs, hold odd pages until their even wave-mate finishes first,
                // proving concurrent execution and deterministic output ordering without timers.
                if (allowReverseFinish && page % 2 === 1) {
                    const gate = Promise.withResolvers<void>();
                    pageGates.set(page, gate);
                    await gate.promise;
                }
                await writeFile(ppmPath, `ppm-${page}`);
                if (allowReverseFinish && page % 2 === 0) {
                    pageGates.get(page - 1)?.resolve();
                }
                return {
                    success: true,
                    outputPath: ppmPath,
                    fileSize: 16,
                };
            } finally {
                activeRenders -= 1;
            }
        });
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            const pngPath = `${ppmPath}.png`;
            await writeFile(pngPath, await readFile(ppmPath));
            return pngPath;
        });

        // Multi-core broker runs pages in parallel (capped to the shared 2-worker DjVu pool) and preserves exact page order.
        const pngOutputs = await exportDjvuPagesAsPng('/books/parallel.djvu', join(tempDir, 'doc.png'), {
            scratch: {using: async (_prefix, run) => run(tempDir)},
        });
        expect(peakRenders).toBe(2);
        expect(pngOutputs).toEqual([
            join(tempDir, 'doc-page-001.png'),
            join(tempDir, 'doc-page-002.png'),
            join(tempDir, 'doc-page-003.png'),
            join(tempDir, 'doc-page-004.png'),
        ]);

        // Multi-page TIFF also renders pages in parallel and passes them to the combiner in exact page order.
        let tiffCombinedPaths: string[] = [];
        mocks.combineTiff.mockImplementation(async (options: {inputPaths: string[]}) => {
            tiffCombinedPaths = [...options.inputPaths];
            return {
                outputPath: '',
                bytesWritten: 4,
                pageCount: options.inputPaths.length,
                wasmLinearMemoryBytes: 0,
            };
        });
        peakRenders = 0;
        pageGates.clear();
        await exportDjvuAsMultiPageTiff('/books/parallel.djvu', join(tempDir, 'doc.tiff'), {
            scratch: {using: async (_prefix, run) => run(tempDir)},
        });
        expect(peakRenders).toBe(2);
        expect(tiffCombinedPaths.map((path) => path.slice(path.lastIndexOf('page-')))).toEqual([
            'page-1.ppm',
            'page-2.ppm',
            'page-3.ppm',
            'page-4.ppm',
        ]);

        // Constrained 2-core / 4 GiB broker capacity bounds concurrency strictly to 1.
        const gib = 1024 ** 3;
        mocks.broker = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * gib,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
        );
        allowReverseFinish = false;
        peakRenders = 0;
        await exportDjvuPagesAsPng('/books/low.djvu', join(tempDir, 'low.png'), {
            scratch: {using: async (_prefix, run) => run(tempDir)},
        });
        expect(peakRenders).toBe(1);
    });

    it('aborts in-flight sibling DjVu renders and cleans up scratch when canceled mid-wave', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-parallel-abort-test-'));
        const {exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        mocks.getPageCount.mockResolvedValue(3);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({length: 3}, () => ({
                    width: 1_000,
                    height: 1_000,
                    dpi: 300,
                })),
            };
        });

        const startedPages: number[] = [];
        const abortedPages: number[] = [];
        const controller = new AbortController();
        mocks.convertPage.mockImplementation(
            async (_source: string, _ppmPath: string, page: number, _jobId: string, options?: {signal?: AbortSignal}) => {
                startedPages.push(page);
                return await new Promise((_resolve, reject) => {
                    const onAbort = () => {
                        abortedPages.push(page);
                        reject(new DOMException('Aborted', 'AbortError'));
                    };
                    if (options?.signal?.aborted) {
                        onAbort();
                        return;
                    }
                    options?.signal?.addEventListener('abort', onAbort, {once: true});
                    if (startedPages.length === 2) {
                        queueMicrotask(() => controller.abort());
                    }
                });
            },
        );

        await expect(
            exportDjvuPagesAsPng('/books/abort.djvu', join(tempDir, 'abort.png'), {
                signal: controller.signal,
                scratch: {using: async (_prefix, run) => run(tempDir)},
            }),
        ).rejects.toMatchObject({name: 'AbortError'});

        expect(startedPages.sort()).toEqual([1, 2]);
        expect(abortedPages.sort()).toEqual([1, 2]);
        expect((await readdir(tempDir)).filter((name) => name.endsWith('.ppm'))).toEqual([]);
        expect(mocks.promoteStagedFiles).not.toHaveBeenCalled();
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('forwards sized brokerRun with nativeProcesses: 0 without double admission for PNG and TIFF page renders', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-k7-broker-run-test-'));
        const {estimateDjvuRenderResidentBytes} = await import('@contracts/djvuEngine');
        const {exportDjvuAsMultiPageTiff, exportDjvuPagesAsPng} = await import('@electron/features/image-export/main/djvuImageExport');

        mocks.getPageCount.mockResolvedValue(1);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: [{width: 6_000, height: 6_000, dpi: 300}],
            };
        });
        const expectedResidentBytes = estimateDjvuRenderResidentBytes(6_000 * 6_000);
        const capturedCharges: Array<{estimatedResidentBytes: number; nativeProcesses: number}> = [];
        mocks.convertPage.mockImplementation(
            async (
                _source: string,
                ppmPath: string,
                _page: number,
                _jobId: string,
                options?: {brokerRun?: {lease: {resources: {estimatedResidentBytes: number; nativeProcesses: number}}}},
            ) => {
                expect(options?.brokerRun).toBeDefined();
                capturedCharges.push({
                    estimatedResidentBytes: options!.brokerRun!.lease.resources.estimatedResidentBytes,
                    nativeProcesses: options!.brokerRun!.lease.resources.nativeProcesses,
                });
                await writeFile(ppmPath, 'ppm');
                return {success: true, outputPath: ppmPath, fileSize: 3};
            },
        );
        mocks.convertPpmToImage.mockImplementation(async (ppmPath: string) => {
            const pngPath = `${ppmPath}.png`;
            await writeFile(pngPath, 'png');
            return pngPath;
        });
        mocks.combineTiff.mockResolvedValue({outputPath: '', bytesWritten: 4, pageCount: 1, wasmLinearMemoryBytes: 0});

        await exportDjvuPagesAsPng('/books/sized.djvu', join(tempDir, 'page.png'), {
            scratch: {using: async (_prefix, run) => run(tempDir)},
        });
        await exportDjvuAsMultiPageTiff('/books/sized.djvu', join(tempDir, 'book.tiff'), {
            scratch: {using: async (_prefix, run) => run(tempDir)},
        });

        expect(capturedCharges).toEqual([
            {estimatedResidentBytes: expectedResidentBytes, nativeProcesses: 0},
            {estimatedResidentBytes: expectedResidentBytes, nativeProcesses: 0},
        ]);
    });
});

describe('DjVu size estimates', () => {
    let estimateDir = '';
    let pathCounter = 0;
    const freshDjvuPath = () => `/books/estimate-${pathCounter++}.djvu`;
    const keptScratchDirs = async () => (await readdir(estimateDir)).filter((entry) => entry.startsWith('djvu-export-'));
    const writeSample = async (outputPath: string) => {
        await writeFile(outputPath, 'ppm');
        return {success: true};
    };

    beforeEach(async () => {
        estimateDir = await mkdtemp(join(tmpdir(), 'djvu-estimate-test-'));
        mocks.appTempDir = estimateDir;
        mocks.estimateTask.mockImplementation(async () => new Uint8Array(1000));
        mocks.convertPage.mockImplementation(async (_source: string, outputPath: string) => writeSample(outputPath));
    });

    afterEach(async () =>
        rm(estimateDir, {
            recursive: true,
            force: true,
        }),
    );

    it('keeps the other presets when one preset termination is unproven and retains only its scratch', async () => {
        mocks.convertPage.mockImplementation(async (_source: string, outputPath: string) => {
            if (outputPath.endsWith('sample-s2.ppm')) {
                return {
                    success: false,
                    cause: markUnprovenNativeTermination(new Error('tool tree outlived kill'), 'process group alive'),
                };
            }
            return writeSample(outputPath);
        });
        const {estimateSizes} = await import('@electron/features/djvu/main/estimateSizes');

        const estimates = await estimateSizes(freshDjvuPath(), 10);

        expect(estimates.map((estimate) => estimate.subsample)).toEqual([1, 2, 4]);
        expect(estimates[0]?.estimatedBytes).toBeGreaterThan(0);
        expect(estimates[1]?.estimatedBytes).toBe(0);
        expect(estimates[2]?.estimatedBytes).toBeGreaterThan(0);
        expect(await keptScratchDirs()).toHaveLength(1);
    });

    it('reports a user cancel as an abort even when the termination it caused is unproven', async () => {
        const controller = new AbortController();
        mocks.convertPage.mockImplementation(async () => {
            controller.abort();
            return {
                success: false,
                cause: markUnprovenNativeTermination(new Error('tool tree outlived kill'), 'process group alive'),
            };
        });
        const {estimateSizes} = await import('@electron/features/djvu/main/estimateSizes');

        await expect(estimateSizes(freshDjvuPath(), 10, {signal: controller.signal})).rejects.toMatchObject({name: 'AbortError'});
        expect(await keptScratchDirs()).toHaveLength(1);
    });

    it('queues estimate tasks on mainJobBroker and retains leases without termination proof', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        mocks.broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * 1024 ** 3,
            nativeProcesses: 1,
            ioWeight: 8,
        });
        const originalRun = mocks.broker.run.bind(mocks.broker);
        const queued = Promise.withResolvers<void>();
        vi.spyOn(mocks.broker, 'run').mockImplementation((request, work) => {
            if (request.kind === 'djvu-estimate') {
                queued.resolve();
            }
            return originalRun(request, work);
        });
        const blockerGate = Promise.withResolvers<void>();
        const blockerDone = originalRun(
            {
                ownerId: 'blocker',
                kind: 'native-command',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 64 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            },
            () => blockerGate.promise,
        );

        const {estimateSizes} = await import('@electron/features/djvu/main/estimateSizes');
        const estimatesPromise = estimateSizes(freshDjvuPath(), 10);
        try {
            await queued.promise;
            await new Promise<void>((resolve) => queueMicrotask(resolve));
            expect(mocks.estimateTask).not.toHaveBeenCalled();

            blockerGate.resolve();
            await blockerDone;

            const estimates = await estimatesPromise;
            expect(estimates.map((estimate) => estimate.subsample)).toEqual([1, 2, 4]);
            expect(mocks.estimateTask).toHaveBeenCalledTimes(3);
            expect(mocks.estimateTask).toHaveBeenCalledWith(
                [expect.any(String)],
                expect.any(Number),
                undefined,
                expect.objectContaining({
                    combineThreads: 1,
                }),
            );
            expect(mocks.broker.getSnapshot().active).toBe(0);
        } finally {
            blockerGate.resolve();
            await blockerDone.catch(() => undefined);
            await estimatesPromise.catch(() => undefined);
        }

        mocks.broker = new JobBroker(LEASE_CAPACITY);
        mocks.estimateTask.mockReset();
        let callIndex = 0;
        mocks.estimateTask.mockImplementation(
            async (
                _paths: string[],
                _dpi: number,
                _onPageProcessed?: unknown,
                options?: {
                    brokerRun?: {
                        broker: {isActive: (lease: {token: string}) => boolean};
                        lease: {token: string};
                        onTerminationProof?: (proof: Promise<boolean>) => void;
                    };
                },
            ) => {
                callIndex += 1;
                expect(options?.brokerRun).toBeDefined();
                expect(options?.brokerRun?.broker.isActive(options.brokerRun.lease)).toBe(true);
                if (callIndex === 2) {
                    options?.brokerRun?.onTerminationProof?.(Promise.resolve(false));
                    throw markUnprovenNativeTermination(new Error('estimate hung'), 'child alive');
                }
                return new Uint8Array(1000);
            },
        );

        const secondEstimates = await estimateSizes(freshDjvuPath(), 10);
        expect(secondEstimates[1]?.estimatedBytes).toBe(0);
        expect(mocks.broker.getSnapshot()).toMatchObject({
            active: 1,
            used: {nativeProcesses: 1},
        });
    });
});
