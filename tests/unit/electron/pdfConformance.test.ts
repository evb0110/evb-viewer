import type { IPdfConformanceFactsWire } from '@contracts/pdfPageOpsWire.generated';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { TQpdfCommand } from '@pdf-core/qpdfCommands';
import type * as TNodeFsPromises from 'node:fs/promises';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type * as TPdfCore from '@pdf-core';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => {
    const broker = { current: null as TJobBrokerModule.JobBroker | null };
    const loggerWarn = vi.fn();
    const runDesktopPageOpsWasm = vi.fn();
    let rangeBytes: Buffer<ArrayBufferLike> = Buffer.from('%PDF-1.7\n', 'latin1');
    let factsBytes: Buffer<ArrayBufferLike> = Buffer.from(
        JSON.stringify({
            isEncrypted: false,
            isTagged: false,
            hasAcroForm: false,
            hasXfa: false,
        }),
        'utf8',
    );
    const setRangeBytes = (bytes: Buffer<ArrayBufferLike>) => {
        rangeBytes = bytes;
    };
    const setFactsBytes = (bytes: Buffer<ArrayBufferLike>) => {
        factsBytes = bytes;
    };
    const readBytes = async (
        source: Buffer,
        buffer: Buffer,
        bufferOffset: number,
        length: number,
        position: number | bigint | null,
        sparse = false,
    ) => {
        const sourceOffset = Number(position ?? 0);
        const bytesRead = sparse && sourceOffset >= source.length ? length : Math.min(length, Math.max(0, source.length - sourceOffset));
        if (bytesRead > 0) {
            buffer.fill(0, bufferOffset, bufferOffset + bytesRead);
            const copyStart = Math.min(sourceOffset, source.length);
            const copyEnd = Math.min(source.length, sourceOffset + bytesRead);
            if (copyEnd > copyStart) {
                source.copy(buffer, bufferOffset + copyStart - sourceOffset, copyStart, copyEnd);
            }
        }
        return { bytesRead };
    };
    const rangeRead = vi.fn(async (buffer: Buffer, bufferOffset: number, length: number, position: number | bigint | null) =>
        readBytes(rangeBytes, buffer, bufferOffset, length, position, true),
    );
    const close = vi.fn(async () => undefined);
    const open = vi.fn(async (_filePath: string) => ({
        read: rangeRead,
        close,
    }));
    const mkdtemp = vi.fn(async () => '/tmp/pdf-page-ops-facts');
    const writeFile = vi.fn(async () => undefined);
    const rm = vi.fn(async () => undefined);
    const load = vi.fn();
    const stat = vi.fn(async () => ({
        isFile: () => true,
        size: rangeBytes.length,
    }));

    return {
        broker,
        sparseMarkerResults: false,
        loggerWarn,
        runDesktopPageOpsWasm,
        rangeBytes,
        setRangeBytes,
        setFactsBytes,
        readFacts: () => factsBytes.toString('utf8'),
        rangeRead,
        close,
        open,
        mkdtemp,
        writeFile,
        rm,
        stat,
        load,
    };
});

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        mainJobBroker: {
            run: <T>(request: TJobBrokerModule.IJobBrokerRequest, work: (context: TJobBrokerModule.IJobBrokerRunContext) => Promise<T>) =>
                mocks.broker.current!.run(request, work),
        },
    };
});
beforeEach(async () => {
    const { JobBroker } = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
    mocks.broker.current = new JobBroker({
        cpuTokens: 1,
        estimatedResidentBytes: 512 * 1024 * 1024,
        nativeProcesses: 1,
        ioWeight: 1,
    });
});
vi.mock('@pdf-core', async (importOriginal) => {
    const actual = await importOriginal<typeof TPdfCore>();
    return {
        ...actual,
        hasPdfEncryptMarkersInPdfText: (text: string) => (mocks.sparseMarkerResults ? false : actual.hasPdfEncryptMarkersInPdfText(text)),
        detectPdfaLevelFromPdfText: (text: string) => (mocks.sparseMarkerResults ? null : actual.detectPdfaLevelFromPdfText(text)),
    };
});

