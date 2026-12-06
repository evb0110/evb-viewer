import type {IDjvuPageStructure} from '@djvu-core/djvuLibreTypes';
import {mkdir, mkdtemp, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {dirname, join} from 'node:path';
import {tmpdir} from 'node:os';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {mainJobBroker, MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES} from '@electron/resources/jobBroker';

const mocks = vi.hoisted(() => ({
    runDjvuEngine: vi.fn(),
    renderDjvuPageToImage: vi.fn(),
    runPdfImageCombineHostInWorker: vi.fn(),
    runPdfImageCombineHostProbeNetpbmInWorker: vi.fn(),
    tryResolvePdfImageCombineHostWasmPath: vi.fn(),
    createDjvuDiskQuotaMonitorCalls: [] as Array<{paths: readonly string[]; fileSystemPath: string}>,
}));

vi.mock('electron', () => ({
    app: {
        getPath: () => tmpdir(),
        isPackaged: false,
    },
}));
vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({runDjvuEngine: mocks.runDjvuEngine}));
vi.mock('@electron/features/djvu/main/ddjvuConversion', () => ({
    renderDjvuPageToImage: mocks.renderDjvuPageToImage,
    withDjvuNativeResourceLease: (options: {
        jobId: string;
        kind: 'metadata' | 'structure';
        signal?: AbortSignal;
        task: (onTerminationProof: (proof: Promise<boolean>) => void) => Promise<unknown>;
    }) =>
        mainJobBroker.run(
            {
                ownerId: options.jobId,
                kind: `djvu-${options.kind}`,
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 64 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
                ...(options.signal ? {signal: options.signal} : {}),
            },
            ({onTerminationProof}) => options.task(onTerminationProof),
        ),
}));
vi.mock('@electron/features/djvu/main/djvuArtifactManifest', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/features/djvu/main/djvuArtifactManifest')>();
    return {
        ...actual,
        createDjvuDiskQuotaMonitor: async (options: Parameters<typeof actual.createDjvuDiskQuotaMonitor>[0]) => {
            mocks.createDjvuDiskQuotaMonitorCalls.push({
                paths: [...options.paths],
                fileSystemPath: options.fileSystemPath,
            });
            return actual.createDjvuDiskQuotaMonitor(options);
        },
    };
});
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        runPdfImageCombineHostInWorker: mocks.runPdfImageCombineHostInWorker,
        runPdfImageCombineHostProbeNetpbmInWorker: mocks.runPdfImageCombineHostProbeNetpbmInWorker,
        tryResolvePdfImageCombineHostWasmPath: mocks.tryResolvePdfImageCombineHostWasmPath,
    };
});
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

const {buildCompactDjvuAwarePdfFromDjvu} = await import('@electron/features/djvu/main/buildCompactDjvuAwarePdfFromDjvu');

interface ITestDumpPage {
    pageNumber: number;
    pageBytes?: number;
    maskBytes?: number | null;
    background?: boolean;
    foreground?: boolean;
}

