import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import type * as TNodeFsPromises from 'node:fs/promises';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type * as TPdfCore from '@pdf-core';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

import {beforeEach, describe, expect, it, vi} from 'vitest';

const mocks = vi.hoisted(() => {
    const broker = {current: null as TJobBrokerModule.JobBroker | null};
    const loggerWarn = vi.fn();
    const runNativeToolCommand = vi.fn();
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
        return {bytesRead};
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
        runNativeToolCommand,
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
    const {JobBroker} = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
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
    const MockPDFName = {of: (name: string) => name};

    return {
        PDFDict: MockPDFDict,
        PDFDocument: {load: mocks.load},
        PDFName: MockPDFName,
    };
});

vi.mock('electron', () => ({app: {getPath: vi.fn(() => '/tmp')}}));

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({
    runNativeToolCommand: async (...args: unknown[]) => {
        const result = (await mocks.runNativeToolCommand(...args)) as {stdout: string} | undefined;
        return (args[1] as string[])[0] === 'pdf-conformance'
            ? {
                  ...result,
                  stdout: mocks.readFacts(),
              }
            : result;
    },
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: (command: TQpdfCommand, options?: unknown) => mocks.runNativeToolCommand('/mock/qpdf', command, options),
}));
vi.mock('@electron/features/page-ops/main/resolveNativePageOpsPath', () => ({resolveNativePageOpsPath: () => '/mock/page-ops'}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        warn: mocks.loggerWarn,
        error: vi.fn(),
        debug: vi.fn(),
        info: vi.fn(),
    }),
}));

const {analyzePdfConformanceFile, validatePdfFile, validatePdfFileForOpening, validatePdfFileForSave} =
    await import('@electron/features/documents/main/pdfConformance');
const {analyzePdfConformancePath: analyzePdfConformanceFileDirect} =
    await import('@electron/features/documents/main/pdfConformancePathAnalysis');

function createNativeStructuralFacts(
    options: {
        signed?: boolean;
        encrypted?: boolean;
        tagged?: boolean;
        acroForm?: boolean;
        xfa?: boolean;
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
            needsRendering: options.needsRendering === undefined ? false : options.needsRendering,
            ...(includePdfaLevel ? {pdfaLevel, pdfaMetadataReason} : {}),
        }),
        'utf8',
    );
}

describe('analyzePdfConformanceFile', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runNativeToolCommand.mockResolvedValue({
            stdout: '',
            stderr: '',
            exitCode: 0,
        });
        mocks.setRangeBytes(Buffer.from('%PDF-1.7\n', 'latin1'));
        mocks.stat.mockResolvedValue({
            isFile: () => true,
            size: 9,
        });
        mocks.setFactsBytes(createNativeStructuralFacts({includePdfaLevel: true}));
    });

    it('runs conformance analysis directly in main under a job-broker lease', async () => {
        const result = await analyzePdfConformanceFile('/tmp/input.pdf');

        expect(result).toEqual({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            pdfaLevel: null,
            hasAcroForm: false,
            hasXfa: false,
            needsRendering: false,
            canIncrementalSave: true,
            saveRestrictions: [],
        });
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/page-ops',
            ['pdf-conformance', '--input', '/tmp/input.pdf'],
            expect.objectContaining({
                brokerRun: expect.objectContaining({
                    lease: expect.objectContaining({token: expect.any(String)}),
                    onTerminationProof: expect.any(Function),
                }),
            }),
        );
        expect(mocks.open).not.toHaveBeenCalled();
        expect(mocks.rangeRead).not.toHaveBeenCalled();
        expect(mocks.loggerWarn).not.toHaveBeenCalled();
    });

    it('surfaces native failures with a warning log', async () => {
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('native conformance failed'));

        await expect(analyzePdfConformanceFile('/tmp/runtime-failure.pdf')).rejects.toThrow('native conformance failed');

        expect(mocks.loggerWarn).toHaveBeenCalledTimes(1);
    });

    it('stays quiet when canceled via AbortSignal', async () => {
        const controller = new AbortController();
        controller.abort(new DOMException('canceled', 'AbortError'));

        await expect(analyzePdfConformanceFile('/tmp/canceled.pdf', {signal: controller.signal})).rejects.toThrow('canceled');

        expect(mocks.loggerWarn).not.toHaveBeenCalled();
    });

    it('admits conformance analysis on a 2-core 4 GiB low-tier broker capacity', async () => {
        const {JobBroker, resolveMainJobBrokerCapacity} = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
        mocks.broker.current = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * 1024 ** 3,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
        );

        const result = await analyzePdfConformanceFile('/tmp/low-tier.pdf');
        expect(result.canIncrementalSave).toBe(true);
    });

    it('bounds broker admission wait with timeoutMs so conformance preflight cannot stall indefinitely', async () => {
        const blocker = await mocks.broker.current!.acquire({
            ownerId: 'occupant',
            kind: 'occupant',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        try {
            await expect(analyzePdfConformanceFile('/tmp/blocked.pdf', {timeoutMs: 25})).rejects.toThrow(
                'PDF conformance analysis timed out after 25ms',
            );
            expect(mocks.broker.current!.getSnapshot().queued).toBe(0);
        } finally {
            blocker.release();
        }
    });
});