vi.mock('fs/promises', () => ({
    open: mocks.open,
    mkdir: vi.fn(async () => undefined),
    lstat: vi.fn(async () => ({
        isDirectory: () => true,
        isFile: () => false,
        isSymbolicLink: () => false,
    })),
    realpath: vi.fn(async (filePath: string) => filePath),
    readFile: vi.fn(async () => ''),
    mkdtemp: mocks.mkdtemp,
    rm: mocks.rm,
    stat: mocks.stat,
    writeFile: mocks.writeFile,
}));

vi.mock('pdf-lib', () => {
    function MockPDFDict(this: unknown) {
        void this;
    }
    const MockPDFName = { of: (name: string) => name };

    return {
        PDFDict: MockPDFDict,
        PDFDocument: { load: mocks.load },
        PDFName: MockPDFName,
    };
});

vi.mock('electron', () => ({ app: { getPath: vi.fn(() => '/tmp') } }));

vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: async (path: string, request: TDesktopPageOpsRequest, options: unknown) => {
        await mocks.runDesktopPageOpsWasm(path, request, options);
        if (request.kind !== 'conformance') {
            throw new Error(`Unexpected PageOps request: ${request.kind}`);
        }
        return JSON.parse(mocks.readFacts());
    },
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: (command: TQpdfCommand, options?: unknown) => mocks.runDesktopPageOpsWasm('/mock/qpdf', command, options),
}));
vi.mock('@electron/features/page-ops/main/resolveNativePageOpsPath', () => ({ resolveNativePageOpsPath: () => '/mock/page-ops' }));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        warn: mocks.loggerWarn,
        error: vi.fn(),
        debug: vi.fn(),
        info: vi.fn(),
    }),
}));

const { validatePdfFile, validatePdfFileForOpening, validatePdfFileForSave } =
    await import('@electron/features/documents/main/pdfConformance');
const { analyzePdfConformancePath: analyzePdfConformanceFileDirect } =
    await import('@electron/features/documents/main/pdfConformancePathAnalysis');

function createNativeStructuralFacts(
    options: {
        signed?: boolean;
        encrypted?: boolean;
        tagged?: boolean;
        acroForm?: boolean;
        xfa?: boolean;
        fields?: boolean | null;
        needsRendering?: boolean | null;
        pdfaLevel?: string | null;
        pdfaMetadataReason?: 'present' | 'absent' | 'no-claim' | 'too-large' | 'malformed';
        includePdfaLevel?: boolean;
    } = {},
) {
    const includePdfaLevel = options.includePdfaLevel ?? true;
    const pdfaLevel = options.pdfaLevel ?? null;
    const pdfaMetadataReason = options.pdfaMetadataReason ?? (pdfaLevel ? 'present' : 'absent');
    return Buffer.from(
        JSON.stringify({
            isSigned: options.signed ?? false,
            isEncrypted: options.encrypted ?? false,
            isTagged: options.tagged ?? false,
            hasAcroForm: options.acroForm ?? false,
            hasXfa: options.xfa ?? false,
            hasAcroFormFields: options.fields === undefined ? false : options.fields,
            needsRendering: options.needsRendering === undefined ? false : options.needsRendering,
            ...(includePdfaLevel ? { pdfaLevel, pdfaMetadataReason } : {}),
        }),
        'utf8',
    );
}

