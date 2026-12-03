import {existsSync} from 'node:fs';
import {appendFile, cp, mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {loadOrBuildCompactDjvuPage, openCompactDjvuCheckpointJob} from '@electron/features/djvu/main/compactDjvuCheckpoint';
import {assertDjvuSourceIdentity} from '@electron/features/djvu/main/djvuArtifactManifest';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    runDjvuEngine: vi.fn(async (_request?: unknown, _options?: unknown): Promise<unknown> => ({
        pageCount: 2,
        sourceDpi: 72,
        isIndirect: true,
        files: [
            {
                id: 'low-dpi.djvu',
                name: 'low-dpi.djvu',
                title: '',
                pageIndex: 0,
                type: 'page',
            },
            {
                id: 'high-dpi.djvu',
                name: 'high-dpi.djvu',
                title: '',
                pageIndex: 1,
                type: 'page',
            },
        ],
    })),
    runPdfImageCombineHostInWorker: vi.fn(),
    tryResolvePdfImageCombineHostWasmPath: vi.fn(),
}));
const runDjvuEngine = mocks.runDjvuEngine;
vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({runDjvuEngine: mocks.runDjvuEngine}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        runPdfImageCombineHostInWorker: mocks.runPdfImageCombineHostInWorker,
        tryResolvePdfImageCombineHostWasmPath: mocks.tryResolvePdfImageCombineHostWasmPath,
    };
});