describe('analyzePdfConformanceFileDirect', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runNativeToolCommand.mockResolvedValue({
            stdout: '',
            stderr: '',
            exitCode: 0,
        });
        mocks.setFactsBytes(createNativeStructuralFacts({includePdfaLevel: true}));
        mocks.setRangeBytes(Buffer.from('%PDF-1.7\n', 'latin1'));
        mocks.stat.mockResolvedValue({
            isFile: () => true,
            size: 9,
        });
    });

    it('reads authoritative structural facts including catalog XMP without main-process file reads', async () => {
        mocks.setFactsBytes(createNativeStructuralFacts({encrypted: true, pdfaLevel: 'PDF/A-2B'}));

        const result = await analyzePdfConformanceFileDirect('/tmp/partial.pdf');

        expect(result).toMatchObject({
            isSigned: false,
            isEncrypted: true,
            pdfaLevel: 'PDF/A-2B',
            canIncrementalSave: false,
        });
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/page-ops',
            ['pdf-conformance', '--input', '/tmp/partial.pdf'],
            expect.objectContaining({
                maxStdoutBytes: 64 * 1024,
                rejectOnStdoutTruncation: true,
            }),
        );
        expect(mocks.open).not.toHaveBeenCalled();
        expect(mocks.rangeRead).not.toHaveBeenCalled();
    });

    it('omits --with-markers when markerEvidence is structural-only', async () => {
        mocks.setFactsBytes(createNativeStructuralFacts({encrypted: false}));

        const result = await analyzePdfConformanceFileDirect('/tmp/structural-only.pdf', {
            markerEvidence: 'structural-only',
        });

        expect(result).toMatchObject({
            isSigned: false,
            isEncrypted: false,
            pdfaLevel: null,
            canIncrementalSave: true,
        });
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/page-ops',
            ['pdf-conformance', '--input', '/tmp/structural-only.pdf'],
            expect.any(Object),
        );
        expect(mocks.open).not.toHaveBeenCalled();
    });

    it('fails closed if full-marker native output omits pdfaLevel', async () => {
        mocks.setFactsBytes(createNativeStructuralFacts({includePdfaLevel: false}));

        await expect(analyzePdfConformanceFileDirect('/tmp/missing-pdfa-field.pdf')).rejects.toMatchObject({
            name: 'PdfConformanceCapabilityError',
            code: 'native-failure',
        });
    });

    it('retains tagged, AcroForm, XFA, /NeedsRendering, and save restriction semantics', async () => {
        mocks.setFactsBytes(
            createNativeStructuralFacts({
                tagged: true,
                acroForm: true,
                xfa: true,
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
            needsRendering: true,
            canIncrementalSave: false,
            saveRestrictions: [
                'xfa_forms_are_not_supported_for_rewrite',
                'tagged_pdf_requires_structure_preservation',
                'incremental_save_not_supported',
            ],
        });
    });

    it('analyzes a large path in Rust without main-process JS range reads', async () => {
        mocks.setFactsBytes(createNativeStructuralFacts({pdfaLevel: 'PDF/A-3U'}));

        const result = await analyzePdfConformanceFileDirect('/tmp/sparse-2gib.pdf');

        expect(result.canIncrementalSave).toBe(true);
        expect(result.pdfaLevel).toBe('PDF/A-3U');
        expect(mocks.open).not.toHaveBeenCalled();
        expect(mocks.rangeRead).not.toHaveBeenCalled();
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/page-ops',
            ['pdf-conformance', '--input', '/tmp/sparse-2gib.pdf'],
            expect.objectContaining({
                maxStdoutBytes: 64 * 1024,
                rejectOnStdoutTruncation: true,
            }),
        );
    });

    it('fails with a typed capability error when qpdf structure is unavailable', async () => {
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('qpdf unavailable'));

        await expect(analyzePdfConformanceFileDirect('/tmp/unavailable.pdf')).rejects.toMatchObject({
            name: 'PdfConformanceCapabilityError',
            code: 'native-failure',
        });
        expect(mocks.open).not.toHaveBeenCalled();
    });

    it('threads active parent brokerRun into qpdf conformance-repair after corrupt-xref', async () => {
        const corruptXrefError = Object.assign(new Error('corrupt xref table'), {code: 'corrupt-xref'});
        mocks.runNativeToolCommand
            .mockRejectedValueOnce(corruptXrefError)
            .mockResolvedValueOnce({stdout: '', stderr: '', exitCode: 0})
            .mockResolvedValueOnce({stdout: '', stderr: '', exitCode: 0});
        mocks.setFactsBytes(createNativeStructuralFacts({signed: true}));

        const result = await analyzePdfConformanceFile('/tmp/corrupt-xref.pdf', {markerEvidence: 'structural-only'});

        expect(result.isSigned).toBe(true);
        expect(mocks.runNativeToolCommand).toHaveBeenNthCalledWith(
            2,
            '/mock/qpdf',
            {command: 'conformance-repair', inputPath: '/tmp/corrupt-xref.pdf', outputPath: expect.stringContaining('repaired.pdf')},
            expect.objectContaining({
                commandLabel: 'qpdf(conformance-repair)',
                brokerRun: expect.objectContaining({
                    lease: expect.objectContaining({token: expect.any(String)}),
                    onTerminationProof: expect.any(Function),
                }),
            }),
        );
    });

    it('consumes authoritative structural facts from repaired output after qpdf corrupt-xref repair without merging raw markers', async () => {
        const corruptXrefError = Object.assign(new Error('corrupt xref table'), {code: 'corrupt-xref'});
        mocks.runNativeToolCommand
            .mockRejectedValueOnce(corruptXrefError)
            .mockResolvedValueOnce({stdout: '', stderr: '', exitCode: 0})
            .mockResolvedValueOnce({stdout: '', stderr: '', exitCode: 0});
        mocks.setFactsBytes(createNativeStructuralFacts({signed: false, encrypted: false, pdfaLevel: 'PDF/A-2B'}));

        const result = await analyzePdfConformanceFileDirect('/tmp/corrupt-with-comment-markers.pdf');

        expect(result.isEncrypted).toBe(false);
        expect(result.pdfaLevel).toBe('PDF/A-2B');
        expect(mocks.runNativeToolCommand).toHaveBeenCalledTimes(3);
        expect(mocks.runNativeToolCommand).toHaveBeenNthCalledWith(
            3,
            '/mock/page-ops',
            ['pdf-conformance', '--input', expect.stringContaining('repaired.pdf')],
            expect.any(Object),
        );
        expect(mocks.open).not.toHaveBeenCalled();
    });
});