describe('analyzePdfConformanceFileDirect', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runDesktopPageOpsWasm.mockResolvedValue({
            stdout: '',
            stderr: '',
            exitCode: 0,
        });
        mocks.setFactsBytes(createNativeStructuralFacts({ includePdfaLevel: true }));
        mocks.setRangeBytes(Buffer.from('%PDF-1.7\n', 'latin1'));
        mocks.stat.mockResolvedValue({
            isFile: () => true,
            size: 9,
        });
    });

    it('keeps marker reads disabled when markerEvidence is structural-only', async () => {
        mocks.setFactsBytes(createNativeStructuralFacts({ encrypted: false }));

        const result = await analyzePdfConformanceFileDirect('/tmp/structural-only.pdf', {
            markerEvidence: 'structural-only',
        });

        expect(result).toMatchObject({
            isSigned: false,
            isEncrypted: false,
            pdfaLevel: null,
            canIncrementalSave: true,
        });
        expect(mocks.runDesktopPageOpsWasm).toHaveBeenCalledWith(
            '/mock/page-ops',
            { kind: 'conformance', inputPath: '/tmp/structural-only.pdf' },
            expect.any(Object),
        );
        expect(mocks.open).not.toHaveBeenCalled();
    });

    it('retains tagged, AcroForm, XFA, /NeedsRendering, and save restriction semantics', async () => {
        mocks.setFactsBytes(
            createNativeStructuralFacts({
                tagged: true,
                acroForm: true,
                xfa: true,
                fields: true,
                needsRendering: true,
                pdfaLevel: null,
            }),
        );

        const result = await analyzePdfConformanceFileDirect('/tmp/forms.pdf');

        expect(result).toEqual({
            isSigned: false,
            isEncrypted: false,
            isTagged: true,
            pdfaLevel: null,
            hasAcroForm: true,
            hasXfa: true,
            hasAcroFormFields: true,
            needsRendering: true,
            canIncrementalSave: false,
            saveRestrictions: [
                'xfa_forms_are_not_supported_for_rewrite',
                'tagged_pdf_requires_structure_preservation',
                'incremental_save_not_supported',
            ],
        });
    });

    it('consumes authoritative structural facts from repaired output after qpdf corrupt-xref repair without merging raw markers', async () => {
        const corruptXrefError = Object.assign(new Error('corrupt xref table'), { code: 'corrupt-xref' });
        mocks.runDesktopPageOpsWasm
            .mockRejectedValueOnce(corruptXrefError)
            .mockResolvedValueOnce({ stdout: '', stderr: '', exitCode: 0 })
            .mockResolvedValueOnce({ stdout: '', stderr: '', exitCode: 0 });
        mocks.setFactsBytes(createNativeStructuralFacts({ signed: false, encrypted: false, pdfaLevel: 'PDF/A-2B' }));

        const result = await analyzePdfConformanceFileDirect('/tmp/corrupt-with-comment-markers.pdf');

        expect(result.isEncrypted).toBe(false);
        expect(result.pdfaLevel).toBe('PDF/A-2B');
        expect(mocks.runDesktopPageOpsWasm).toHaveBeenCalledTimes(3);
        expect(mocks.runDesktopPageOpsWasm).toHaveBeenNthCalledWith(
            3,
            '/mock/page-ops',
            { kind: 'conformance', inputPath: expect.stringContaining('repaired.pdf') },
            expect.any(Object),
        );
        expect(mocks.open).not.toHaveBeenCalled();
    });
});

describe('validatePdfFile', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runDesktopPageOpsWasm.mockResolvedValue({
            stdout: '',
            stderr: '',
            exitCode: 0,
        });
        mocks.setFactsBytes(createNativeStructuralFacts());
        mocks.stat.mockResolvedValue({
            isFile: () => true,
            size: 9,
        });
    });

    it('keeps a qpdf timeout invalid when structural fallback cannot load the PDF', async () => {
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(new Error('qpdf(validate-pdf) timed out after 30000ms'));
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(new Error('bad xref'));

        const result = await validatePdfFile('/tmp/broken.pdf');

        expect(result).toEqual({
            isValid: false,
            tool: 'qpdf',
            errors: [
                'qpdf(validate-pdf) timed out after 30000ms; fallback PDF structure validation failed: ' +
                    'Native PDF conformance structure was unavailable for "/tmp/broken.pdf": bad xref',
            ],
            warnings: [],
        });
    });
});

