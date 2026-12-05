import {beforeEach, describe, expect, it, vi} from 'vitest';
import {JobBroker} from '@electron/resources/jobBroker';
import {OCR_PREPROCESS_BASE_RESIDENT_BYTES, OCR_PREPROCESS_BYTES_PER_PIXEL} from '@electron/features/ocr/main/ocrRuntimePolicy';
import {
    ScanCleanupEngineError,
    type IScanCleanupEngineCallOptions,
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

    it('runs Wasm scan cleanup with pinned pixel options and a 30s timeout', async () => {
        const {tryPreprocessOcrImage, OCR_PREPROCESS_TIMEOUT_MS} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const controller = new AbortController();

        await expect(
            tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, controller.signal, undefined, '/tmp/clean.json', 288),
        ).resolves.toEqual({path: '/tmp/clean.pnm', variant: 'single'});

        expect(mocks.runScanCleanupEngineCall).toHaveBeenCalledTimes(1);
        const [request, callOptions] = mocks.runScanCleanupEngineCall.mock.calls[0] as [
            IScanCleanupEngineRequest,
            IScanCleanupEngineCallOptions,
        ];
        expect(request.operation).toBe('render-page');
        expect(request.planesMode).toBe('raw');
        expect(request.attachments).toEqual([{role: 'input', path: '/tmp/raw.png'}]);
        expect(request.outputs).toEqual([{outputIndex: 0, role: 'composite', path: '/tmp/clean.pnm', encoding: 'pnm'}]);
        expect(callOptions).toMatchObject({
            cpuTokens: 1,
            exclusivePage: false,
            signal: controller.signal,
            timeoutMs: OCR_PREPROCESS_TIMEOUT_MS,
        });
        expect(callOptions.brokerRun).toBeDefined();

        // OCR input must stay reproducible while viewer-facing cleanup defaults
        // are tuned, so every pixel-affecting option is pinned at the call site.
        expect(JSON.parse(request.requestJson)).toEqual({
            sourcePageIndex: 0,
            canvasScope: 'page',
            renderMode: 'preview',
            options: {
                dpi: 288,
                sourceDpi: 288,
                requestedRenderDpi: 288,
                sourceHasBilevelLayer: false,
                binarization: 'auto',
                thickness: 0,
                normalizeIllumination: true,
                despeckle: true,
                despeckleLevel: 'normal',
                outputMode: 'bw',
                ocrMode: true,
                layout: 'auto',
                manualSplit: null,
                manualContentBoxes: {},
                manualZones: {
                    picture: [],
                    fill: [],
                },
                cropContent: true,
                matchPageSize: true,
                pageAlignment: 'top-center',
                placementOverrides: {},
                margins: {
                    leftMm: 5,
                    topMm: 5,
                    rightMm: 5,
                    bottomMm: 5,
                },
                experimental: {autoDewarp: false},
                rotationDegrees: 0,
                excluded: false,
                skipBlankPages: false,
                maxPixels: 160_000_000,
                maxDimensionPx: 40_000,
            },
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

    it('uses only polarity correction for preprocessing-off OCR', async () => {
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');

        await expect(
            tryPreprocessOcrImage(
                '/tmp/raw.png',
                '/tmp/polarity.pnm',
                mocks.log,
                new AbortController().signal,
                undefined,
                '/tmp/polarity.json',
                300,
                'polarity-only',
            ),
        ).resolves.toEqual({path: '/tmp/polarity.pnm', variant: 'single'});

        const [request] = mocks.runScanCleanupEngineCall.mock.calls[0] as [IScanCleanupEngineRequest];
        const parsed = JSON.parse(request.requestJson) as {options: Record<string, unknown>};
        expect(parsed.options).toMatchObject({
            ocrMode: true,
            ocrPolarityOnly: true,
            normalizeIllumination: false,
            despeckle: false,
            layout: 'force-single',
            cropContent: false,
            matchPageSize: false,
        });
        expect(parsed.options.margins).toEqual({
            leftMm: 0,
            topMm: 0,
            rightMm: 0,
            bottomMm: 0,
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

    it('falls back to raw render with OCR_PREPROCESSING_FAILED on engine timeout (K3)', async () => {
        mocks.runScanCleanupEngineCall.mockRejectedValueOnce(new Error('evb-scan-cleanup(render-page) timed out after 30000ms'));
        const onDiagnostic = vi.fn();
        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');

        await expect(
            tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, new AbortController().signal, onDiagnostic),
        ).resolves.toEqual({path: '/tmp/raw.png'});
        expect(onDiagnostic).toHaveBeenCalledWith(expect.objectContaining({code: 'OCR_PREPROCESSING_FAILED'}));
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

        await expect(tryPreprocessOcrImage('/tmp/raw.png', '/tmp/clean.pnm', mocks.log, controller.signal)).rejects.toBe(abortError);
    });

    it('reads only the PNM header of the rendered page in prepareOcrPageRaster when cleanup succeeds', async () => {
        const renderedPpm = Buffer.concat([Buffer.from('P6\n2 1\n255\n', 'ascii'), Buffer.from([10, 20, 30, 240, 240, 240])]);
        const cleanedPgm = Buffer.concat([Buffer.from('P5\n2 1\n255\n', 'ascii'), Buffer.from([0, 255])]);
        mocks.open.mockImplementation(async (path: string) => {
            const source = path === '/tmp/page-1.ppm' ? renderedPpm : cleanedPgm;
            return {
                read: async (buffer: Buffer, offset: number, length: number, position: number) => {
                    const bytesRead = source.copy(buffer, offset, position, Math.min(source.length, position + length));
                    return {bytesRead};
                },
                close: async () => undefined,
            };
        });
        mocks.readFile.mockImplementation(async (path: string) => {
            if (path === '/tmp/page-1.ppm-clean.pnm') {
                return cleanedPgm;
            }
            throw new Error(`Unexpected full readFile path: ${path}`);
        });
        const {prepareOcrPageRaster} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');

        const result = await prepareOcrPageRaster({
            renderedPath: '/tmp/page-1.ppm',
            pageNumber: 1,
            dpi: 300,
            cleanupMode: 'polarity-only',
            log: mocks.log,
            signal: new AbortController().signal,
        });

        const [request] = mocks.runScanCleanupEngineCall.mock.calls[0] as [IScanCleanupEngineRequest];
        expect(request.outputs?.[0]?.path).toBe('/tmp/page-1.ppm-clean.pnm');
        expect(result.width).toBe(2);
        expect(result.height).toBe(1);
        expect(Buffer.from(result.image)).toEqual(cleanedPgm);
        expect(mocks.readFile).not.toHaveBeenCalledWith('/tmp/page-1.ppm');
        expect(mocks.rm).toHaveBeenCalledWith('/tmp/page-1.ppm-clean.pnm', {force: true});
    });

    it('passes file paths without reading raster bodies in prepareOcrPageRasterFile', async () => {
        const renderedPpm = Buffer.from('P6\n2480 3508\n255\n', 'ascii');
        const cleanedPgm = Buffer.from('P5\n2480 3508\n255\n', 'ascii');
        mocks.open.mockImplementation(async (path: string) => {
            const source = path === '/tmp/page-2.ppm' ? renderedPpm : cleanedPgm;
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
            renderedPath: '/tmp/page-2.ppm',
            pageNumber: 2,
            dpi: 300,
            cleanupMode: 'clean',
            log: mocks.log,
            signal: new AbortController().signal,
        });

        expect(result).toEqual({
            width: 2480,
            height: 3508,
            image: {
                kind: 'file',
                path: '/tmp/page-2.ppm-clean.pnm',
                width: 2480,
                height: 3508,
            },
            preprocessVariant: 'single',
        });
        expect(mocks.readFile).not.toHaveBeenCalled();
        expect(mocks.rm).toHaveBeenCalledWith('/tmp/page-2.ppm', {force: true});
        expect(mocks.rm).not.toHaveBeenCalledWith('/tmp/page-2.ppm-clean.pnm', {force: true});
    });

    it('acquires a zero-native-process broker lease with min(tokens, 4) CPU tokens + exclusivePage=true for Host B clean and 1 token + exclusivePage=false for multi-lane/polarity', async () => {
        const MIB = 1024 * 1024;
        const GIB = 1024 * MIB;
        const width = 2_480;
        const height = 3_508;
        const renderedPpm = Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii');
        const cleanedPgm = Buffer.from(`P5\n${width} ${height}\n255\n`, 'ascii');
        mocks.open.mockImplementation(async (path: string) => {
            const source = path.endsWith('-clean.pnm') ? cleanedPgm : renderedPpm;
            return {
                read: async (buffer: Buffer, offset: number, length: number, position: number) => {
                    const bytesRead = source.copy(buffer, offset, position, Math.min(source.length, position + length));
                    return {bytesRead};
                },
                close: async () => undefined,
            };
        });

        const broker = new JobBroker({
            cpuTokens: 6,
            estimatedResidentBytes: 6 * GIB,
            nativeProcesses: 4,
            ioWeight: 4,
        });
        const observedClean: Array<{
            used: ReturnType<JobBroker['getSnapshot']>['used'];
            cpuTokens: number;
            exclusivePage: boolean;
            hasBrokerRun: boolean;
            leaseActive: boolean;
        }> = [];
        mocks.runScanCleanupEngineCall.mockImplementationOnce(
            async (request: IScanCleanupEngineRequest, options: IScanCleanupEngineCallOptions) => {
                observedClean.push({
                    used: broker.getSnapshot().used,
                    cpuTokens: options.cpuTokens,
                    exclusivePage: options.exclusivePage,
                    hasBrokerRun: options.brokerRun !== undefined,
                    leaseActive: broker.isRunningLease(options.brokerRun.lease),
                });
                return {
                    ...makeEngineResult(request.outputs![0]!.path, '{}', width, height),
                    variant: 'threads',
                };
            },
        );

        const {prepareOcrPageRasterFile} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const cleanResult = await prepareOcrPageRasterFile({
            renderedPath: '/tmp/page-clean.ppm',
            pageNumber: 1,
            dpi: 300,
            cleanupMode: 'clean',
            cleanupThreads: 6,
            broker,
            brokerOwnerId: 'ocr:job-clean',
            log: mocks.log,
            signal: new AbortController().signal,
        });

        expect(cleanResult.preprocessVariant).toBe('threads');
        expect(observedClean).toEqual([
            {
                used: {
                    cpuTokens: 4,
                    estimatedResidentBytes:
                        OCR_PREPROCESS_BASE_RESIDENT_BYTES + width * height * OCR_PREPROCESS_BYTES_PER_PIXEL.clean + 4 * 32 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
                cpuTokens: 4,
                exclusivePage: true,
                hasBrokerRun: true,
                leaseActive: true,
            },
        ]);
        expect(mocks.releaseScanCleanupEngineLeaseWorkers).toHaveBeenCalledTimes(1);
        expect(broker.getSnapshot().active).toBe(0);

        const observedPolarity: Array<{
            used: ReturnType<JobBroker['getSnapshot']>['used'];
            cpuTokens: number;
            exclusivePage: boolean;
        }> = [];
        mocks.runScanCleanupEngineCall.mockImplementationOnce(
            async (request: IScanCleanupEngineRequest, options: IScanCleanupEngineCallOptions) => {
                observedPolarity.push({
                    used: broker.getSnapshot().used,
                    cpuTokens: options.cpuTokens,
                    exclusivePage: options.exclusivePage,
                });
                return makeEngineResult(request.outputs![0]!.path, '{}', width, height);
            },
        );

        const polarityResult = await prepareOcrPageRasterFile({
            renderedPath: '/tmp/page-polarity.ppm',
            pageNumber: 2,
            dpi: 300,
            cleanupMode: 'polarity-only',
            cleanupThreads: 1,
            broker,
            brokerOwnerId: 'ocr:job-polarity',
            log: mocks.log,
            signal: new AbortController().signal,
        });

        expect(polarityResult.preprocessVariant).toBe('single');
        expect(observedPolarity).toEqual([
            {
                used: {
                    cpuTokens: 1,
                    estimatedResidentBytes:
                        OCR_PREPROCESS_BASE_RESIDENT_BYTES + width * height * OCR_PREPROCESS_BYTES_PER_PIXEL['polarity-only'],
                    nativeProcesses: 0,
                    ioWeight: 1,
                },
                cpuTokens: 1,
                exclusivePage: false,
            },
        ]);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('gives a queued invocation its full 30s timeout after admission and preprocesses a sub-100-DPI upsample twice (K3)', async () => {
        const renderedPpm = Buffer.from('P6\n100 100\n255\n', 'ascii');
        const cleanedPgm = Buffer.from('P5\n100 100\n255\n', 'ascii');
        mocks.open.mockImplementation(async (path: string) => {
            const source = path.endsWith('-clean.pnm') ? cleanedPgm : renderedPpm;
            return {
                read: async (buffer: Buffer, offset: number, length: number, position: number) => {
                    const bytesRead = source.copy(buffer, offset, position, Math.min(source.length, position + length));
                    return {bytesRead};
                },
                close: async () => undefined,
            };
        });

        const broker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 1,
        });
        const blockerLease = await broker.acquire({
            ownerId: 'blocker',
            kind: 'busy',
            priority: 'user',
            resources: {cpuTokens: 1, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 1},
        });

        let observedTimeoutMs: number | undefined;
        let dispatchedWhileBlocked = false;
        let blocked = true;
        mocks.runScanCleanupEngineCall.mockImplementationOnce(
            async (request: IScanCleanupEngineRequest, options: IScanCleanupEngineCallOptions) => {
                dispatchedWhileBlocked = blocked;
                observedTimeoutMs = options.timeoutMs;
                return makeEngineResult(request.outputs![0]!.path, '{}', 100, 100);
            },
        );

        const {prepareOcrPageRasterFile, OCR_PREPROCESS_TIMEOUT_MS} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        const queuedPreprocess = prepareOcrPageRasterFile({
            renderedPath: '/tmp/page-queued.ppm',
            pageNumber: 1,
            dpi: 300,
            cleanupMode: 'clean',
            broker,
            brokerOwnerId: 'ocr:queued',
            log: mocks.log,
            signal: new AbortController().signal,
        });
        await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
        expect(mocks.runScanCleanupEngineCall).not.toHaveBeenCalled();
        blocked = false;
        blockerLease.release();

        const queuedResult = await queuedPreprocess;
        expect(queuedResult.image.path).toBe('/tmp/page-queued.ppm-clean.pnm');
        expect(dispatchedWhileBlocked).toBe(false);
        expect(observedTimeoutMs).toBe(OCR_PREPROCESS_TIMEOUT_MS);

        // Sub-100-DPI upsample case: preprocess at 72 DPI then re-preprocess at 300 DPI without spurious timeout.
        const firstPass = await prepareOcrPageRasterFile({
            renderedPath: '/tmp/page-lowdpi-72.ppm',
            pageNumber: 2,
            dpi: 72,
            cleanupMode: 'clean',
            broker,
            brokerOwnerId: 'ocr:lowdpi',
            log: mocks.log,
            signal: new AbortController().signal,
        });
        const secondPass = await prepareOcrPageRasterFile({
            renderedPath: '/tmp/page-lowdpi-300.ppm',
            pageNumber: 2,
            dpi: 300,
            cleanupMode: 'clean',
            broker,
            brokerOwnerId: 'ocr:lowdpi',
            log: mocks.log,
            signal: new AbortController().signal,
        });
        expect(firstPass.diagnostic).toBeUndefined();
        expect(secondPass.diagnostic).toBeUndefined();
        expect(mocks.runScanCleanupEngineCall).toHaveBeenCalledTimes(3);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('falls back to raw raster with diagnostic on broker admission failure while still propagating aborts', async () => {
        const renderedPpm = Buffer.from('P6\n100 100\n255\n', 'ascii');
        mocks.open.mockResolvedValue({
            read: async (buffer: Buffer, offset: number, length: number, position: number) => {
                const bytesRead = renderedPpm.copy(buffer, offset, position, Math.min(renderedPpm.length, position + length));
                return {bytesRead};
            },
            close: async () => undefined,
        });

        const broker = new JobBroker(
            {
                cpuTokens: 1,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 1,
            },
            {maxQueuedJobs: 1},
        );
        const activeLease = await broker.acquire({
            ownerId: 'busy-owner',
            kind: 'busy',
            priority: 'user',
            resources: {cpuTokens: 1, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 1},
        });
        const queuedAbort = new AbortController();
        const queuedLease = broker.acquire({
            ownerId: 'queued-owner',
            kind: 'queued',
            priority: 'user',
            resources: {cpuTokens: 1, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 1},
            signal: queuedAbort.signal,
        });
        void queuedLease.catch(() => undefined);

        try {
            const {prepareOcrPageRasterFile} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
            const fallbackResult = await prepareOcrPageRasterFile({
                renderedPath: '/tmp/page-full-queue.ppm',
                pageNumber: 1,
                dpi: 300,
                cleanupMode: 'clean',
                cleanupThreads: 1,
                broker,
                brokerOwnerId: 'ocr:job-full',
                log: mocks.log,
                signal: new AbortController().signal,
            });
            expect(fallbackResult).toEqual({
                width: 100,
                height: 100,
                image: {kind: 'file', path: '/tmp/page-full-queue.ppm', width: 100, height: 100},
                diagnostic: expect.objectContaining({
                    code: 'OCR_PREPROCESSING_FAILED',
                    pageNumber: 1,
                }),
            });
            expect(mocks.runScanCleanupEngineCall).not.toHaveBeenCalled();

            // Aborting while waiting in the broker queue must propagate rather than falling back.
            queuedAbort.abort();
            const cancelController = new AbortController();
            const waitingPreprocess = prepareOcrPageRasterFile({
                renderedPath: '/tmp/page-aborted.ppm',
                pageNumber: 2,
                dpi: 300,
                cleanupMode: 'clean',
                cleanupThreads: 1,
                broker,
                brokerOwnerId: 'ocr:job-abort',
                log: mocks.log,
                signal: cancelController.signal,
            });
            await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
            cancelController.abort(new DOMException('canceled preprocess', 'AbortError'));
            await expect(waitingPreprocess).rejects.toMatchObject({name: 'AbortError'});
        } finally {
            queuedAbort.abort();
            activeLease.release();
        }
    });

    it('probes raster dimensions before acquiring a leaf broker lease when direct tryPreprocessOcrImage omits pixelCount (S11)', async () => {
        // 1,000 x 1,000 = 1,000,000 pixels (1 MP); D06 clean budget = 32 MiB + 1,000,000 * 40 = 73,554,432 B.
        const oneMpPgm = Buffer.concat([Buffer.from('P5\n1000 1000\n255\n', 'ascii'), Buffer.alloc(16, 255)]);
        mocks.stat.mockResolvedValue({
            isFile: () => true,
            size: oneMpPgm.length,
        });
        mocks.open.mockResolvedValue({
            read: async (buffer: Buffer, offset: number, length: number, position: number) => {
                const bytesRead = oneMpPgm.copy(buffer, offset, position, Math.min(oneMpPgm.length, position + length));
                return {bytesRead};
            },
            close: async () => undefined,
        });

        let observedReservedBytes = 0;
        let observedMemoryHintPixels: number | undefined;
        mocks.runScanCleanupEngineCall.mockImplementationOnce(
            async (request: IScanCleanupEngineRequest, options: IScanCleanupEngineCallOptions) => {
                observedReservedBytes = options.brokerRun.lease.resources.estimatedResidentBytes;
                observedMemoryHintPixels = request.memoryHint?.pixelCount;
                return makeEngineResult(request.outputs![0]!.path, '{}', 1000, 1000);
            },
        );

        const {tryPreprocessOcrImage} = await import('@electron/features/ocr/pipeline/tryPreprocessOcrImage');
        await expect(
            tryPreprocessOcrImage('/tmp/one-mp.pgm', '/tmp/one-mp-clean.pnm', mocks.log, new AbortController().signal),
        ).resolves.toEqual({
            path: '/tmp/one-mp-clean.pnm',
            variant: 'single',
        });

        const expectedD06Bytes = OCR_PREPROCESS_BASE_RESIDENT_BYTES + 1_000_000 * OCR_PREPROCESS_BYTES_PER_PIXEL.clean;
        expect(expectedD06Bytes).toBe(73_554_432);
        expect(observedReservedBytes).toBeGreaterThanOrEqual(73_554_432);
        expect(observedReservedBytes).toBe(expectedD06Bytes);
        expect(observedMemoryHintPixels).toBe(1_000_000);
    });
});