describe('validatePdfFile', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runNativeToolCommand.mockResolvedValue({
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

    it('uses qpdf validation when qpdf completes', async () => {
        mocks.runNativeToolCommand.mockResolvedValueOnce({
            stdout: 'checking /tmp/input.pdf\nwarning: repaired xref',
            stderr: '',
            exitCode: 0,
        });

        const result = await validatePdfFile('/tmp/input.pdf');

        expect(result).toEqual({
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: ['warning: repaired xref'],
        });
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/qpdf',
            {command: 'check', inputPath: '/tmp/input.pdf'},
            {
                timeoutMs: 30_000,
                allowedExitCodes: [0, 3],
                commandLabel: 'qpdf(validate-pdf)',
            },
        );
        expect(mocks.open).not.toHaveBeenCalled();
    });

    it('scales qpdf validation time for a legitimate large PDF', async () => {
        mocks.stat.mockResolvedValueOnce({
            isFile: () => true,
            size: 1024 * 1024 * 1024,
        });

        await validatePdfFile('/tmp/large.pdf');

        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/qpdf',
            {command: 'check', inputPath: '/tmp/large.pdf'},
            expect.objectContaining({timeoutMs: 90_000}),
        );
    });

    it('accepts a qpdf timeout when structural fallback can load the PDF', async () => {
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('qpdf(validate-pdf) timed out after 30000ms'));
        mocks.setFactsBytes(createNativeStructuralFacts());

        const result = await validatePdfFile('/tmp/slow.pdf');

        expect(result).toEqual({
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: ['qpdf validation timed out after 30000ms; fallback PDF structure validation succeeded.'],
        });
        expect(mocks.runNativeToolCommand).toHaveBeenCalledTimes(2);
        expect(mocks.runNativeToolCommand).toHaveBeenLastCalledWith(
            '/mock/page-ops',
            ['pdf-conformance', '--input', '/tmp/slow.pdf'],
            expect.objectContaining({
                maxStdoutBytes: 64 * 1024,
                timeoutMs: 10 * 60 * 1000,
            }),
        );
        expect(mocks.loggerWarn).toHaveBeenCalledOnce();
    });

    it('keeps a qpdf timeout invalid when structural fallback cannot load the PDF', async () => {
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('qpdf(validate-pdf) timed out after 30000ms'));
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('bad xref'));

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

    it('keeps structural timeout fallback available for a large path', async () => {
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('qpdf(validate-pdf) timed out after 30000ms'));
        mocks.stat.mockResolvedValueOnce({
            isFile: () => true,
            size: 2 * 1024 * 1024 * 1024 + 1,
        });
        mocks.setFactsBytes(createNativeStructuralFacts());

        const result = await validatePdfFile('/tmp/oversized.pdf');

        expect(result).toEqual({
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: ['qpdf validation timed out after 155000ms; fallback PDF structure validation succeeded.'],
        });
        expect(mocks.rangeRead).not.toHaveBeenCalled();
        expect(mocks.runNativeToolCommand).toHaveBeenCalledTimes(2);
    });
});

