import {beforeEach, describe, expect, it, vi} from 'vitest';
import {
    ScanCleanupEngineError,
    type IScanCleanupEngineRequest,
    type IScanCleanupEngineResult,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    runScanCleanupEngineCall: vi.fn(),
    getScanCleanupEngineIdentity: vi.fn(),
    releaseScanCleanupEngineLeaseWorkers: vi.fn(),
    open: vi.fn(),
    readFile: vi.fn(),
    rm: vi.fn(),
    stat: vi.fn(),
    log: vi.fn(),
    decodeMetadata: vi.fn(),
}));

vi.mock('@electron/features/scan-cleanup/public/scanCleanupEngine', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/features/scan-cleanup/public/scanCleanupEngine')>();
    return {
        ...actual,
        runScanCleanupEngineCall: mocks.runScanCleanupEngineCall,
        getScanCleanupEngineIdentity: mocks.getScanCleanupEngineIdentity,
        releaseScanCleanupEngineLeaseWorkers: mocks.releaseScanCleanupEngineLeaseWorkers,
    };
});
vi.mock('fs/promises', () => ({
    open: mocks.open,
    stat: mocks.stat,
    readFile: mocks.readFile,
    rm: mocks.rm,
}));
vi.mock('@contracts/scan-cleanup/nativeArtifactCodecs', () => ({decodeNativeScanCleanupOutputMetadataJson: mocks.decodeMetadata}));

function makeEngineResult(outputPath: string, metadataJson = '{}', width = 2, height = 1): IScanCleanupEngineResult {
    return {
        variant: 'single',
        moduleSha256: 'a'.repeat(64),
        pageMetadataJson: '{}',
        detailsJson: '{}',
        outputs: [
            {
                outputIndex: 0,
                metadataJson,
                planes: [
                    {
                        role: 'composite',
                        kind: 'gray8',
                        encoding: 'pnm',
                        width,
                        height,
                        path: outputPath,
                        bytesWritten: 1024,
                    },
                ],
            },
        ],
        linearMemoryBytes: 64 * 1024 * 1024,
        timings: {
            totalMs: 12,
            ioReadMs: 1,
            wasmRunMs: 10,
            ioWriteMs: 1,
        },
    };
}

