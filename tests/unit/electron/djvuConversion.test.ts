import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    runDjvuEngine: vi.fn(),
    runNativeCommand: vi.fn(),
    runPdfImageCombineHostInWorker: vi.fn(),
    tryResolvePdfImageCombineHostWasmPath: vi.fn(),
    runPageStructureCommand: vi.fn(),
    hostTier: 'high' as 'low' | 'medium' | 'high',
    logicalCpus: 8,
}));

vi.mock('electron', () => ({
    app: {
        getPath: () => tmpdir(),
        isPackaged: false,
    },
}));
vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({ runDjvuEngine: mocks.runDjvuEngine }));
vi.mock('@electron/native-tools/runNativeCommand', () => ({
    runNativeCommand: mocks.runNativeCommand,
}));
vi.mock('@electron/native-tools/pdfImageCombineHostClient', () => ({
    runPdfImageCombineHostInWorker: mocks.runPdfImageCombineHostInWorker,
}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        runPdfImageCombineHostInWorker: mocks.runPdfImageCombineHostInWorker,
        tryResolvePdfImageCombineHostWasmPath: mocks.tryResolvePdfImageCombineHostWasmPath,
    };
});
vi.mock('@electron/features/page-ops/publicNative', () => ({ runPageStructureCommand: mocks.runPageStructureCommand }));
vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({
        tier: mocks.hostTier,
        logicalCpus: mocks.logicalCpus,
        totalRamBytes: 8 * 1024 ** 3,
        safeMode: false,
        detectedTier: mocks.hostTier,
        performanceMode: 'auto',
    }),
}));

const { convertDjvuToPdfFile } = await import('@electron/features/djvu/main/ddjvuConversion');

