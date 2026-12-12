import type * as TViMockOriginalModule from '@electron/resources/jobBroker';
import type * as TImageExportModule from '@electron/features/image-export/main/export';
import type * as FsPromises from 'fs/promises';

import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { listStagedNames } from '@tests/unit/electron/helpers/crashedExportRestart';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    getPageCount: vi.fn(),
    getPageSizeWindows: vi.fn(),
    convertPage: vi.fn(),
    convertPpmToImage: vi.fn(),
    combineTiff: vi.fn(),
    // A real broker per test, so a lease kept for an unproven child stays in its test.
    broker: null as InstanceType<typeof TViMockOriginalModule.JobBroker> | null,
    promoteStagedFiles: vi.fn(),
    createStagedFilePublicationLedger: vi.fn<(scratchPath?: string | null) => { promotedFiles: unknown[] }>(() => ({ promotedFiles: [] })),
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
vi.mock('@electron/features/djvu/main/buildOptimizedPdf', () => ({ buildOptimizedPdf: mocks.estimateTask }));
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
vi.mock('@electron/utils/appTempDir', () => ({ getAppTempDir: () => mocks.appTempDir }));
vi.mock('@electron/features/image-export/main/export', async () => ({
    validateImageExportPath: (await vi.importActual<typeof TImageExportModule>('@electron/features/image-export/main/export'))
        .validateImageExportPath,
    convertRenderedPpmToImage: mocks.convertPpmToImage,
    promoteStagedFiles: mocks.promoteStagedFiles,
    createStagedFilePublicationLedger: mocks.createStagedFilePublicationLedger,
    commitStagedFilePublications: mocks.commitStagedFilePublications,
    rollbackStagedFilePublications: mocks.rollbackStagedFilePublications,
}));
vi.mock('@electron/native-tools/pdfImageCombineHostClient', () => ({
    runPdfImageCombineHostTiffInWorker: mocks.combineTiff,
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
        const { JobBroker } = await import('@electron/resources/jobBroker');
        mocks.broker = new JobBroker(LEASE_CAPACITY);
        mocks.beforeAppend = null;
        mocks.promoteStagedFiles.mockImplementation(
            async (
                files: Array<{
                    targetPath: string;
                    suffix: string;
                }>,
            ) => {
                const { buildOutputPathWithSuffix } = await import('@electron/utils/boundedPathComponent');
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
        const { exportDjvuPagesAsPng } = await import('@electron/features/image-export/main/djvuImageExport');

        const blockingLease = await mocks.broker!.acquire({
            ownerId: 'saturate-broker',
            kind: 'blocking-test-lease',
            priority: 'user',
            memoryAdmissionTimeoutMs: null,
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
        const { exportDjvuAsMultiPageTiff } = await import('@electron/features/image-export/main/djvuImageExport');
        await expect(exportDjvuAsMultiPageTiff('/books/source.djvu', chosen)).rejects.toThrow('Choose a file name ending in .tif, .tiff');
        expect(await readFile(chosen, 'utf8')).toBe('chosen original');
        expect(await readFile(unchosen, 'utf8')).toBe('unchosen original');
    });

    it('does not promote an early PNG page when a later render fails', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-png-transaction-test-'));
        mocks.getPageCount.mockResolvedValue(2);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({ length: 2 }, () => ({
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
        const { exportDjvuPagesAsPng } = await import('@electron/features/image-export/main/djvuImageExport');

        await expect(
            exportDjvuPagesAsPng('/books/failure.djvu', join(tempDir, 'page.png'), {
                scratch: { using: async (_prefix, run) => run(tempDir) },
            }),
        ).rejects.toThrow('second page failed');

        expect(mocks.promoteStagedFiles).not.toHaveBeenCalled();
    });

    it('preserves a derived page collision even when each publication batch holds one page', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-single-batch-collision-'));
        mocks.getPageCount.mockResolvedValue(2);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({ length: 2 }, () => ({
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
        const { exportDjvuPagesAsPng } = await import('@electron/features/image-export/main/djvuImageExport');
        try {
            const paths = await exportDjvuPagesAsPng('/books/book.djvu', join(tempDir, 'book.png'), {
                scratch: { using: async (_prefix, run) => run(tempDir) },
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
            mocks.createStagedFilePublicationLedger.mockImplementation(() => ({ promotedFiles: [] }));
        }
    });

    // A read-only record is refused by the filesystem, except on Windows or as root.
    it('exports multi-page DjVu PNGs and TIFFs in bounded broker-sized parallel waves with deterministic page ordering', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-parallel-export-test-'));
        const { JobBroker, resolveMainJobBrokerCapacity } = await import('@electron/resources/jobBroker');
        const { exportDjvuAsMultiPageTiff, exportDjvuPagesAsPng } = await import('@electron/features/image-export/main/djvuImageExport');

        mocks.getPageCount.mockResolvedValue(4);
        mocks.getPageSizeWindows.mockImplementation(async function* () {
            yield {
                firstPage: 1,
                sizes: Array.from({ length: 4 }, () => ({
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
            scratch: { using: async (_prefix, run) => run(tempDir) },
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
        mocks.combineTiff.mockImplementation(async (options: { inputPaths: string[] }) => {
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
            scratch: { using: async (_prefix, run) => run(tempDir) },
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
            scratch: { using: async (_prefix, run) => run(tempDir) },
        });
        expect(peakRenders).toBe(1);
    });
});