describe('validatePdfFileForOpening', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runNativeToolCommand.mockResolvedValue({
            stdout: '882\n',
            stderr: '',
            exitCode: 0,
        });
    });

    it('uses the bounded page-tree check instead of the whole-file qpdf scan', async () => {
        const result = await validatePdfFileForOpening('/tmp/large.pdf');

        expect(result).toEqual({
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: [],
        });
        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/qpdf',
            {command: 'page-count', inputPath: '/tmp/large.pdf'},
            {
                timeoutMs: 10_000,
                allowedExitCodes: [0, 3],
                commandLabel: 'qpdf(validate-pdf-opening)',
            },
        );
        expect(mocks.runNativeToolCommand).not.toHaveBeenCalledWith(
            '/mock/qpdf',
            expect.objectContaining({command: 'check'}),
            expect.anything(),
        );
    });

    it('rejects a zero-page PDF with a typed no-pages refusal on opening', async () => {
        mocks.runNativeToolCommand.mockResolvedValueOnce({
            stdout: '0\n',
            stderr: '',
            exitCode: 0,
        });

        await expect(validatePdfFileForOpening('/tmp/zero-pages.pdf')).rejects.toMatchObject({
            code: 'no-pages',
            message: expect.stringContaining('"code":"no-pages"'),
        });
    });

    it('rejects a malformed page count', async () => {
        mocks.runNativeToolCommand.mockResolvedValueOnce({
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

    it('rejects a non-canonical page count', async () => {
        mocks.runNativeToolCommand.mockResolvedValueOnce({
            stdout: '00882\n',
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
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('damaged xref table'));

        await expect(validatePdfFileForOpening('/tmp/broken.pdf')).resolves.toEqual({
            isValid: false,
            tool: 'qpdf',
            errors: ['damaged xref table'],
            warnings: [],
        });
    });
});

describe('validatePdfFileForSave', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runNativeToolCommand.mockResolvedValue({
            stdout: '882\n',
            stderr: '',
            exitCode: 0,
        });
    });

    it('reports a distinct zero-page error for save validation', async () => {
        mocks.runNativeToolCommand.mockResolvedValueOnce({
            stdout: '0\n',
            stderr: '',
            exitCode: 0,
        });

        await expect(validatePdfFileForSave('/tmp/zero-pages.pdf')).resolves.toEqual({
            isValid: false,
            tool: 'qpdf',
            errors: ['PDF has no pages'],
            warnings: [],
        });
    });

    it('uses the structural page-tree check without a whole-file qpdf scan', async () => {
        await expect(validatePdfFileForSave('/tmp/large.pdf')).resolves.toMatchObject({
            isValid: true,
            tool: 'qpdf',
        });

        expect(mocks.runNativeToolCommand).toHaveBeenCalledWith(
            '/mock/qpdf',
            {command: 'page-count', inputPath: '/tmp/large.pdf'},
            expect.objectContaining({
                timeoutMs: 10_000,
                commandLabel: 'qpdf(validate-pdf-structure)',
            }),
        );
        expect(mocks.runNativeToolCommand).not.toHaveBeenCalledWith(
            '/mock/qpdf',
            expect.objectContaining({command: 'check'}),
            expect.anything(),
        );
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
            mocks.runNativeToolCommand.mockRejectedValueOnce(failure);
            await expect(validate('/tmp/input.pdf', {signal: controller.signal})).rejects.toBe(failure);
            expect(getUnprovenNativeTerminationDetail(failure)).toBe('native reader still owns its input');
        },
    );

    it('refuses fallback after a marked primary timeout', async () => {
        const failure = markUnprovenNativeTermination(
            new Error('qpdf(validate-pdf) timed out after 30000ms'),
            'primary qpdf tree remains alive',
        );
        mocks.runNativeToolCommand.mockRejectedValueOnce(failure);
        await expect(validatePdfFile('/tmp/input.pdf')).rejects.toBe(failure);
        expect(mocks.runNativeToolCommand).toHaveBeenCalledOnce();
    });

    it.each([validatePdfFileForOpening, validatePdfFileForSave, validatePdfFile])(
        'keeps completed validation failures invalid and current cancellation a refusal',
        async (validate) => {
            mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('damaged xref table'));
            await expect(validate('/tmp/input.pdf')).resolves.toMatchObject({
                isValid: false,
                errors: ['damaged xref table'],
            });
            const controller = new AbortController();
            const closed = new Error('Caller closed the document');
            controller.abort(closed);
            mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('damaged xref table'));
            await expect(validate('/tmp/input.pdf', {signal: controller.signal})).rejects.toBe(closed);
        },
    );

    it('preserves marked fallback failure instead of fulfilling an invalid result', async () => {
        const failure = markUnprovenNativeTermination(
            new Error('Native structure read did not settle'),
            'structural child tree remains alive',
        );
        mocks.runNativeToolCommand.mockRejectedValueOnce(new Error('qpdf(validate-pdf) timed out after 30000ms'));
        mocks.runNativeToolCommand.mockRejectedValueOnce(failure);
        await expect(validatePdfFile('/tmp/input.pdf')).rejects.toBe(failure);
        expect(getUnprovenNativeTerminationDetail(failure)).toBe('structural child tree remains alive');
    });

    it('preserves marked native termination failures directly through analyzePdfConformanceFile', async () => {
        const failure = markUnprovenNativeTermination(
            new Error('Native conformance read did not settle'),
            'native descendant may still hold PDF bytes',
        );
        mocks.runNativeToolCommand.mockRejectedValueOnce(failure);
        const observed = await analyzePdfConformanceFile('/tmp/input.pdf').catch((error: unknown) => error);
        expect(observed).toBe(failure);
        expect(getUnprovenNativeTerminationDetail(observed)).toBe('native descendant may still hold PDF bytes');
    });
});

