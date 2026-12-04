import {EventEmitter} from 'node:events';
import {resolve} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => {
    return {
        open: vi.fn(),
        openData: Buffer.from('%PDF-1.7\n%%EOF\n'),
        readFile: vi.fn(),
        rm: vi.fn(async () => undefined),
        runHostCombine: vi.fn(),
        spawn: vi.fn(),
        terminateDetachedChildProcess: vi.fn(async () => true),
        warn: vi.fn(),
        writeFile: vi.fn(async () => undefined),
    };
});

class MockProcess extends EventEmitter {
    readonly pid = 12345;

    readonly stdout = Object.assign(new EventEmitter(), {
        destroy: vi.fn(),
        unpipe: vi.fn(),
    });

    readonly stderr = Object.assign(new EventEmitter(), {
        destroy: vi.fn(),
        unpipe: vi.fn(),
    });

    readonly kill = vi.fn();
}

vi.mock('child_process', () => ({spawn: mocks.spawn}));
vi.mock('@electron/utils/appTempDir', () => ({getAppTempDir: () => '/tmp'}));
vi.mock(import('@electron/utils/processIdentity'), async (importOriginal) => ({
    ...(await importOriginal()),
    getOwnStartTime: async () => null,
}));

vi.mock('fs/promises', () => ({
    mkdir: async () => undefined,
    lstat: async () => ({
        isDirectory: () => true,
        isFile: () => true,
        isSymbolicLink: () => false,
    }),
    mkdtemp: vi.fn(async () => '/tmp/pdfExport-scope-image-combine-test'),
    open: mocks.open,
    readFile: (path: string, ...args: unknown[]) =>
        path.endsWith('.evb-managed-scratch.json')
            ? Promise.resolve(
                  JSON.stringify({
                      createdAt: 0,
                      pid: process.pid,
                      prefix: 'pdfExport-scope-',
                  }),
              )
            : Reflect.apply(mocks.readFile, undefined, [path, ...args]),
    rm: mocks.rm,
    writeFile: mocks.writeFile,
}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        tryResolvePdfImageCombineHostWasmPath: () => '/wasm/evb-pdf-image-combine-host.wasm',
        runPdfImageCombineHostInWorker: mocks.runHostCombine,
    };
});
vi.mock('@electron/native-tools/resolveNativeToolPath', () => ({resolveNativeToolPath: () => '/native/evb-pdf-image-combine'}));
vi.mock('@electron/utils/nativeChildProcess', () => ({
    spawnNativeChildProcess: (command: string, args: string[], options: object) =>
        mocks.spawn(command, args, {
            ...options,
            detached: true,
        }),
    getNativeChildProcessPid: (proc: {pid?: number}) => Promise.resolve(proc.pid ?? null),
    getNativeChildProcessTerminationProof: () => undefined,
    terminateDetachedChildProcess: mocks.terminateDetachedChildProcess,
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: mocks.warn,
    }),
}));

const SCRATCH_DIR = resolve('/tmp/pdfExport-scope-image-combine-test');

