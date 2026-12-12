import { EventEmitter } from 'node:events';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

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

vi.mock('child_process', () => ({ spawn: mocks.spawn }));
vi.mock('@electron/utils/appTempDir', () => ({ getAppTempDir: () => '/tmp' }));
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
vi.mock('@electron/native-tools/pdfImageCombineHostClient', () => ({
    runPdfImageCombineHostInWorker: mocks.runHostCombine,
}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        tryResolvePdfImageCombineHostWasmPath: () => '/wasm/evb-pdf-image-combine-host.wasm',
        runPdfImageCombineHostInWorker: mocks.runHostCombine,
    };
});
vi.mock('@electron/utils/nativeChildProcess', () => ({
    spawnNativeChildProcess: (command: string, args: string[], options: object) =>
        mocks.spawn(command, args, {
            ...options,
            detached: true,
        }),
    getNativeChildProcessPid: (proc: { pid?: number }) => Promise.resolve(proc.pid ?? null),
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
        mocks.runHostCombine.mockImplementation(async (options: { outputPath: string; inputPaths?: readonly string[] }) => ({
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
        const { tryBuildOptimizedPdfWithNativeImageCombiner } = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

        await expect(tryBuildOptimizedPdfWithNativeImageCombiner(['/tmp/input.ppm'], 300)).rejects.toThrow(
            'Native image PDF combine fallback is not allowed in tests',
        );

        const outputPath = expect.stringMatching(/^[\\/]tmp[\\/]pdfExport-scope-image-combine-test[\\/].+\.pdf$/u);
        expect(mocks.warn).toHaveBeenCalledWith('Native image PDF combine produced invalid PDF output', { outputPath });
        expect(mocks.rm).toHaveBeenCalledWith(outputPath, {
            force: true,
        });
        expect(mocks.rm).toHaveBeenCalledWith(SCRATCH_DIR, {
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
            async (options: { signal?: AbortSignal; onTerminationProof?: (proof: Promise<boolean>) => void }) => {
                await new Promise((_resolve, reject) => {
                    options.signal?.addEventListener(
                        'abort',
                        () => {
                            options.onTerminationProof?.(termination.promise);
                            reject(unproven);
                        },
                        { once: true },
                    );
                });
            },
        );
        const { tryBuildOptimizedPdfWithNativeImageCombiner } = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');
        const controller = new AbortController();

        const pending = tryBuildOptimizedPdfWithNativeImageCombiner(['/tmp/input.ppm'], 300, undefined, { signal: controller.signal });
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
        const { tryWritePdfWithNativeImageCombiner } = await import('@electron/image/tryCreatePdfWithNativeImageCombiner');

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
        expect(mocks.runHostCombine.mock.calls.at(-1)?.[0]).not.toHaveProperty('imagePageWidthPoints');
        expect(mocks.readFile).not.toHaveBeenCalled();

        await expect(
            tryWritePdfWithNativeImageCombiner(['/tmp/input.jpg'], '/tmp/output.pdf', {
                maxOutputBytes: Number.MAX_SAFE_INTEGER,
                outputMode: 'file-backed',
                imagePageWidthPoints: 595.276,
            }),
        ).resolves.toBe(true);

        expect(mocks.runHostCombine).toHaveBeenLastCalledWith(
            expect.objectContaining({
                imagePageWidthPoints: 595.276,
            }),
        );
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
        const { tryBuildOptimizedPdfWithNativeImageCombiner, tryWritePdfWithNativeImageCombiner } =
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
        expect(mocks.rm).toHaveBeenCalledWith('/tmp/output.pdf', { force: true });
    });
});