// Real file opens and the main handler/read-lease owner, isolated from the direct-parser mocks above.
describe('conformance admission through the main handler', () => {
    async function mainHarness() {
        const fs = await vi.importActual<typeof TNodeFsPromises>('node:fs/promises');
        const {join} = await import('node:path');
        const {tmpdir} = await import('node:os');
        const {JobBroker} = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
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
            resolve: (result: {stdout: string; stderr: string; exitCode: number}) => void;
            reject: (error: unknown) => void;
            onTerminationProof?: (proof: Promise<boolean>) => void;
            signal?: AbortSignal;
        }> = [];
        vi.resetModules();
        vi.doMock('fs/promises', () => fs);
        vi.doMock('@electron/resources/jobBroker', () => ({mainJobBroker: broker}));
        vi.doMock('@electron/native-tools/runNativeToolCommand', () => ({
            runNativeToolCommand: (
                _command: string,
                _args: string[],
                options?: {
                    brokerRun?: {onTerminationProof?: (proof: Promise<boolean>) => void};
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
                        ...(terminationProof ? {onTerminationProof: terminationProof} : {}),
                        ...(options?.signal ? {signal: options.signal} : {}),
                    });
                }),
        }));
        vi.doMock('@electron/file-access/documentStore', () => ({
            getWorkingCopyBackingEntry: (path: string) => ({ref: path}),
            runWithWorkingCopyReadBacking: (path: string, read: (physicalPath: string) => Promise<unknown>) => read(path),
            statOpenDocument: () => ({size: 1, modifiedAt: 1}),
        }));
        vi.doMock('@electron/file-access/workingCopyQuarantine', () => ({quarantineWorkingCopy: vi.fn()}));
        vi.doMock('@electron/features/documents/main/documentFilePathResolution', () => ({
            resolveExistingReadablePdfPath: async (path: string) => path,
            assertWithinIpcReadBudget: vi.fn(),
            resolveExistingReadableDocumentOrImagePath: async (path: string) => path,
            resolveReadablePathSync: (path: string) => path,
        }));
        vi.doMock('@electron/operation-lifecycle/mainOperationLifecycle', () => ({
            registerMainOperation: (request: {workingCopyPath: string}) => {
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
        const {handleAnalyzePdfConformance} = await import('@electron/features/documents/main/documentPdfValidationHandlers');
        const profile = {
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            pdfaLevel: null,
            hasAcroForm: false,
            hasXfa: false,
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
            run: (path: string) => handleAnalyzePdfConformance({senderId: 13}, path),
            finish(index: number) {
                calls[index]!.resolve({
                    stdout: factsJson,
                    stderr: '',
                    exitCode: 0,
                });
            },
            async close() {
                for (const operation of operations.values()) {
                    operation.controller.abort(new Error('test cleanup'));
                }
                for (const name of [
                    'fs/promises',
                    '@electron/resources/jobBroker',
                    '@electron/native-tools/runNativeToolCommand',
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

    it('queues twelve distinct real-file reads, cancels one, and holds capacity through native termination proof', async () => {
        const h = await mainHarness();
        const blocker = await h.broker.acquire({
            ownerId: 'occupied',
            kind: 'test',
            priority: 'user',
            resources: h.resources,
        });
        const paths = await Promise.all(Array.from({length: 12}, (_, i) => h.fixture(i)));
        const tasks = paths.map((path) => h.run(path).catch((error: unknown) => error));
        try {
            await vi.waitFor(() => expect(h.calls.length > 0 || h.broker.getSnapshot().queued === 12).toBe(true));
            expect(h.calls).toHaveLength(0);
            expect(h.broker.getSnapshot().queued).toBe(12);
            h.operations.get(paths[11]!)!.controller.abort(new Error('working copy closed while queued'));
            expect(await tasks[11]).toBeInstanceOf(Error);
            expect(h.operations.get(paths[11]!)!.completed).toBe(true);
            expect(h.calls).toHaveLength(0);
            blocker.release();
            await vi.waitFor(() => expect(h.calls).toHaveLength(1));
            const fence = Promise.withResolvers<boolean>();
            h.calls[0]!.onTerminationProof?.(fence.promise);
            h.finish(0);
            await Promise.resolve();
            expect(h.broker.getSnapshot()).toMatchObject({
                active: 1,
                queued: 10,
                used: h.resources,
            });
            expect(h.calls).toHaveLength(1);
            fence.resolve(true);
            for (let i = 1; i < 11; i++) {
                await vi.waitFor(() => expect(h.calls).toHaveLength(i + 1));
                expect(h.active()).toBe(1);
                expect(h.broker.getSnapshot().used).toEqual(h.resources);
                h.finish(i);
            }
            const results = await Promise.all(tasks.slice(0, 11));
            expect(results).toEqual(Array.from({length: 11}, () => h.profile));
            expect(h.active()).toBe(0);
            expect(h.broker.getSnapshot()).toMatchObject({
                active: 0,
                queued: 0,
            });
        } finally {
            await h.close();
        }
    });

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