describe('host-I/O WASM PDF image combiner output validation', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        vi.stubEnv('EVB_PDF_IMAGE_COMBINE_ENABLE', '1');
        mocks.openData = Buffer.from('%PDF-1.7\n%%EOF\n');
        mocks.readFile.mockReset();
        mocks.readFile.mockImplementation(async () => Buffer.from(mocks.openData));
        mocks.open.mockImplementation(async (path: string) => {
            const openData = path.endsWith('.jpg') ? Buffer.from([0xff, 0xd8, 0xff, 0xda]) : mocks.openData;
            return {
                stat: vi.fn(async () => ({
                    isFile: () => true,
                    size: openData.byteLength,
                })),
                read: vi.fn(async (buffer: Buffer, offset: number, length: number, position: number) => {
                    openData.copy(buffer, offset, position, position + length);
                    return {
                        bytesRead: Math.min(length, Math.max(0, openData.byteLength - position)),
                        buffer,
                    };
                }),
                close: vi.fn(async () => undefined),
            };
        });
        mocks.runHostCombine.mockImplementation(async (options: {outputPath: string; inputPaths?: readonly string[]}) => ({
            outputPath: options.outputPath,
            bytesWritten: mocks.openData.byteLength,
            pageCount: options.inputPaths?.length ?? 1,
            workerCount: 1,
            wasmLinearMemoryBytes: 0,
        }));
        mocks.spawn.mockImplementation(() => {
            const proc = new MockProcess();
            queueMicrotask(() => {
                proc.emit('close', 0);
            });
            return proc;
        });
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllEnvs();
    });

    it('rejects when combiner output bytes are not a PDF in enabled test mode', async () => {
        mocks.openData = Buffer.from('not a pdf');
        mocks.readFile.mockResolvedValueOnce(Buffer.from('not a pdf'));
        const {tryBuildOptimizedPdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        await expect(tryBuildOptimizedPdfWithNativeImageCombiner(['/tmp/input.ppm'], 300)).rejects.toThrow(
            'Native image PDF combine fallback is not allowed in tests',
        );

        const outputPath = expect.stringMatching(/^[\\/]tmp[\\/]pdfExport-scope-image-combine-test[\\/].+\.pdf$/u);
        expect(mocks.warn).toHaveBeenCalledWith('Native image PDF combine produced invalid PDF output', {outputPath});
        expect(mocks.rm).toHaveBeenCalledWith(outputPath, {
            force: true,
        });
        expect(mocks.rm).toHaveBeenCalledWith(SCRATCH_DIR, {
            recursive: true,
            force: true,
        });
    });

    it('rejects successful file-backed combines when output is malformed in enabled test mode', async () => {
        mocks.openData = Buffer.from('');
        const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        await expect(tryWritePdfWithNativeImageCombiner(['/tmp/input.jpg'], '/tmp/output.pdf')).rejects.toThrow(
            'Native image PDF combine fallback is not allowed in tests',
        );

        expect(mocks.rm).toHaveBeenCalledWith('/tmp/output.pdf', {force: true});
    });

    it('rejects when the host WASM worker fails in enabled test mode', async () => {
        const {PdfImageCombineHostNativeError} = await import('@node-runtime/pdfImageCombineHostWasmRunner');
        mocks.runHostCombine.mockRejectedValueOnce(new PdfImageCombineHostNativeError('native-failure', 'combine failed'));
        const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        await expect(tryWritePdfWithNativeImageCombiner(['/tmp/input.jpg'], '/tmp/output.pdf')).rejects.toThrow(
            'Native image PDF combine fallback is not allowed in tests',
        );

        expect(mocks.rm).toHaveBeenCalledWith('/tmp/output.pdf', {force: true});
    });

    it('cancels the host WASM worker and rejects when aborted', async () => {
        const abortError = new Error('Canceled by test');
        abortError.name = 'AbortError';
        mocks.runHostCombine.mockImplementationOnce(async (options: {signal?: AbortSignal}) => {
            await new Promise((_resolve, reject) => {
                options.signal?.addEventListener('abort', () => reject(options.signal?.reason ?? abortError), {once: true});
            });
        });
        const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        const controller = new AbortController();

        const pending = tryWritePdfWithNativeImageCombiner(['/tmp/input.jpg'], '/tmp/output.pdf', {signal: controller.signal});
        await vi.waitFor(() => {
            expect(mocks.runHostCombine).toHaveBeenCalled();
        });
        controller.abort(abortError);

        await expect(pending).rejects.toBe(abortError);
        expect(mocks.readFile).not.toHaveBeenCalledWith('/tmp/input.jpg');
    });

    it('rejects cancellation when worker termination is unproven and retains scratch', async () => {
        const unproven = markUnprovenNativeTermination(new Error('worker termination was not proven'), 'worker was not proven dead');
        mocks.runHostCombine.mockImplementationOnce(
            async (options: {signal?: AbortSignal; onTerminationProof?: (proof: Promise<boolean>) => void}) => {
                await new Promise((_resolve, reject) => {
                    options.signal?.addEventListener(
                        'abort',
                        () => {
                            options.onTerminationProof?.(Promise.resolve(false));
                            reject(unproven);
                        },
                        {once: true},
                    );
                });
            },
        );
        const {tryBuildOptimizedPdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        const controller = new AbortController();
        const abortError = new Error('Canceled by test');
        abortError.name = 'AbortError';

        const pending = tryBuildOptimizedPdfWithNativeImageCombiner(['/tmp/input.ppm'], 300, undefined, {signal: controller.signal});
        await vi.waitFor(() => {
            expect(mocks.runHostCombine).toHaveBeenCalled();
        });
        controller.abort(abortError);

        const error = await pending.catch((caught: unknown) => caught);
        expect(error).toBeInstanceOf(Error);
        expect((error as Error).message).toContain('termination was not proven');
        expect(getUnprovenNativeTerminationDetail(error)).toContain('was not proven dead');
        expect(mocks.rm).not.toHaveBeenCalledWith(SCRATCH_DIR, {
            recursive: true,
            force: true,
        });
    });

    it('retains scratch for a pending termination proof and cleans only after later proof', async () => {
        const termination = Promise.withResolvers<boolean>();
        const unproven = markUnprovenNativeTermination(
            new Error('worker termination was not proven'),
            'worker was not proven dead within 3000ms',
        );
        mocks.runHostCombine.mockImplementationOnce(
            async (options: {signal?: AbortSignal; onTerminationProof?: (proof: Promise<boolean>) => void}) => {
                await new Promise((_resolve, reject) => {
                    options.signal?.addEventListener(
                        'abort',
                        () => {
                            options.onTerminationProof?.(termination.promise);
                            reject(unproven);
                        },
                        {once: true},
                    );
                });
            },
        );
        const {tryBuildOptimizedPdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        const controller = new AbortController();

        const pending = tryBuildOptimizedPdfWithNativeImageCombiner(['/tmp/input.ppm'], 300, undefined, {signal: controller.signal});
        const result = pending.catch((caught: unknown) => caught);
        await vi.waitFor(() => {
            expect(mocks.runHostCombine).toHaveBeenCalled();
        });
        controller.abort(new Error('Canceled by test'));

        const error = await result;
        expect(error).toBeInstanceOf(Error);
        expect((error as Error).message).toContain('termination was not proven');
        expect(getUnprovenNativeTerminationDetail(error)).toContain('within 3000ms');
        expect(mocks.rm).not.toHaveBeenCalledWith(SCRATCH_DIR, {
            recursive: true,
            force: true,
        });

        termination.resolve(true);
        await vi.waitFor(() => {
            expect(mocks.rm).toHaveBeenCalledWith(SCRATCH_DIR, {
                recursive: true,
                force: true,
            });
        });
    });

    it('validates file-backed PDF output without reading the whole file into memory', async () => {
        mocks.openData = Buffer.from('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        await expect(tryWritePdfWithNativeImageCombiner(['/tmp/input.jpg'], '/tmp/output.pdf')).resolves.toBe(true);

        expect(mocks.readFile).not.toHaveBeenCalledWith('/tmp/input.jpg');
        expect(mocks.open).toHaveBeenCalledWith('/tmp/output.pdf', 'r');
    });

    it('allows strict file-backed output above the byte-returning cap', async () => {
        mocks.open.mockImplementation(async (path: string) => {
            const data = path.endsWith('.jpg')
                ? Buffer.from([0xff, 0xd8, 0xff, 0xda])
                : Buffer.from('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
            return {
                stat: vi.fn(async () => ({
                    isFile: () => true,
                    size: path.endsWith('.pdf') ? 16 * 1024 * 1024 + 1 : data.byteLength,
                })),
                read: vi.fn(async (buffer: Buffer, offset: number, length: number, position: number) => {
                    data.copy(buffer, offset, Math.min(position, data.byteLength), Math.min(position + length, data.byteLength));
                    if (position > 0) {
                        Buffer.from('%%EOF').copy(buffer, offset + length - 5);
                    }
                    return {
                        bytesRead: length,
                        buffer,
                    };
                }),
                close: vi.fn(async () => undefined),
            };
        });
        const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        await expect(
            tryWritePdfWithNativeImageCombiner(['/tmp/input.jpg'], '/tmp/output.pdf', {
                maxOutputBytes: Number.MAX_SAFE_INTEGER,
                outputMode: 'file-backed',
            }),
        ).resolves.toBe(true);

        expect(mocks.runHostCombine).toHaveBeenLastCalledWith(
            expect.objectContaining({
                maxOutputBytes: Number.MAX_SAFE_INTEGER,
                allowLargeOutput: true,
            }),
        );
        expect(mocks.readFile).not.toHaveBeenCalled();
    });

    it('rejects oversized PDF output before reading it into memory', async () => {
        mocks.open.mockImplementation(async (path: string) => {
            const data = path.endsWith('.jpg') ? Buffer.from([0xff, 0xd8, 0xff, 0xda]) : mocks.openData;
            return {
                stat: vi.fn(async () => ({
                    isFile: () => true,
                    size: path.endsWith('.pdf') ? 16 * 1024 * 1024 + 1 : data.byteLength,
                })),
                read: vi.fn(async (buffer: Buffer, offset: number, length: number, position: number) => {
                    data.copy(buffer, offset, position, position + length);
                    return {
                        bytesRead: Math.min(length, Math.max(0, data.byteLength - position)),
                        buffer,
                    };
                }),
                close: vi.fn(async () => undefined),
            };
        });
        const {tryBuildOptimizedPdfWithNativeImageCombiner, tryWritePdfWithNativeImageCombiner} =
            await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        await expect(tryBuildOptimizedPdfWithNativeImageCombiner(['/tmp/input.ppm'], 300)).rejects.toMatchObject({
            code: 'too-large',
            name: 'SerializableError',
        });
        await expect(tryWritePdfWithNativeImageCombiner(['/tmp/input.png'], '/tmp/output.pdf')).rejects.toMatchObject({
            code: 'too-large',
            name: 'SerializableError',
        });
        expect(mocks.readFile).not.toHaveBeenCalled();
        expect(mocks.rm).toHaveBeenCalledWith('/tmp/output.pdf', {force: true});
    });

    it('charges a single broker lease across wrapped combiner proof sinks from buildOptimizedPdf / estimateSizes', async () => {
        const releaseCombine = Promise.withResolvers<void>();
        mocks.runHostCombine.mockImplementationOnce(async (options: {outputPath: string}) => {
            await releaseCombine.promise;
            return {
                outputPath: options.outputPath,
                bytesWritten: mocks.openData.byteLength,
                pageCount: 1,
                workerCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });
        const {configureMainJobBroker, mainJobBroker} = await import('@electron/resources/jobBroker');
        const {buildOptimizedPdf} = await import('@electron/features/djvu/main/buildOptimizedPdf');
        const {resolvePdfImageCombineResidentBytes} = await import('@electron/native-tools/pdfImageCombineBudget');

        configureMainJobBroker({
            logicalCpus: 4,
            totalRamBytes: 4 * 1024 ** 3,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        });
        const estimateResources = {
            cpuTokens: 1,
            estimatedResidentBytes: resolvePdfImageCombineResidentBytes(mainJobBroker.getSnapshot().capacity),
            nativeProcesses: 1,
            ioWeight: 2,
        };
        const result = await mainJobBroker.run(
            {
                ownerId: 'djvu-estimate:/tmp/sample.ppm',
                kind: 'djvu-estimate',
                priority: 'user',
                resources: estimateResources,
            },
            async (brokerRun) => {
                const pdfPromise = buildOptimizedPdf(['/tmp/sample.ppm'], 300, undefined, {
                    combineThreads: 1,
                    brokerRun,
                });
                await vi.waitFor(() => expect(mocks.runHostCombine).toHaveBeenCalledOnce());
                expect(mainJobBroker.getSnapshot()).toMatchObject({
                    active: 1,
                    queued: 0,
                    used: estimateResources,
                });
                releaseCombine.resolve();
                return pdfPromise;
            },
        );

        expect(result.byteLength).toBeGreaterThan(0);
        expect(mainJobBroker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('retains the owning broker lease through the wrapped combiner proof sink on unproven termination', async () => {
        const termination = Promise.withResolvers<boolean>();
        mocks.runHostCombine.mockImplementationOnce(
            async (options: {signal?: AbortSignal; onTerminationProof?: (proof: Promise<boolean>) => void}) => {
                await new Promise((_resolve, reject) => {
                    options.signal?.addEventListener(
                        'abort',
                        () => {
                            options.onTerminationProof?.(termination.promise);
                            reject(options.signal?.reason ?? new DOMException('Canceled', 'AbortError'));
                        },
                        {once: true},
                    );
                });
            },
        );

        const {configureMainJobBroker, mainJobBroker} = await import('@electron/resources/jobBroker');
        const {tryBuildOptimizedPdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        configureMainJobBroker({
            logicalCpus: 4,
            totalRamBytes: 4 * 1024 ** 3,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        });
        const controller = new AbortController();
        const resources = {
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 2,
        };
        const runPromise = mainJobBroker
            .run(
                {
                    ownerId: 'djvu-estimate:/tmp/hung.ppm',
                    kind: 'djvu-estimate',
                    priority: 'user',
                    resources,
                },
                async (brokerRun) => {
                    return tryBuildOptimizedPdfWithNativeImageCombiner(['/tmp/hung.ppm'], 300, undefined, {
                        signal: controller.signal,
                        brokerRun,
                    });
                },
            )
            .catch((error: unknown) => error);

        await vi.waitFor(() => expect(mocks.runHostCombine).toHaveBeenCalledOnce());
        expect(mainJobBroker.getSnapshot()).toMatchObject({
            active: 1,
            used: resources,
        });

        controller.abort(new DOMException('Canceled', 'AbortError'));
        await expect(runPromise).resolves.toMatchObject({name: 'AbortError'});
        expect(mainJobBroker.getSnapshot()).toMatchObject({
            active: 1,
            used: resources,
        });

        termination.resolve(true);
        await vi.waitFor(() =>
            expect(mainJobBroker.getSnapshot()).toMatchObject({
                active: 0,
                used: {nativeProcesses: 0},
            }),
        );
    });

    it('acquires a leaf lease when tryWritePdfWithNativeImageCombiner receives a released brokerRun lease', async () => {
        const releaseCombine = Promise.withResolvers<void>();
        mocks.runHostCombine.mockImplementationOnce(async (options: {outputPath: string}) => {
            await releaseCombine.promise;
            return {
                outputPath: options.outputPath,
                bytesWritten: mocks.openData.byteLength,
                pageCount: 1,
                workerCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });
        const {configureMainJobBroker, mainJobBroker} = await import('@electron/resources/jobBroker');
        const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        configureMainJobBroker({
            logicalCpus: 4,
            totalRamBytes: 4 * 1024 ** 3,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        });
        let releasedBrokerRun: Parameters<Parameters<typeof mainJobBroker.run>[1]>[0] | undefined;
        await mainJobBroker.run(
            {
                ownerId: 'stale-combine',
                kind: 'combine',
                priority: 'user',
                resources: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 512 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            },
            async (brokerRun) => {
                releasedBrokerRun = brokerRun;
            },
        );

        expect(mainJobBroker.isActive(releasedBrokerRun!.lease)).toBe(false);
        const writePromise = tryWritePdfWithNativeImageCombiner(['/tmp/input.png'], '/tmp/output.pdf', {
            brokerRun: releasedBrokerRun!,
        });
        await vi.waitFor(() => expect(mocks.runHostCombine).toHaveBeenCalledOnce());
        expect(mainJobBroker.getSnapshot()).toMatchObject({
            active: 1,
            used: {
                cpuTokens: 1,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        releaseCombine.resolve();
        await expect(writePromise).resolves.toBe(true);
        expect(mainJobBroker.getSnapshot().active).toBe(0);
    });

    it('runs dev-build --build-id probe under the owning brokerRun lease without double-charging', async () => {
        const previousBuildIds = (globalThis as Record<string, unknown>).__EVB_NATIVE_BUILD_IDS__;
        (globalThis as Record<string, unknown>).__EVB_NATIVE_BUILD_IDS__ = {
            'evb-pdf-image-combine': 'test-build-id-123',
        };
        try {
            const buildIdProc = new MockProcess();
            const combineProc = new MockProcess();
            mocks.spawn.mockReturnValueOnce(buildIdProc).mockReturnValueOnce(combineProc);
            const {configureMainJobBroker, mainJobBroker} = await import('@electron/resources/jobBroker');
            const {runNativeToolCommand} = await import('@electron/native-tools/runNativeToolCommand');
            configureMainJobBroker({
                logicalCpus: 4,
                totalRamBytes: 4 * 1024 ** 3,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            });
            const resources = {
                cpuTokens: 1,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 2,
            };
            await mainJobBroker.run(
                {
                    ownerId: 'dev-build-id-test',
                    kind: 'combine',
                    priority: 'user',
                    resources,
                },
                async (brokerRun) => {
                    const cmd = runNativeToolCommand('/native/evb-pdf-image-combine', ['--output', '/tmp/out.pdf'], {
                        brokerRun,
                    });
                    await vi.waitFor(() => expect(mocks.spawn).toHaveBeenCalledTimes(1));
                    expect(mainJobBroker.getSnapshot()).toMatchObject({
                        active: 1,
                        used: resources,
                    });
                    buildIdProc.stdout.emit('data', Buffer.from('test-build-id-123\n'));
                    buildIdProc.emit('close', 0);
                    await vi.waitFor(() => expect(mocks.spawn).toHaveBeenCalledTimes(2));
                    expect(mainJobBroker.getSnapshot()).toMatchObject({
                        active: 1,
                        used: resources,
                    });
                    combineProc.emit('close', 0);
                    await cmd;
                },
            );
            expect(mainJobBroker.getSnapshot().active).toBe(0);
        } finally {
            if (previousBuildIds === undefined) {
                delete (globalThis as Record<string, unknown>).__EVB_NATIVE_BUILD_IDS__;
            } else {
                (globalThis as Record<string, unknown>).__EVB_NATIVE_BUILD_IDS__ = previousBuildIds;
            }
        }
    });

    it('S3: explicitly bounds maxWorkers to admitted broker lease CPU tokens and forwards onTerminationProof', async () => {
        const {configureMainJobBroker, mainJobBroker} = await import('@electron/resources/jobBroker');
        const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        configureMainJobBroker({
            logicalCpus: 8,
            totalRamBytes: 16 * 1024 ** 3,
            safeMode: false,
            detectedTier: 'high',
            performanceMode: 'auto',
            tier: 'high',
        });

        // 1. Default 1-CPU-token leaf lease (no combineThreads passed) MUST explicitly set maxWorkers: 1.
        const capturedLeafCalls: Array<{maxWorkers: number | undefined; onTerminationProof: unknown}> = [];
        mocks.runHostCombine.mockImplementationOnce(async (options: {maxWorkers?: number; onTerminationProof?: unknown}) => {
            capturedLeafCalls.push({
                maxWorkers: options.maxWorkers,
                onTerminationProof: options.onTerminationProof,
            });
            return {outputPath: '/tmp/out-leaf.pdf', pageCount: 6};
        });
        const inputs = Array.from({length: 6}, (_, index) => `/tmp/p-${index}.png`);
        await expect(tryWritePdfWithNativeImageCombiner(inputs, '/tmp/out-leaf.pdf')).resolves.toBe(true);
        expect(capturedLeafCalls).toHaveLength(1);
        expect(capturedLeafCalls[0]?.maxWorkers).toBe(1);
        expect(typeof capturedLeafCalls[0]?.onTerminationProof).toBe('function');

        // 2. Supplied active brokerRun with 1 CPU token clamps combineThreads=4 down to maxWorkers: 1.
        const capturedClampedCalls: Array<{maxWorkers: number | undefined; onTerminationProof: unknown}> = [];
        mocks.runHostCombine.mockImplementationOnce(async (options: {maxWorkers?: number; onTerminationProof?: unknown}) => {
            capturedClampedCalls.push({
                maxWorkers: options.maxWorkers,
                onTerminationProof: options.onTerminationProof,
            });
            return {outputPath: '/tmp/out-clamped.pdf', pageCount: 6};
        });
        await mainJobBroker.run(
            {
                ownerId: 's3-clamp-test',
                kind: 'pdf-image-combine',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            },
            async (brokerRun) => {
                await expect(
                    tryWritePdfWithNativeImageCombiner(inputs, '/tmp/out-clamped.pdf', {
                        brokerRun,
                        combineThreads: 4,
                    }),
                ).resolves.toBe(true);
            },
        );
        expect(capturedClampedCalls).toHaveLength(1);
        expect(capturedClampedCalls[0]?.maxWorkers).toBe(1);
        expect(typeof capturedClampedCalls[0]?.onTerminationProof).toBe('function');
    });

    it('routes writePdfWithNativeImageCombineManifest through host-I/O WASM with broker lease, termination proof, and clamped maxWorkers', async () => {
        const capturedCalls: Array<Record<string, unknown>> = [];
        mocks.runHostCombine.mockImplementationOnce(async (options: Record<string, unknown>) => {
            capturedCalls.push(options);
            return {
                outputPath: options.outputPath,
                pageCount: 2,
                processedSpecs: 2,
                bytesWritten: 64,
                logicalOutputBytes: 64,
                allocatedOutputDiskBytes: 64,
                peakOpenFds: 1,
                peakInFlightBytes: 1024,
                exclusiveAdmissions: 0,
                wasmLinearMemoryHighWaterBytes: 1024,
                wasmLinearMemoryEndBytes: 1024,
                elapsedMs: 1,
            };
        });
        const {writePdfWithNativeImageCombineManifest} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        const {mainJobBroker} = await import('@electron/resources/jobBroker');

        await mainJobBroker.run(
            {
                ownerId: 'opt-chunk-test',
                kind: 'pdf-image-combine',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 64 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            },
            async (brokerRun) => {
                await expect(
                    writePdfWithNativeImageCombineManifest('/tmp/opt-manifest.tsv', '/tmp/opt-out.pdf', {
                        brokerRun,
                        outputMode: 'file-backed',
                        combineThreads: 4,
                        maxPages: 2,
                    }),
                ).resolves.toBe(true);
            },
        );
        expect(mocks.spawn).not.toHaveBeenCalled();
        expect(capturedCalls).toHaveLength(1);
        expect(capturedCalls[0]).toMatchObject({
            wasmPath: '/wasm/evb-pdf-image-combine-host.wasm',
            compactManifestPath: '/tmp/opt-manifest.tsv',
            outputPath: '/tmp/opt-out.pdf',
            allowLargeOutput: true,
            maxPages: 2,
            maxWorkers: 1,
        });
        expect(typeof capturedCalls[0]?.onTerminationProof).toBe('function');
    });

    it('enforces the 5-minute execution deadline on compact-manifest combine and preserves K1 termination proof', async () => {
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
        const {writePdfWithNativeImageCombineManifest} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        const {mainJobBroker} = await import('@electron/resources/jobBroker');
        const proofCalls: Array<Promise<boolean>> = [];

        vi.useFakeTimers();
        try {
            // 1. Proven termination after deadline expiry cleans up output and returns false.
            mocks.runHostCombine.mockImplementationOnce(
                async (options: {signal?: AbortSignal; onTerminationProof?: (p: Promise<boolean>) => void}) =>
                    new Promise((_resolve, reject) => {
                        options.signal?.addEventListener(
                            'abort',
                            () => {
                                const proof = Promise.resolve(true);
                                proofCalls.push(proof);
                                options.onTerminationProof?.(proof);
                                reject(Object.assign(new Error('worker terminated on timeout'), {name: 'AbortError'}));
                            },
                            {once: true},
                        );
                    }),
            );

            const provenPromise = writePdfWithNativeImageCombineManifest('/tmp/opt-timeout.tsv', '/tmp/opt-timeout.pdf', {
                outputMode: 'file-backed',
                maxPages: 2,
            });
            const provenAssertion = expect(provenPromise).rejects.toThrow(
                'Native image PDF combine fallback is not allowed in tests: evb-pdf-image-combine-host(build-pdf) timed out after 300000ms',
            );
            await vi.advanceTimersByTimeAsync(5 * 60 * 1000 + 10);
            await provenAssertion;
            expect(proofCalls).toHaveLength(1);
            expect(mocks.rm).toHaveBeenCalledWith('/tmp/opt-timeout.pdf', {force: true});
            expect(mainJobBroker.getSnapshot().active).toBe(0);

            // 2. Unproven termination after deadline expiry rethrows without deleting output.
            mocks.rm.mockClear();
            mocks.runHostCombine.mockImplementationOnce(
                async (options: {signal?: AbortSignal; onTerminationProof?: (p: Promise<boolean>) => void}) =>
                    new Promise((_resolve, reject) => {
                        options.signal?.addEventListener(
                            'abort',
                            () => {
                                const proof = Promise.resolve(false);
                                proofCalls.push(proof);
                                options.onTerminationProof?.(proof);
                                reject(
                                    markUnprovenNativeTermination(
                                        new Error('worker timed out without proven exit'),
                                        'worker did not exit before grace deadline',
                                    ),
                                );
                            },
                            {once: true},
                        );
                    }),
            );

            const unprovenPromise = writePdfWithNativeImageCombineManifest('/tmp/opt-unproven.tsv', '/tmp/opt-unproven.pdf', {
                outputMode: 'file-backed',
                maxPages: 2,
            });
            const unprovenAssertion = expect(unprovenPromise).rejects.toThrow('worker timed out without proven exit');
            await vi.advanceTimersByTimeAsync(5 * 60 * 1000 + 10);
            await unprovenAssertion;
            expect(proofCalls).toHaveLength(2);
            expect(mocks.rm).not.toHaveBeenCalled();
        } finally {
            vi.useRealTimers();
        }
    });

    it('matches Optimize broker lease CPU/memory sizing with host-WASM worker count for 10-page / 8-token hosts', async () => {
        const {PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES, resolvePdfImageCombineLeaseResources, resolvePdfImageCombineThreads} =
            await import('@electron/native-tools/pdfImageCombineBudget');
        const {writePdfWithNativeImageCombineManifest} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        const {JobBroker} = await import('@electron/resources/jobBroker');

        // 8-token, 4 GiB host with 10-page Optimize chunk: reserves 4 tokens & 2048 MiB, runs 4 workers.
        const ampleCapacity = {
            cpuTokens: 8,
            estimatedResidentBytes: 4 * 1024 * 1024 * 1024,
            nativeProcesses: 8,
            ioWeight: 4,
        };
        const amplePlan = resolvePdfImageCombineLeaseResources({
            capacity: ampleCapacity,
            pageCount: 10,
            logicalCpus: 8,
        });
        expect(amplePlan.workerCount).toBe(4);
        expect(amplePlan.resources.cpuTokens).toBe(4);
        expect(amplePlan.resources.estimatedResidentBytes).toBe(4 * PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES);
        expect(resolvePdfImageCombineThreads(amplePlan.resources)).toBe(4);

        const capturedWorkers: number[] = [];
        mocks.runHostCombine.mockImplementation(async (options: {maxWorkers?: number}) => {
            capturedWorkers.push(options.maxWorkers ?? 0);
            return {
                outputPath: '/tmp/opt-10pages.pdf',
                pageCount: 10,
                processedSpecs: 10,
                bytesWritten: 100,
                logicalOutputBytes: 100,
                allocatedOutputDiskBytes: 100,
                peakOpenFds: 1,
                peakInFlightBytes: 100,
                exclusiveAdmissions: 0,
                wasmLinearMemoryHighWaterBytes: 1024,
                wasmLinearMemoryEndBytes: 1024,
                elapsedMs: 1,
            };
        });

        const ampleBroker = new JobBroker(ampleCapacity);
        await ampleBroker.run(
            {
                ownerId: 'opt-10-page-ample',
                kind: 'pdf-image-combine',
                priority: 'user',
                resources: amplePlan.resources,
            },
            async (brokerRun) => {
                await expect(
                    writePdfWithNativeImageCombineManifest('/tmp/opt-10.tsv', '/tmp/opt-10pages.pdf', {
                        brokerRun,
                        combineThreads: amplePlan.workerCount,
                        outputMode: 'file-backed',
                        maxPages: 10,
                    }),
                ).resolves.toBe(true);
            },
        );
        expect(capturedWorkers[0]).toBe(amplePlan.resources.cpuTokens);
        expect(capturedWorkers[0]).toBe(4);

        // 8-token host constrained to 512 MiB broker memory: reserves 1 token & 512 MiB (not 4 tokens), runs 1 worker.
        const tightCapacity = {
            cpuTokens: 8,
            estimatedResidentBytes: PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES,
            nativeProcesses: 8,
            ioWeight: 4,
        };
        const tightPlan = resolvePdfImageCombineLeaseResources({
            capacity: tightCapacity,
            pageCount: 10,
            logicalCpus: 8,
        });
        expect(tightPlan.workerCount).toBe(1);
        expect(tightPlan.resources.cpuTokens).toBe(1);
        expect(tightPlan.resources.estimatedResidentBytes).toBe(PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES);

        const tightBroker = new JobBroker(tightCapacity);
        await tightBroker.run(
            {
                ownerId: 'opt-10-page-tight',
                kind: 'pdf-image-combine',
                priority: 'user',
                resources: tightPlan.resources,
            },
            async (brokerRun) => {
                await expect(
                    writePdfWithNativeImageCombineManifest('/tmp/opt-10.tsv', '/tmp/opt-10pages.pdf', {
                        brokerRun,
                        combineThreads: tightPlan.workerCount,
                        outputMode: 'file-backed',
                        maxPages: 10,
                    }),
                ).resolves.toBe(true);
            },
        );
        expect(capturedWorkers[1]).toBe(tightPlan.resources.cpuTokens);
        expect(capturedWorkers[1]).toBe(1);
    });

    it('keeps ordinary image imports on caller cancellation without applying the 5-minute compact-manifest deadline', async () => {
        vi.useFakeTimers();
        try {
            let receivedSignal: AbortSignal | undefined;
            const release = Promise.withResolvers<void>();
            mocks.runHostCombine.mockImplementationOnce(async (options: {signal?: AbortSignal}) => {
                receivedSignal = options.signal;
                await release.promise;
                return {
                    outputPath: '/tmp/import.pdf',
                    pageCount: 1,
                    processedSpecs: 1,
                    bytesWritten: 64,
                    logicalOutputBytes: 64,
                    allocatedOutputDiskBytes: 64,
                    peakOpenFds: 1,
                    peakInFlightBytes: 64,
                    exclusiveAdmissions: 0,
                    wasmLinearMemoryHighWaterBytes: 1024,
                    wasmLinearMemoryEndBytes: 1024,
                    elapsedMs: 1,
                };
            });
            mocks.openData = Buffer.from('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
            const {tryWritePdfWithNativeImageCombiner} = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
            const callerController = new AbortController();

            const pending = tryWritePdfWithNativeImageCombiner(['/tmp/scan1.jpg'], '/tmp/import.pdf', {
                signal: callerController.signal,
            });
            await vi.waitFor(() => {
                expect(mocks.runHostCombine).toHaveBeenCalledTimes(1);
            });
            expect(receivedSignal).toBe(callerController.signal);
            await vi.advanceTimersByTimeAsync(10 * 60 * 1000);
            expect(receivedSignal?.aborted).toBe(false);

            release.resolve();
            await expect(pending).resolves.toBe(true);
        } finally {
            vi.useRealTimers();
        }
    });
});