describe('buildCompactDjvuAwarePdfFromDjvu', () => {
    let tempDir: string;
    let detailedBackgroundPages: Set<number>;
    let coloredForegroundPages: Set<number>;
    let denseMaskPages: Set<number>;

    beforeEach(async () => {
        vi.clearAllMocks();
        detailedBackgroundPages = new Set();
        coloredForegroundPages = new Set();
        denseMaskPages = new Set();
        tempDir = await mkdtemp(join(tmpdir(), 'compact-djvu-export-test-'));
        await writeFile(join(tempDir, 'input.djvu'), 'fixture');
        setDjvuDump(
            Array.from({length: 44}, (_value, index) => ({
                pageNumber: index + 1,
                pageBytes: 32_705,
                maskBytes: 512,
                background: true,
            })),
        );
        mocks.createDjvuDiskQuotaMonitorCalls.length = 0;
        mocks.tryResolvePdfImageCombineHostWasmPath.mockReturnValue('/wasm/evb-pdf-image-combine-host.wasm');
        mocks.runPdfImageCombineHostProbeNetpbmInWorker.mockRejectedValue(new Error('use JS probe fallback in unit test'));
        mocks.runPdfImageCombineHostInWorker.mockImplementation(
            async (options: {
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
                options.onProgress?.({
                    type: 'progress',
                    processed: 1,
                    total: 1,
                    percent: 100,
                    elapsedMs: 1,
                    estimatedRemainingMs: 0,
                });
                await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
                return {
                    outputPath: options.outputPath,
                    bytesWritten: 15,
                    pageCount: 1,
                    workerCount: 1,
                    wasmLinearMemoryBytes: 0,
                };
            },
        );
        mocks.renderDjvuPageToImage.mockImplementation(
            async (
                _inputPath: string,
                outputPath: string,
                pageNumber: number,
                _jobId: string,
                options: {
                    mode?: string;
                    format?: string;
                } = {},
            ) => {
                await mkdir(dirname(outputPath), {recursive: true});
                if (options.mode === 'foreground') {
                    await writeFile(
                        outputPath,
                        coloredForegroundPages.has(pageNumber) ? coloredForegroundProbe() : monochromeForegroundProbe(),
                    );
                } else if (options.mode === 'background') {
                    await writeFile(
                        outputPath,
                        detailedBackgroundPages.has(pageNumber) ? detailedBackgroundProbe() : ppm(2, 2, [248, 248, 248]),
                    );
                } else if (options.mode === 'mask') {
                    await writeFile(outputPath, denseMaskPages.has(pageNumber) ? pbm(20, 20, (x) => x < 16) : pbm(20, 20));
                } else {
                    await writeFile(outputPath, ppm(5, 5, [220, 221, 222]));
                }
                return {
                    success: true,
                    outputPath,
                    fileSize: 12,
                };
            },
        );
    });

    afterEach(async () => {
        mainJobBroker.reconfigureCapacity(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES);
        vi.restoreAllMocks();
        vi.unstubAllEnvs();
        await rm(tempDir, {
            recursive: true,
            force: true,
        });
    });

    it('keeps checkpoint rasters that another export of the same pages still needs', async () => {
        // Room for two exports at once, as a desktop with spare cores has.
        mainJobBroker.reconfigureCapacity({
            cpuTokens: 8,
            estimatedResidentBytes: 8 * 1024 * 1024 * 1024,
            nativeProcesses: 8,
            ioWeight: 16,
        });
        const firstHeld = Promise.withResolvers<undefined>();
        const releaseFirst = Promise.withResolvers<undefined>();
        const firstDone = Promise.withResolvers<undefined>();
        const missing: string[] = [];
        let combines = 0;
        mocks.runPdfImageCombineHostInWorker.mockImplementation(async (options: {compactManifestPath?: string; outputPath: string}) => {
            combines += 1;
            if (combines === 1) {
                firstHeld.resolve(undefined);
                await releaseFirst.promise;
            } else {
                await firstDone.promise;
            }
            const manifest = await readFile(options.compactManifestPath!, 'utf8');
            for (const line of manifest.trim().split('\n').slice(1)) {
                const raster = line.split('\t').at(-1)!;
                if (!(await stat(raster).catch(() => null))) {
                    missing.push(raster);
                }
            }
            await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
            return {
                outputPath: options.outputPath,
                bytesWritten: 15,
                pageCount: 2,
                workerCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });
        const acquire = vi.spyOn(mainJobBroker, 'acquire');
        const convert = async (name: string) => {
            const exportDir = join(tempDir, name);
            await mkdir(exportDir, {recursive: true});
            return buildCompactDjvuAwarePdfFromDjvu({
                jobId: `job-${name}`,
                djvuPath: join(tempDir, 'input.djvu'),
                outputPath: join(exportDir, 'output.pdf'),
                tempDir: exportDir,
                pageCount: 44,
                sourceDpi: 300,
                pageSizes: pageSizes(44),
                pages: [1, 2],
            });
        };

        const first = convert('first');
        await firstHeld.promise;
        // The second export reuses the first one's checkpointed pages and
        // then waits to assemble them.
        const second = convert('second');
        await vi.waitFor(() => expect(acquire.mock.calls.filter(([request]) => request.kind === 'djvu-compact-combine')).toHaveLength(2));
        releaseFirst.resolve(undefined);
        await expect(first).resolves.toMatchObject({success: true});
        firstDone.resolve(undefined);

        await expect(second).resolves.toMatchObject({success: true});
        expect(missing).toEqual([]);
    });

    it('uses bitonal mask output for native masks over a flat background', async () => {
        const progress = vi.fn();
        const acquireSpy = vi.spyOn(mainJobBroker, 'acquire');

        const result = await buildCompactDjvuAwarePdfFromDjvu({
            jobId: 'job-flat',
            djvuPath: join(tempDir, 'input.djvu'),
            outputPath: join(tempDir, 'output.pdf'),
            tempDir,
            pageCount: 44,
            sourceDpi: 300,
            pageSizes: pageSizes(44),
            pages: [1, 44],
            onProgress: progress,
        });

        expect(result.success).toBe(true);
        const manifest = await readCompactManifest(tempDir);
        const lines = manifest.split('\n');
        expect(lines[0]).toMatch(/^mask\t288\.0000\t384\.0000\t/u);
        expect(lines[0]).toContain('-mask.pbm');
        expect(lines[1]).toMatch(/^mask\t288\.0000\t384\.0000\t/u);
        expect(renderModesForPage(1)).toEqual(['mask', 'background']);
        expect(renderModesForPage(44)).toEqual(['mask', 'background']);
        expect(progress).toHaveBeenCalled();
        expect(acquireSpy.mock.calls.map(([request]) => request.kind)).toEqual([
            'djvu-structure',
            'djvu-compact-page',
            'djvu-compact-page',
            'djvu-compact-combine',
        ]);
    });

    it('sizes each page of an indirect document by its own resolution', async () => {
        // An indirect document's index carries no page structure; each page's
        // size and resolution come with its metrics.
        setDjvuDump([]);
        const result = await buildCompactDjvuAwarePdfFromDjvu({
            jobId: 'job-indirect-dpi',
            djvuPath: join(tempDir, 'input.djvu'),
            outputPath: join(tempDir, 'output.pdf'),
            tempDir,
            pageCount: 2,
            sourceDpi: 72,
            pageSizes: [
                {
                    width: 640,
                    height: 480,
                    dpi: 72,
                },
                {
                    width: 512,
                    height: 512,
                    dpi: 300,
                },
            ],
            pages: [1, 2],
        });

        expect(result.success).toBe(true);
        const lines = (await readCompactManifest(tempDir)).split('\n');
        expect(lines[0]).toMatch(/^photo-jpeg\t640\.0000\t480\.0000\t/u);
        expect(lines[1]).toMatch(/^photo-jpeg\t122\.8800\t122\.8800\t/u);
    });

    it('preserves a typed native output-cap failure from the compact combiner', async () => {
        setDjvuDump([
            {
                pageNumber: 1,
                pageBytes: 32_705,
                maskBytes: 512,
                background: true,
            },
        ]);
        const {PdfImageCombineHostNativeError} = await import('@node-runtime/pdfImageCombineHostWasmRunner');
        mocks.runPdfImageCombineHostInWorker.mockRejectedValueOnce(
            new PdfImageCombineHostNativeError('too-large', 'Image-combine output exceeded the shared cap'),
        );

        await expect(
            buildCompactDjvuAwarePdfFromDjvu({
                jobId: 'job-native-output-cap',
                djvuPath: join(tempDir, 'input.djvu'),
                outputPath: join(tempDir, 'native-output-cap.pdf'),
                tempDir,
                pageCount: 1,
                sourceDpi: 300,
                pageSizes: pageSizes(1),
                pages: [1],
            }),
        ).rejects.toMatchObject({
            code: 'too-large',
            message: 'Image-combine output exceeded the shared cap',
            name: 'SerializableError',
        });
    });

    it('uses layered JPEG output at the native background subsample', async () => {
        detailedBackgroundPages.add(44);

        await buildCompactDjvuAwarePdfFromDjvu({
            jobId: 'job-layered',
            djvuPath: join(tempDir, 'input.djvu'),
            outputPath: join(tempDir, 'layered.pdf'),
            tempDir,
            pageCount: 44,
            sourceDpi: 300,
            pageSizes: pageSizes(44),
            pages: [44],
        });

        const manifest = await readCompactManifest(tempDir);
        expect(manifest).toMatch(/^layered-jpeg\t288\.0000\t384\.0000\t80\t/u);
        expect(manifest).toContain('-background.ppm\t');
        expect(manifest).toContain('-mask.pbm');
        expect(renderModesForPage(44)).toEqual(['mask', 'background']);
        expect(renderOptionsForPage(44)[1]).toEqual(
            expect.objectContaining({
                mode: 'background',
                subsample: 3,
            }),
        );
    });

    it('preserves a real colored foreground as a full-color image instead of averaging it', async () => {
        setDjvuDump([
            {
                pageNumber: 3,
                pageBytes: 65_000,
                maskBytes: 512,
                background: true,
                foreground: true,
            },
        ]);
        detailedBackgroundPages.add(3);
        coloredForegroundPages.add(3);

        const result = await buildCompactDjvuAwarePdfFromDjvu({
            jobId: 'job-color',
            djvuPath: join(tempDir, 'input.djvu'),
            outputPath: join(tempDir, 'colored.pdf'),
            tempDir,
            pageCount: 3,
            sourceDpi: 300,
            pageSizes: pageSizes(3),
            pages: [3],
        });

        const manifest = await readCompactManifest(tempDir);
        expect(manifest).toMatch(/^photo-jpeg\t288\.0000\t384\.0000\t85\t300\t/u);
        expect(manifest).toContain('-photo.ppm');
        expect(manifest).not.toContain('-foreground.ppm');
        expect(result.pageSpecs?.[0]).toMatchObject({
            kind: 'photo',
            jpegQuality: 85,
            effectivePpi: 300,
        });
        expect(renderModesForPage(3)).toEqual(['mask', 'foreground', 'full']);
    });

    it('fails explicitly when native layer inspection fails instead of flattening every page', async () => {
        mocks.runDjvuEngine.mockRejectedValueOnce(new Error('djvulibre engine unavailable'));

        await expect(
            buildCompactDjvuAwarePdfFromDjvu({
                jobId: 'job-dump-failed',
                djvuPath: join(tempDir, 'input.djvu'),
                outputPath: join(tempDir, 'failed.pdf'),
                tempDir,
                pageCount: 2,
                sourceDpi: 300,
                pageSizes: pageSizes(2),
            }),
        ).rejects.toThrow('compact export stopped without flattening');
        expect(mocks.renderDjvuPageToImage).not.toHaveBeenCalled();
    });
});

function setDjvuDump(pages: ITestDumpPage[]) {
    mocks.runDjvuEngine.mockImplementation(async (request: {type: string; pageNumbers?: readonly number[]}) => {
        if (request.type === 'getPageStructures') {
            return pages.map((page): IDjvuPageStructure => ({
                pageNumber: page.pageNumber,
                pageBytes: page.pageBytes ?? 32_705,
                info: {
                    width: 1200,
                    height: 1600,
                    dpi: 300,
                },
                rotation: 0,
                hasMask: page.maskBytes !== null,
                maskBytes: page.maskBytes === null ? null : (page.maskBytes ?? 512),
                background: page.background
                    ? {
                          present: true,
                          kind: 'BG44',
                          bytes: 8674,
                          width: 400,
                          height: 533,
                      }
                    : null,
                foreground: page.foreground
                    ? {
                          present: true,
                          kind: 'FG44',
                          bytes: 420,
                          width: 100,
                          height: 133,
                      }
                    : null,
            }));
        }
        throw new Error(`Unexpected DjVu engine request in compactDjvuPdfExport test: ${request.type}`);
    });
}

async function readCompactManifest(tempDir: string) {
    const lines = (await readFile(join(tempDir, 'compact-manifest.jsonl'), 'utf8')).trim().split('\n');
    return lines.slice(1).join('\n');
}

function renderModesForPage(pageNumber: number) {
    return mocks.renderDjvuPageToImage.mock.calls
        .filter((call) => call[2] === pageNumber)
        .map((call) => (call[4] as {mode?: string}).mode ?? 'full');
}

function renderOptionsForPage(pageNumber: number) {
    return mocks.renderDjvuPageToImage.mock.calls
        .filter((call) => call[2] === pageNumber)
        .map((call) => call[4] as Record<string, unknown>);
}

function pageSizes(count: number) {
    return Array.from({length: count}, () => ({
        width: 1200,
        height: 1600,
        dpi: 300,
    }));
}

function monochromeForegroundProbe() {
    const width = 20;
    const height = 20;
    const pixels = Array.from({length: width * height}, (_value, index) => (index % 97 === 0 ? [0, 0, 0] : [255, 255, 255])).flat();
    return Buffer.from(`P6\n${width} ${height}\n255\n${String.fromCharCode(...pixels)}`, 'binary');
}

function coloredForegroundProbe() {
    const width = 20;
    const height = 20;
    const pixels = Array.from({length: width * height}, (_value, index) => (index % 10 === 0 ? [220, 20, 20] : [255, 255, 255])).flat();
    return Buffer.from(`P6\n${width} ${height}\n255\n${String.fromCharCode(...pixels)}`, 'binary');
}

function ppm(width: number, height: number, pixel: [number, number, number]) {
    const pixels = Buffer.alloc(width * height * 3);
    for (let offset = 0; offset < pixels.length; offset += 3) {
        pixels[offset] = pixel[0];
        pixels[offset + 1] = pixel[1];
        pixels[offset + 2] = pixel[2];
    }
    return Buffer.concat([Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii'), pixels]);
}

function detailedBackgroundProbe() {
    return Buffer.concat([Buffer.from('P6\n2 2\n255\n', 'ascii'), Buffer.from([40, 40, 40, 250, 250, 250, 120, 120, 120, 220, 210, 190])]);
}

function pbm(width: number, height: number, isBlack: (x: number, y: number) => boolean = (x, y) => x === 0 && y === 0) {
    const rowStride = Math.ceil(width / 8);
    const pixels = Buffer.alloc(rowStride * height);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            if (isBlack(x, y)) {
                pixels[y * rowStride + Math.floor(x / 8)]! |= 0x80 >> (x % 8);
            }
        }
    }
    return Buffer.concat([Buffer.from(`P4\n${width} ${height}\n`, 'ascii'), pixels]);
}