describe('ddjvuConversion (DjVuLibre WASM + host-I/O Wasm image combine)', () => {
    let tempDir = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        mocks.hostTier = 'high';
        mocks.logicalCpus = 8;
        mocks.tryResolvePdfImageCombineHostWasmPath.mockReturnValue('/wasm/evb-pdf-image-combine-host.wasm');
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-conversion-test-'));
    });

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('converts selected pages via DjVuLibre WASM rasters and native evb-pdf-image-combine', async () => {
        const outputPath = join(tempDir, 'direct.pdf');
        const progressValues: number[] = [];
        let capturedManifest = '';

        mocks.runDjvuEngine.mockImplementation(async (request: { type: string; pageNumber?: number; outputPath?: string }) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 5,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            if (request.type === 'getPageSizes') {
                return [
                    {
                        width: 600,
                        height: 900,
                        dpi: 300,
                    },
                    {
                        width: 1200,
                        height: 1600,
                        dpi: 150,
                    },
                ];
            }
            if (request.type === 'renderPageToFile') {
                await writeFile(request.outputPath!, Buffer.from('P6\n2 2\n255\n0123456789ab', 'binary'));
                return {
                    width: 2,
                    height: 2,
                    present: true,
                };
            }
            throw new Error(`Unexpected request: ${request.type}`);
        });

        mocks.runPdfImageCombineHostInWorker.mockImplementationOnce(
            async (options: {
                compactManifestPath?: string;
                outputPath: string;
                onProgress?: (progress: {
                    type: 'progress';
                    processed: number;
                    total: number;
                    percent: number;
                    elapsedMs: number;
                    estimatedRemainingMs: number | null;
                }) => void;
            }) => {
                capturedManifest = await readFile(options.compactManifestPath!, 'utf8');
                options.onProgress?.({
                    type: 'progress',
                    processed: 2,
                    total: 2,
                    percent: 100,
                    elapsedMs: 1,
                    estimatedRemainingMs: 0,
                });
                await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
                return {
                    outputPath: options.outputPath,
                    bytesWritten: 15,
                    pageCount: 2,
                    workerCount: 1,
                    wasmLinearMemoryBytes: 0,
                };
            },
        );

        const result = await convertDjvuToPdfFile('/tmp/book.djvu', outputPath, 'job-direct', {
            pages: '2,4',
            subsample: 2,
            onProgress: (percent) => progressValues.push(percent),
        });

        expect(result).toMatchObject({
            success: true,
            outputPath,
        });
        expect(result.fileSize).toBeGreaterThan(0);
        const lines = capturedManifest.trim().split('\n');
        expect(lines).toHaveLength(3);
        expect(JSON.parse(lines[0]!)).toMatchObject({ pageCount: 2 });
        expect(lines[1]).toContain('image-jpeg\t144.0000\t216.0000\t92\t');
        expect(lines[2]).toContain('image-jpeg\t576.0000\t768.0000\t92\t');
        expect(progressValues.at(-1)).toBe(94);
    });

    it('uses lossless image manifest entries for Full Quality (subsample 1) and batches large exports to release scratch PPMs', async () => {
        const outputPath = join(tempDir, 'batched-full.pdf');
        const capturedManifests: string[] = [];
        const batchPpmPaths: string[][] = [];

        mocks.runDjvuEngine.mockImplementation(async (request: { type: string; pageNumber?: number; outputPath?: string }) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 26,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            if (request.type === 'getPageSizes') {
                return Array.from({ length: 26 }, () => ({
                    width: 600,
                    height: 900,
                    dpi: 300,
                }));
            }
            if (request.type === 'renderPageToFile') {
                await writeFile(request.outputPath!, Buffer.from('P6\n2 2\n255\n0123456789ab', 'binary'));
                return {
                    width: 2,
                    height: 2,
                    present: true,
                };
            }
            throw new Error(`Unexpected request: ${request.type}`);
        });

        mocks.runPdfImageCombineHostInWorker.mockImplementation(async (options: { compactManifestPath?: string; outputPath: string }) => {
            const manifest = await readFile(options.compactManifestPath!, 'utf8');
            capturedManifests.push(manifest);
            const ppmPaths = manifest
                .trim()
                .split('\n')
                .slice(1)
                .map((line) => line.split('\t').at(-1)!);
            batchPpmPaths.push(ppmPaths);
            if (batchPpmPaths.length === 2) {
                // Batch 1 PPMs must already be unlinked before batch 2 combines.
                const { existsSync } = await import('node:fs');
                expect(batchPpmPaths[0]!.every((ppm) => !existsSync(ppm))).toBe(true);
            }
            await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
            return {
                outputPath: options.outputPath,
                bytesWritten: 15,
                pageCount: ppmPaths.length,
                workerCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });

        mocks.runPageStructureCommand.mockImplementationOnce(async (request: TDesktopPageOpsRequest<'mergePages'>) => {
            expect(request).toEqual({
                kind: 'mergePages',
                inputPath: expect.stringMatching(/direct-chunk-0001\.pdf$/u),
                outputPath,
                sourcePaths: [expect.stringMatching(/direct-chunk-0002\.pdf$/u)],
            });
            await writeFile(request.outputPath, '%PDF-1.4\n%merged\n%%EOF\n', 'utf8');
        });

        const result = await convertDjvuToPdfFile('/tmp/book.djvu', outputPath, 'job-batched', {
            subsample: 1,
        });

        expect(result).toMatchObject({
            success: true,
            outputPath,
        });
        expect(capturedManifests).toHaveLength(2);
        const batch1Lines = capturedManifests[0]!.trim().split('\n');
        const batch2Lines = capturedManifests[1]!.trim().split('\n');
        expect(JSON.parse(batch1Lines[0]!)).toMatchObject({ pageCount: 24 });
        expect(JSON.parse(batch2Lines[0]!)).toMatchObject({ pageCount: 2 });
        expect(batch1Lines[1]).toMatch(/^image\t144\.0000\t216\.0000\t/);
        expect(batch2Lines[1]).toMatch(/^image\t144\.0000\t216\.0000\t/);
        expect(mocks.runPageStructureCommand).toHaveBeenCalledTimes(1);
    });
});