describe('validatePdfFileForOpening', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runDesktopPageOpsWasm.mockResolvedValue({
            stdout: '882\n',
            stderr: '',
            exitCode: 0,
        });
    });

    it('rejects a malformed page count', async () => {
        mocks.runDesktopPageOpsWasm.mockResolvedValueOnce({
            stdout: 'not-a-page-count\n',
            stderr: '',
            exitCode: 0,
        });

        await expect(validatePdfFileForOpening('/tmp/broken.pdf')).resolves.toEqual({
            isValid: false,
            tool: 'qpdf',
            errors: ['PDF structural validation returned an invalid page count'],
            warnings: [],
        });
    });

    it('keeps qpdf opening failures fail-closed', async () => {
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(new Error('damaged xref table'));

        await expect(validatePdfFileForOpening('/tmp/broken.pdf')).resolves.toEqual({
            isValid: false,
            tool: 'qpdf',
            errors: ['damaged xref table'],
            warnings: [],
        });
    });
});

describe('native reader termination refusal', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it.each([validatePdfFileForOpening, validatePdfFileForSave, validatePdfFile])(
        'preserves a marked validation failure before an aborted signal can replace it',
        async (validate) => {
            const failure = markUnprovenNativeTermination(new Error('Native read is not settled'), 'native reader still owns its input');
            const controller = new AbortController();
            controller.abort(new Error('Caller closed the document'));
            mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(failure);
            await expect(validate('/tmp/input.pdf', { signal: controller.signal })).rejects.toBe(failure);
            expect(getUnprovenNativeTerminationDetail(failure)).toBe('native reader still owns its input');
        },
    );

    it('refuses fallback after a marked primary timeout', async () => {
        const failure = markUnprovenNativeTermination(
            new Error('qpdf(validate-pdf) timed out after 30000ms'),
            'primary qpdf tree remains alive',
        );
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(failure);
        await expect(validatePdfFile('/tmp/input.pdf')).rejects.toBe(failure);
        expect(mocks.runDesktopPageOpsWasm).toHaveBeenCalledOnce();
    });
});