describe('compact DjVu checkpoints', () => {
    let tempDir = '';
    afterEach(async () =>
        rm(tempDir, {
            recursive: true,
            force: true,
        }),
    );

    it('reuses a verified per-page artifact after reopening the job', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'compact-checkpoint-test-'));
        const sourcePath = join(tempDir, 'source.djvu');
        let maskPath = '';
        await writeFile(sourcePath, 'fixture');
        const build = vi.fn(async () => {
            await mkdir(join(maskPath, '..'), {recursive: true});
            await writeFile(maskPath, 'P4\n1 1\n\0');
            return {
                pageNumber: 1,
                manifestLine: `mask\t72\t72\t${maskPath}`,
                kind: 'bitonal' as const,
                reason: 'test',
                effectivePpi: 300,
            };
        });

        const first = await openCompactDjvuCheckpointJob(sourcePath, [1], 'balanced');
        maskPath = join(first.directory, 'compact-pages', 'mask.pbm');
        const expectedSpec = await loadOrBuildCompactDjvuPage(first, 0, build);
        await first.close();
        const reopened = await openCompactDjvuCheckpointJob(sourcePath, [1], 'balanced');
        const resumedSpec = await loadOrBuildCompactDjvuPage(reopened, 0, build);

        expect(resumedSpec).toEqual(expectedSpec);
        expect(build).toHaveBeenCalledTimes(1);
        expect(reopened.manifest.ranges[0]).toMatchObject({status: 'verified'});
        await reopened.cleanup?.();
    });

    it('resumes an unchanged indirect document and rebuilds once one of its page files changes', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'compact-checkpoint-indirect-test-'));
        await cp(join(process.cwd(), 'tests/fixtures/djvu/sources/indirect'), tempDir, {recursive: true});
        const sourcePath = join(tempDir, 'index.djvu');
        let maskPath = '';
        const build = vi.fn(async () => {
            await mkdir(join(maskPath, '..'), {recursive: true});
            await writeFile(maskPath, 'P4\n1 1\n\0');
            return {
                pageNumber: 2,
                manifestLine: `mask\t72\t72\t${maskPath}`,
                kind: 'bitonal' as const,
                reason: 'test',
                effectivePpi: 300,
            };
        });
        const convertPage = async () => {
            const job = await openCompactDjvuCheckpointJob(sourcePath, [2], 'balanced');
            maskPath = join(job.directory, 'compact-pages', 'mask.pbm');
            await loadOrBuildCompactDjvuPage(job, 0, build);
            return job;
        };

        const first = await convertPage();
        expect(runDjvuEngine).toHaveBeenCalledWith(
            {
                type: 'getDocInfo',
                djvuPath: sourcePath,
            },
            expect.anything(),
        );
        expect(first.sourceIdentity.components.map((component) => component.path)).toEqual([
            join(tempDir, 'low-dpi.djvu'),
            join(tempDir, 'high-dpi.djvu'),
        ]);
        await first.close();
        const resumed = await convertPage();
        expect(build, 'an unchanged document resumes its checkpoint').toHaveBeenCalledTimes(1);
        await resumed.close();

        // Only the page's own file changes; the index stays byte for byte.
        await appendFile(join(tempDir, 'high-dpi.djvu'), '\0');
        await expect(assertDjvuSourceIdentity(sourcePath, resumed.sourceIdentity), 'an export in progress stops').rejects.toThrow(
            /changed/u,
        );
        const changed = await convertPage();
        expect(build, 'the edited page is converted again').toHaveBeenCalledTimes(2);
        expect(changed.directory).not.toBe(resumed.directory);
        await changed.close();
    });

    it('rebuilds a verified page when a referenced layer is tampered without changing size', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'compact-checkpoint-tamper-test-'));
        const sourcePath = join(tempDir, 'source.djvu');
        let maskPath = '';
        await writeFile(sourcePath, 'fixture');
        const build = vi.fn(async () => {
            await mkdir(join(maskPath, '..'), {recursive: true});
            await writeFile(maskPath, 'AAAA');
            return {
                pageNumber: 1,
                manifestLine: `mask\t72\t72\t${maskPath}`,
                kind: 'bitonal' as const,
                reason: 'test',
                effectivePpi: 300,
            };
        });
        const first = await openCompactDjvuCheckpointJob(sourcePath, [1], 'balanced');
        maskPath = join(first.directory, 'compact-pages', 'mask.pbm');
        await loadOrBuildCompactDjvuPage(first, 0, build);
        await first.close();
        await writeFile(maskPath, 'BBBB');

        const reopened = await openCompactDjvuCheckpointJob(sourcePath, [1], 'balanced');
        await loadOrBuildCompactDjvuPage(reopened, 0, build);

        expect(build).toHaveBeenCalledTimes(2);
        await reopened.cleanup?.();
    });

    it('refuses an indirect document whose index names a component outside its folder, and lists thousands', async () => {
        const {getDjvuIndirectComponentPaths} = await import('@electron/features/djvu/main/metadata');
        const index = join(process.cwd(), 'tests', 'fixtures', 'djvu', 'sources', 'indirect', 'index.djvu');
        runDjvuEngine.mockResolvedValueOnce({
            pageCount: 1,
            sourceDpi: 300,
            isIndirect: true,
            files: [
                {
                    id: '../outside.djvu',
                    name: '../outside.djvu',
                    title: '',
                    pageIndex: 0,
                    type: 'page',
                },
            ],
        });
        await expect(getDjvuIndirectComponentPaths(index)).rejects.toThrow('outside its folder');

        runDjvuEngine.mockResolvedValueOnce({
            pageCount: 10_000,
            sourceDpi: 300,
            isIndirect: true,
            files: Array.from({length: 10_000}, (_, page) => {
                const name = `page-${String(page + 1).padStart(5, '0')}.djvu`;
                return {
                    id: name,
                    name,
                    title: '',
                    pageIndex: page,
                    type: 'page',
                };
            }),
        });
        await expect(getDjvuIndirectComponentPaths(index)).resolves.toHaveLength(10_000);
    });

    it('rejects a checkpoint build that points at an artifact outside the job directory', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'compact-checkpoint-path-test-'));
        const sourcePath = join(tempDir, 'source.djvu');
        const outsidePath = join(tempDir, 'outside.pbm');
        await Promise.all([writeFile(sourcePath, 'fixture'), writeFile(outsidePath, 'AAAA')]);
        const job = await openCompactDjvuCheckpointJob(sourcePath, [1], 'balanced');

        await expect(
            loadOrBuildCompactDjvuPage(job, 0, async () => ({
                pageNumber: 1,
                manifestLine: `mask\t72\t72\t${outsidePath}`,
                kind: 'bitonal',
                reason: 'test',
                effectivePpi: 300,
            })),
        ).rejects.toThrow('escapes its job directory');

        expect(job.manifest.ranges[0]).toMatchObject({status: 'failed'});
        await job.cleanup?.();
    });

    it('S4: retains the checkpoint consumer on unproven termination so a retry cannot delete the directory until exit proof resolves', async () => {
        const {mainJobBroker} = await import('@electron/resources/jobBroker');
        const {buildCompactDjvuAwarePdfFromDjvu} = await import('@electron/features/djvu/main/buildCompactDjvuAwarePdfFromDjvu');

        tempDir = await mkdtemp(join(tmpdir(), 'compact-checkpoint-s4-test-'));
        const sourcePath = join(tempDir, 'source.djvu');
        const exportTemp1 = join(tempDir, 'export-1');
        const exportTemp2 = join(tempDir, 'export-2');
        const output1 = join(tempDir, 'out-1.pdf');
        const output2 = join(tempDir, 'out-2.pdf');
        await Promise.all([
            writeFile(sourcePath, Buffer.from('AT&TFORM\x00\x00\x00\x04DJVU', 'latin1')),
            mkdir(exportTemp1, {recursive: true}),
            mkdir(exportTemp2, {recursive: true}),
        ]);

        const previousCapacity = mainJobBroker.getSnapshot().capacity;
        mainJobBroker.reconfigureCapacity({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * 1024 ** 3,
            nativeProcesses: 4,
            ioWeight: 8,
        });

        const workerExit = Promise.withResolvers<boolean>();
        let checkpointDir = '';
        let sentinelPath = '';
        let renderAttempts = 0;

        mocks.tryResolvePdfImageCombineHostWasmPath.mockReturnValue('/wasm/evb-pdf-image-combine-host.wasm');
        mocks.runPdfImageCombineHostInWorker.mockImplementation(async (options: {outputPath: string}) => {
            await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
            return {
                outputPath: options.outputPath,
                bytesWritten: 15,
                pageCount: 1,
                workerCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });
        runDjvuEngine.mockImplementation(async (request: unknown, options?: unknown) => {
            const req = request as {type?: string; outputPath?: string};
            const opts = options as {onTerminationProof?: (proof: Promise<boolean>) => void} | undefined;
            if (req.type === 'getPageStructures') {
                return [
                    {
                        pageNumber: 1,
                        pageBytes: 100,
                        info: {width: 100, height: 100, dpi: 300},
                        hasMask: false,
                        maskBytes: null,
                        background: null,
                        foreground: null,
                    },
                ];
            }
            if (req.type === 'renderPageToFile' && req.outputPath) {
                renderAttempts += 1;
                if (renderAttempts === 1) {
                    checkpointDir = dirname(dirname(req.outputPath));
                    sentinelPath = req.outputPath;
                    await writeFile(sentinelPath, 'live-worker-in-progress');
                    opts?.onTerminationProof?.(workerExit.promise);
                    throw markUnprovenNativeTermination(new Error('djvu worker stuck'), 'djvu worker termination not confirmed');
                }
                await writeFile(req.outputPath, Buffer.from('P6\n2 2\n255\n0123456789ab', 'binary'));
                return {width: 2, height: 2, present: true};
            }
            throw new Error(`Unexpected DjVu request: ${String(req.type)}`);
        });

        try {
            // Attempt 1 fails with an unproven termination error while the first worker is still alive.
            const firstError = await buildCompactDjvuAwarePdfFromDjvu({
                jobId: 'compact-s4-attempt-1',
                djvuPath: sourcePath,
                outputPath: output1,
                tempDir: exportTemp1,
                pageCount: 1,
                sourceDpi: 300,
                pageSizes: [{width: 100, height: 100, dpi: 300}],
                pages: [1],
                qualityPreset: 'balanced',
            }).then(
                () => {
                    throw new Error('Expected attempt 1 to reject with unproven termination');
                },
                (error: unknown) => error,
            );
            expect(getUnprovenNativeTerminationDetail(firstError)).toBeDefined();
            expect(checkpointDir).not.toBe('');
            expect(existsSync(checkpointDir)).toBe(true);
            expect(existsSync(sentinelPath)).toBe(true);

            // Attempt 2 retries the exact same source/pages/preset and succeeds,
            // but MUST NOT delete the checkpoint directory while worker 1's exit is unproven.
            const retryResult = await buildCompactDjvuAwarePdfFromDjvu({
                jobId: 'compact-s4-attempt-2',
                djvuPath: sourcePath,
                outputPath: output2,
                tempDir: exportTemp2,
                pageCount: 1,
                sourceDpi: 300,
                pageSizes: [{width: 100, height: 100, dpi: 300}],
                pages: [1],
                qualityPreset: 'balanced',
            });
            expect(retryResult.success).toBe(true);
            expect(existsSync(checkpointDir)).toBe(true);
            expect(existsSync(sentinelPath)).toBe(true);

            // Once worker 1's exit proof resolves true, the retained consumer releases cleanly and removes the directory.
            workerExit.resolve(true);
            await vi.waitFor(() => expect(existsSync(checkpointDir)).toBe(false));
            await vi.waitFor(() => expect(mainJobBroker.getSnapshot().active).toBe(0));
        } finally {
            workerExit.resolve(true);
            await vi.waitFor(() => expect(mainJobBroker.getSnapshot().active).toBe(0));
            mainJobBroker.reconfigureCapacity(previousCapacity);
        }
    });

    it('releases the checkpoint consumer when the exit proof fulfills before compact export reaches finally', async () => {
        const {mainJobBroker} = await import('@electron/resources/jobBroker');
        const {buildCompactDjvuAwarePdfFromDjvu} = await import('@electron/features/djvu/main/buildCompactDjvuAwarePdfFromDjvu');

        tempDir = await mkdtemp(join(tmpdir(), 'compact-checkpoint-s4-unwind-'));
        const sourcePath = join(tempDir, 'source.djvu');
        const exportTemp1 = join(tempDir, 'export-1');
        const exportTemp2 = join(tempDir, 'export-2');
        const output1 = join(tempDir, 'out-1.pdf');
        const output2 = join(tempDir, 'out-2.pdf');
        await Promise.all([
            writeFile(sourcePath, Buffer.from('AT&TFORM\x00\x00\x00\x04DJVU', 'latin1')),
            mkdir(exportTemp1, {recursive: true}),
            mkdir(exportTemp2, {recursive: true}),
        ]);

        const previousCapacity = mainJobBroker.getSnapshot().capacity;
        mainJobBroker.reconfigureCapacity({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * 1024 ** 3,
            nativeProcesses: 4,
            ioWeight: 8,
        });

        let checkpointDir = '';
        let renderAttempts = 0;

        mocks.tryResolvePdfImageCombineHostWasmPath.mockReturnValue('/wasm/evb-pdf-image-combine-host.wasm');
        mocks.runPdfImageCombineHostInWorker.mockImplementation(async (options: {outputPath: string}) => {
            await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
            return {
                outputPath: options.outputPath,
                bytesWritten: 15,
                pageCount: 1,
                workerCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });
        runDjvuEngine.mockImplementation(async (request: unknown, options?: unknown) => {
            const req = request as {type?: string; outputPath?: string};
            const opts = options as {onTerminationProof?: (proof: Promise<boolean>) => void} | undefined;
            if (req.type === 'getPageStructures') {
                return [
                    {
                        pageNumber: 1,
                        pageBytes: 100,
                        info: {width: 100, height: 100, dpi: 300},
                        hasMask: false,
                        maskBytes: null,
                        background: null,
                        foreground: null,
                    },
                ];
            }
            if (req.type === 'renderPageToFile' && req.outputPath) {
                renderAttempts += 1;
                if (renderAttempts === 1) {
                    checkpointDir = dirname(dirname(req.outputPath));
                    const settledProof = Promise.resolve(true);
                    opts?.onTerminationProof?.(settledProof);
                    await settledProof;
                    throw markUnprovenNativeTermination(
                        new Error('djvu worker exited during unwind'),
                        'djvu worker termination not confirmed',
                    );
                }
                await writeFile(req.outputPath, Buffer.from('P6\n2 2\n255\n0123456789ab', 'binary'));
                return {width: 2, height: 2, present: true};
            }
            throw new Error(`Unexpected DjVu request: ${String(req.type)}`);
        });

        try {
            const firstError = await buildCompactDjvuAwarePdfFromDjvu({
                jobId: 'compact-s4-unwind-1',
                djvuPath: sourcePath,
                outputPath: output1,
                tempDir: exportTemp1,
                pageCount: 1,
                sourceDpi: 300,
                pageSizes: [{width: 100, height: 100, dpi: 300}],
                pages: [1],
                qualityPreset: 'balanced',
            }).then(
                () => {
                    throw new Error('Expected attempt 1 to reject with unproven termination');
                },
                (error: unknown) => error,
            );
            expect(getUnprovenNativeTerminationDetail(firstError)).toBeDefined();
            expect(checkpointDir).not.toBe('');

            // Because attempt 1's proof fulfilled during unwinding, its consumer was released in finally;
            // attempt 2 succeeds and immediately deletes the checkpoint directory.
            const retryResult = await buildCompactDjvuAwarePdfFromDjvu({
                jobId: 'compact-s4-unwind-2',
                djvuPath: sourcePath,
                outputPath: output2,
                tempDir: exportTemp2,
                pageCount: 1,
                sourceDpi: 300,
                pageSizes: [{width: 100, height: 100, dpi: 300}],
                pages: [1],
                qualityPreset: 'balanced',
            });
            expect(retryResult.success).toBe(true);
            expect(existsSync(checkpointDir)).toBe(false);
        } finally {
            await vi.waitFor(() => expect(mainJobBroker.getSnapshot().active).toBe(0));
            mainJobBroker.reconfigureCapacity(previousCapacity);
        }
    });
});