describe('tryPreprocessOcrImage', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.getScanCleanupEngineIdentity.mockResolvedValue({
            engine: 'wasm',
            modules: {single: 'a'.repeat(64), threads: null},
            runner: '1',
        });
        mocks.releaseScanCleanupEngineLeaseWorkers.mockResolvedValue(undefined);
        mocks.runScanCleanupEngineCall.mockImplementation(async (request: IScanCleanupEngineRequest) =>
            makeEngineResult(request.outputs?.[0]?.path ?? '/clean.pnm'),
        );
        mocks.stat.mockResolvedValue({size: 1024});
        mocks.readFile.mockResolvedValue('{}');
        mocks.rm.mockResolvedValue(undefined);
        mocks.decodeMetadata.mockReturnValue({inverseTransform: null});
    });

    it('refuses raw-input fallback when preprocessing termination is unproven', async () => {
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const failure = markUnprovenNativeTermination(new Error('timeout'), 'worker remains alive');
        mocks.runScanCleanupEngineCall.mockRejectedValueOnce(failure);
        await expect(tryPreprocessOcrImage('/raw.png', '/clean.png', mocks.log, new AbortController().signal)).rejects.toBe(failure);
    });

    it('keeps the 30-second preprocessing deadline and the raw-render diagnostic on timeout', async ({onTestFinished}) => {
        vi.useFakeTimers();
        onTestFinished(() => {
            vi.useRealTimers();
        });
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const onDiagnostic = vi.fn();
        mocks.runScanCleanupEngineCall.mockImplementationOnce(
            (_request, {timeoutMs}: {timeoutMs: number}) =>
                new Promise((_resolve, reject) => setTimeout(() => reject(new Error('cleanup timed out')), timeoutMs)),
        );
        const pending = tryPreprocessOcrImage('/raw.png', '/clean.pnm', mocks.log, new AbortController().signal, onDiagnostic);
        await vi.advanceTimersByTimeAsync(29_999);
        expect(mocks.runScanCleanupEngineCall).toHaveBeenCalledWith(expect.anything(), expect.objectContaining({timeoutMs: 30_000}));
        expect(onDiagnostic).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        await expect(pending).resolves.toEqual({path: '/raw.png'});
        expect(onDiagnostic).toHaveBeenCalledExactlyOnceWith({
            code: 'OCR_PREPROCESSING_FAILED',
            severity: 'warning',
            message: 'OCR preprocessing failed; using raw page render',
        });
    });

    it('returns the inverse transform for same-size deskew output', async () => {
        const inverseTransform = {
            matrix: [
                [1, 0, -12],
                [0, 1, 8],
                [0, 0, 1],
            ],
        };
        mocks.decodeMetadata.mockReturnValue({inverseTransform});
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');

        await expect(tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, new AbortController().signal)).resolves.toEqual({
            path: '/tmp/clean.pnm',
            inverseTransform,
            variant: 'single',
        });
    });

    it('falls back before recognition when geometry metadata is singular', async () => {
        mocks.decodeMetadata.mockReturnValue({
            inverseTransform: {
                matrix: [
                    [1, 0, 0],
                    [0, 0, 0],
                    [0, 0, 1],
                ],
            },
        });
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const onDiagnostic = vi.fn();

        await expect(
            tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, new AbortController().signal, onDiagnostic),
        ).resolves.toEqual({path: '/tmp/raw.png'});
        expect(mocks.log).toHaveBeenCalledWith('warn', expect.stringContaining('metadata is unusable'));
        expect(onDiagnostic).toHaveBeenCalledTimes(1);
        expect(onDiagnostic).toHaveBeenCalledWith(expect.objectContaining({code: 'OCR_PREPROCESSING_FAILED'}));
    });

    it('uses raw render with OCR_PREPROCESSING_UNAVAILABLE when the Wasm module identity is unavailable or fails integrity check', async () => {
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        mocks.getScanCleanupEngineIdentity.mockResolvedValueOnce(null);
        const onDiagnostic = vi.fn();
        await expect(
            tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, new AbortController().signal, onDiagnostic),
        ).resolves.toEqual({path: '/tmp/raw.png'});
        expect(mocks.runScanCleanupEngineCall).not.toHaveBeenCalled();
        expect(onDiagnostic).toHaveBeenCalledWith(expect.objectContaining({code: 'OCR_PREPROCESSING_UNAVAILABLE'}));

        onDiagnostic.mockClear();
        mocks.runScanCleanupEngineCall.mockRejectedValueOnce(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'digest mismatch'));
        await expect(
            tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, new AbortController().signal, onDiagnostic),
        ).resolves.toEqual({path: '/tmp/raw.png'});
        expect(onDiagnostic).toHaveBeenCalledWith(expect.objectContaining({code: 'OCR_PREPROCESSING_UNAVAILABLE'}));
    });

    it('falls back to raw render with OCR_PREPROCESSING_GEOMETRY_CHANGED when cleaned dimensions differ (K3)', async () => {
        const renderedPpm = Buffer.from('P6\n100 200\n255\n', 'ascii');
        const wrongSizedPgm = Buffer.from('P5\n99 200\n255\n', 'ascii');
        mocks.open.mockImplementation(async (path: string) => {
            const source = path.endsWith('-clean.pnm') ? wrongSizedPgm : renderedPpm;
            return {
                read: async (buffer: Buffer, offset: number, length: number, position: number) => {
                    const bytesRead = source.copy(buffer, offset, position, Math.min(source.length, position + length));
                    return {bytesRead};
                },
                close: async () => undefined,
            };
        });
        const {prepareOcrPageRasterFile} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const result = await prepareOcrPageRasterFile({
            renderedPath: '/tmp/page-geom.ppm',
            pageNumber: 1,
            dpi: 300,
            cleanupMode: 'clean',
            log: mocks.log,
            signal: new AbortController().signal,
        });
        expect(result).toEqual({
            width: 100,
            height: 200,
            image: {kind: 'file', path: '/tmp/page-geom.ppm', width: 100, height: 200},
            diagnostic: expect.objectContaining({
                code: 'OCR_PREPROCESSING_GEOMETRY_CHANGED',
                pageNumber: 1,
            }),
        });
    });

    it('rejects a non-PNM rendered page with a typed error before preprocessing', async () => {
        const pngHeader = Buffer.from([
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 2, 0, 0, 0, 1,
        ]);
        mocks.open.mockResolvedValue({
            read: async (buffer: Buffer, offset: number, length: number, position: number) => {
                const bytesRead = pngHeader.copy(buffer, offset, position, Math.min(pngHeader.length, position + length));
                return {bytesRead};
            },
            close: async () => undefined,
        });
        mocks.readFile.mockResolvedValue(pngHeader);
        const {prepareOcrPageRaster, prepareOcrPageRasterFile} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const {OcrRasterFormatError} = await import('@electron/features/ocr/main/ocrEngineImage');
        const input = {
            renderedPath: '/tmp/page.png',
            pageNumber: 1,
            dpi: 300,
            log: mocks.log,
            signal: new AbortController().signal,
        };

        await expect(prepareOcrPageRasterFile({...input, cleanupMode: 'clean'})).rejects.toBeInstanceOf(OcrRasterFormatError);
        await expect(prepareOcrPageRaster({...input, cleanupMode: undefined})).rejects.toMatchObject({
            code: 'OCR_RASTER_NOT_PNM',
            path: '/tmp/page.png',
        });
        expect(mocks.runScanCleanupEngineCall).not.toHaveBeenCalled();
    });

    it('propagates preprocessing aborts instead of falling back', async () => {
        const abortError = new DOMException('aborted', 'AbortError');
        mocks.runScanCleanupEngineCall.mockRejectedValue(abortError);
        const controller = new AbortController();
        controller.abort(abortError);
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');

        const onDiagnostic = vi.fn();
        await expect(tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, controller.signal, onDiagnostic)).rejects.toBe(
            abortError,
        );
        expect(onDiagnostic).not.toHaveBeenCalled();
    });
});