// Real file opens and the main handler/read-lease owner, isolated from the direct-parser mocks above.
describe('conformance admission through the main handler', () => {
    async function mainHarness() {
        const fs = await vi.importActual<typeof TNodeFsPromises>('node:fs/promises');
        const { join } = await import('node:path');
        const { tmpdir } = await import('node:os');
        const { JobBroker } = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
        const resources = {
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 1,
        };
        const broker = new JobBroker(resources);
        const directory = await fs.mkdtemp(join(tmpdir(), 'conformance-main-admission-'));
        const operations = new Map<
            string,
            {
                controller: AbortController;
                completed: boolean;
            }
        >();
        let activeCalls = 0;
        const calls: Array<{
            resolve: (result: IPdfConformanceFactsWire) => void;
            reject: (error: unknown) => void;
            onTerminationProof?: (proof: Promise<boolean>) => void;
            signal?: AbortSignal;
        }> = [];
        vi.resetModules();
        vi.doMock('fs/promises', () => fs);
        vi.doMock('@electron/resources/jobBroker', () => ({ mainJobBroker: broker }));
        vi.doMock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
            runDesktopPageOpsWasm: (
                _command: string,
                _request: TDesktopPageOpsRequest,
                options?: {
                    brokerRun?: { onTerminationProof?: (proof: Promise<boolean>) => void };
                    onTerminationProof?: (proof: Promise<boolean>) => void;
                    signal?: AbortSignal;
                },
            ) =>
                new Promise((resolve, reject) => {
                    const terminationProof = options?.brokerRun?.onTerminationProof ?? options?.onTerminationProof;
                    activeCalls += 1;
                    calls.push({
                        resolve: (value) => {
                            activeCalls -= 1;
                            resolve(value);
                        },
                        reject: (error) => {
                            activeCalls -= 1;
                            reject(error);
                        },
                        ...(terminationProof ? { onTerminationProof: terminationProof } : {}),
                        ...(options?.signal ? { signal: options.signal } : {}),
                    });
                }),
        }));
        vi.doMock('@electron/file-access/documentStore', () => ({
            getWorkingCopyBackingEntry: (path: string) => ({ ref: path }),
            runWithWorkingCopyReadBacking: (path: string, read: (physicalPath: string) => Promise<unknown>) => read(path),
            statOpenDocument: () => ({ size: 1, modifiedAt: 1 }),
        }));
        vi.doMock('@electron/file-access/workingCopyQuarantine', () => ({ quarantineWorkingCopy: vi.fn() }));
        vi.doMock('@electron/features/documents/main/documentFilePathResolution', () => ({
            resolveExistingReadablePdfPath: async (path: string) => path,
            assertWithinIpcReadBudget: vi.fn(),
            resolveExistingReadableDocumentOrImagePath: async (path: string) => path,
            resolveReadablePathSync: (path: string) => path,
        }));
        vi.doMock('@electron/operation-lifecycle/mainOperationLifecycle', () => ({
            registerMainOperation: (request: { workingCopyPath: string }) => {
                const operation = {
                    controller: new AbortController(),
                    completed: false,
                };
                operations.set(request.workingCopyPath, operation);
                return {
                    signal: operation.controller.signal,
                    complete: () => {
                        operation.completed = true;
                    },
                };
            },
        }));
        const { handleAnalyzePdfConformance } = await import('@electron/features/documents/main/documentPdfValidationHandlers');
        const profile = {
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            pdfaLevel: null,
            hasAcroForm: false,
            hasXfa: false,
            hasAcroFormFields: false,
            needsRendering: false,
            canIncrementalSave: true,
            saveRestrictions: [],
        };
        const factsJson = JSON.stringify({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            hasAcroForm: false,
            hasXfa: false,
            hasAcroFormFields: false,
            needsRendering: false,
            pdfaLevel: null,
            pdfaMetadataReason: 'absent',
        });
        return {
            broker,
            resources,
            calls,
            operations,
            profile,
            active: () => activeCalls,
            async fixture(index: number) {
                const path = join(directory, `source-${index}.pdf`);
                await fs.writeFile(path, '%PDF-1.4\n%%EOF\n');
                return path;
            },
            run: (path: string) => handleAnalyzePdfConformance({ senderId: 13 }, path),
            finish(index: number) {
                calls[index]!.resolve(JSON.parse(factsJson) as IPdfConformanceFactsWire);
            },
            async close() {
                for (const operation of operations.values()) {
                    operation.controller.abort(new Error('test cleanup'));
                }
                for (const name of [
                    'fs/promises',
                    '@electron/resources/jobBroker',
                    '@electron/native-tools/pdfPageOpsWorkerClient',
                    '@electron/file-access/documentStore',
                    '@electron/file-access/workingCopyQuarantine',
                    '@electron/features/documents/main/documentFilePathResolution',
                    '@electron/operation-lifecycle/mainOperationLifecycle',
                ]) {
                    vi.doUnmock(name);
                }
                vi.resetModules();
                await fs.rm(directory, {
                    recursive: true,
                    force: true,
                });
            },
        };
    }

    it.each(['unproven', 'proven-failure'] as const)(
        'keeps capacity only when native descendant settlement is unproven: %s',
        async (mode) => {
            const h = await mainHarness();
            const path = await h.fixture(0);
            const task = h.run(path).catch((error: unknown) => error);
            try {
                await vi.waitFor(() => expect(h.calls).toHaveLength(1));
                const call = h.calls[0]!;
                const error = new Error('native failure');
                if (mode === 'unproven') {
                    call.onTerminationProof?.(Promise.resolve(false));
                    call.reject(markUnprovenNativeTermination(error, 'native qpdf alive'));
                } else {
                    call.onTerminationProof?.(Promise.resolve(true));
                    call.reject(error);
                }
                const observed = await task;
                expect(observed).toBeInstanceOf(Error);
                const marked = mode === 'unproven';
                expect(getUnprovenNativeTerminationDetail(observed) !== undefined).toBe(marked);
                expect(h.broker.getSnapshot()).toMatchObject({
                    active: marked ? 1 : 0,
                    queued: 0,
                });
                if (marked) {
                    expect(h.broker.getSnapshot().used).toEqual(h.resources);
                }
                expect(h.active()).toBe(0);
            } finally {
                await h.close();
            }
        },
    );
});
