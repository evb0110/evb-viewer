import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    broker: null as TJobBrokerModule.JobBroker | null,
    runDesktopQpdfWasm: vi.fn(),
    validatePdfStructureFromPath: vi.fn(),
}));

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        mainJobBroker: {
            run: <T>(request: TJobBrokerModule.IJobBrokerRequest, work: (context: TJobBrokerModule.IJobBrokerRunContext) => Promise<T>) =>
                mocks.broker!.run(request, work),
        },
    };
});
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: mocks.runDesktopQpdfWasm,
    resolveDesktopQpdfPath: () => '/mock/qpdf.wasm',
}));
vi.mock('@electron/features/documents/main/pdfConformancePathAnalysis', () => ({
    validatePdfStructureFromPath: mocks.validatePdfStructureFromPath,
}));

const {fingerprintFileWithUtilityProcess, validateDocumentSaveStagingFile} =
    await import('@electron/features/documents/main/fingerprintFileWithUtilityProcess');
const {verifyPdfTempFile} = await import('@electron/features/documents/main/verifyPdfTempFile');

describe('in-process document save fingerprinting and validation', () => {
    let dir: string;
    let pdfPath: string;
    const samplePdf = '%PDF-1.4\n1 0 obj <<>> endobj\n%%EOF\n';

    beforeEach(async () => {
        vi.resetAllMocks();
        const {JobBroker, MAIN_JOB_BROKER_INTERACTIVE_RESERVE, MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES} =
            await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
        mocks.broker = new JobBroker(
            {
                cpuTokens: 4,
                estimatedResidentBytes: 1024 * 1024 * 1024,
                nativeProcesses: 4,
                ioWeight: 8,
            },
            {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            },
        );
        dir = await mkdtemp(join(tmpdir(), 'evb-doc-save-inproc-'));
        pdfPath = join(dir, 'staged.pdf');
        await writeFile(pdfPath, samplePdf);
    });

    afterEach(async () => {
        await rm(dir, {
            recursive: true,
            force: true,
        });
    });

    it('fingerprints a file asynchronously in main under an interactive broker slot', async () => {
        const result = await fingerprintFileWithUtilityProcess(pdfPath);

        expect(result.bytes).toBe(Buffer.byteLength(samplePdf));
        expect(result.sha256).toMatch(/^[a-f0-9]{64}$/u);
        expect(result.contentFingerprint).toMatch(/^sha256-full-v1:[a-f0-9]{64}$/u);
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('rejects immediately without running when already aborted', async () => {
        const controller = new AbortController();
        controller.abort(new Error('save canceled before validation'));

        await expect(
            validateDocumentSaveStagingFile(
                {
                    type: 'validate',
                    sourcePath: pdfPath,
                    expectedBytes: Buffer.byteLength(samplePdf),
                    validationBinary: '/mock/qpdf',
                },
                {
                    timeoutMs: 1_000,
                    signal: controller.signal,
                },
            ),
        ).rejects.toThrow('save canceled before validation');
        expect(mocks.runDesktopQpdfWasm).not.toHaveBeenCalled();
    });

    it('validates a targeted save with an object between 256 KiB and 1 MiB and passes lease proof sink', async () => {
        const object = `<< /Payload (${'.'.repeat(300 * 1024)}) >>`;
        mocks.runDesktopQpdfWasm.mockImplementation(async (command, options) => {
            if (command.command === 'check') {
                return {
                    exitCode: 3,
                    stdout: '',
                    stderr: '',
                };
            }
            expect(command).toEqual({
                command: 'inspect',
                inspect: {kind: 'object', inputPath: pdfPath, objectNumber: '1', generation: '0'},
            });
            expect(options).toMatchObject({
                wasmPath: '/mock/qpdf.wasm',
                timeoutMs: 60_000,
                maxStdoutBytes: 1024 * 1024,
                maxStderrBytes: 256 * 1024,
                brokerRun: {
                    lease: expect.objectContaining({token: expect.any(String)}),
                    onTerminationProof: expect.any(Function),
                },
            });
            return {
                exitCode: 0,
                stdout: object,
                stderr: '',
            };
        });

        const result = await verifyPdfTempFile(pdfPath, {
            changedObjectRefs: ['1 0 R'],
        });

        expect(result).toMatchObject({
            bytes: Buffer.byteLength(samplePdf),
            sha256: expect.stringMatching(/^[a-f0-9]{64}$/u),
        });
        expect(mocks.runDesktopQpdfWasm).toHaveBeenNthCalledWith(
            1,
            {command: 'check', inputPath: pdfPath},
            expect.objectContaining({allowedExitCodes: [0, 3], wasmPath: '/mock/qpdf.wasm'}),
        );
        expect(mocks.runDesktopQpdfWasm).toHaveBeenCalledTimes(2);
        expect(mocks.validatePdfStructureFromPath).not.toHaveBeenCalled();
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it.each(['check', 'inspect', 'both'])('requires strict PageOps validation if %s exceeds the WASM limit', async (failingCommand) => {
        mocks.runDesktopQpdfWasm.mockImplementation(async (command) => {
            if (failingCommand === 'both' || command.command === failingCommand) {
                throw Object.assign(new Error('qpdf stream limit'), {code: 'too-large'});
            }
            return {exitCode: 0, stdout: '<<>>', stderr: ''};
        });
        const request = {
            type: 'validate' as const,
            sourcePath: pdfPath,
            expectedBytes: Buffer.byteLength(samplePdf),
            validationBinary: '/override/qpdf.wasm',
            changedObjectRefs: ['1 0 R'],
        };
        const controller = new AbortController();
        await expect(validateDocumentSaveStagingFile(request, {signal: controller.signal, timeoutMs: 2_000})).resolves.toMatchObject({
            bytes: request.expectedBytes,
        });
        expect(mocks.validatePdfStructureFromPath).toHaveBeenCalledExactlyOnceWith(pdfPath, {
            strict: true,
            timeoutMs: 2_000,
            signal: expect.any(AbortSignal),
        });
        for (const [, options] of mocks.runDesktopQpdfWasm.mock.calls) {
            expect(options.wasmPath).toBe(request.validationBinary);
            expect(options.signal).toBe(mocks.validatePdfStructureFromPath.mock.calls[0]?.[1].signal);
        }

        const strictFailure = new Error('Strict PageOps found a malformed cross-reference');
        mocks.validatePdfStructureFromPath.mockRejectedValueOnce(strictFailure);
        await expect(validateDocumentSaveStagingFile(request, {timeoutMs: 2_000})).rejects.toBe(strictFailure);
    });

    it('rejects an ordinary qpdf failure without invoking the size-limit fallback', async () => {
        mocks.runDesktopQpdfWasm.mockRejectedValueOnce(new Error('qpdf reported an invalid trailer'));
        await expect(
            validateDocumentSaveStagingFile(
                {type: 'validate', sourcePath: pdfPath, expectedBytes: Buffer.byteLength(samplePdf), validationBinary: '/mock/qpdf.wasm'},
                {timeoutMs: 2_000},
            ),
        ).rejects.toThrow('PDF save staging file failed qpdf validation: qpdf reported an invalid trailer');
        expect(mocks.validatePdfStructureFromPath).not.toHaveBeenCalled();
    });

    it('retains the broker lease when native validation termination is unproven on cancellation', async () => {
        const failure = markUnprovenNativeTermination(new Error('native timeout'), 'qpdf still owns staged bytes');
        const started = Promise.withResolvers<AbortSignal | undefined>();
        const pending = Promise.withResolvers<{
            exitCode: number;
            stdout: string;
            stderr: string;
        }>();
        mocks.runDesktopQpdfWasm.mockImplementation((command, options) => {
            if (command.command === 'check') {
                return Promise.resolve({
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                });
            }
            options?.brokerRun?.onTerminationProof?.(Promise.resolve(false));
            started.resolve(options?.signal);
            return pending.promise;
        });

        const controller = new AbortController();
        const task = verifyPdfTempFile(pdfPath, {
            signal: controller.signal,
            changedObjectRefs: ['3 0 R'],
        });
        const signal = await started.promise;
        controller.abort(new Error('save canceled while qpdf was running'));
        expect(signal?.aborted).toBe(true);
        pending.reject(failure);

        const observed = await task.catch((error: unknown) => error);
        expect(observed).toBe(failure);
        expect(getUnprovenNativeTerminationDetail(observed)).toBe('qpdf still owns staged bytes');
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 1,
            used: {
                cpuTokens: 1,
                nativeProcesses: 1,
            },
        });
    });
});
