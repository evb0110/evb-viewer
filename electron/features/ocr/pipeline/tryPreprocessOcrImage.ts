import {open, readFile, rm, stat} from 'fs/promises';
import {decode as decodePng} from 'fast-png';
import {requirePageNumber} from '@contracts/pageNumbers';
import {encodePnm, readPnmSize} from '@ocr-core/ppmRaster';
import type {IOcrPageRaster} from '@ocr-core/recognizeOcrPages';
import type {IOcrEngineImageFile} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import {resolveOcrPreprocessResources} from '@electron/features/ocr/main/ocrRuntimePolicy';
import type {TWorkerLog} from '@electron/features/ocr/pipeline/types';
import {
    getScanCleanupEngineIdentity,
    isScanCleanupEngineError,
    probeScanCleanupRasterPixelCount,
    releaseScanCleanupEngineLeaseWorkers,
    runScanCleanupEngineCall,
    SCAN_CLEANUP_ENGINE_MAX_THREADS,
    type IScanCleanupEngineRequest,
    type TScanCleanupEngineVariant,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {mainJobBroker, type IJobBrokerRunContext, type JobBroker} from '@electron/resources/jobBroker';
import {isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import type {IOcrDiagnostic} from '@contracts/electronApiOcr';
import {ocrAffineFromMatrix} from '@contracts/ocrStructuredPageLayer';
import {decodeNativeScanCleanupOutputMetadataJson} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import type {IScanCleanupPreviewAffine} from '@contracts/scan-cleanup/geometry';
import {
    createOcrPreprocessingGeometryDiagnostic,
    createOcrScanCleanupOptions,
    readOcrScanCleanupGeometry,
    type TOcrScanCleanupMode,
} from '@contracts/scan-cleanup/ocrPreprocessing';

export interface IOcrPreprocessedImage {
    path: string;
    inverseTransform?: IScanCleanupPreviewAffine;
    /** Which Wasm scan-cleanup host variant executed preprocessing (`'single'` or `'threads'`). */
    variant?: TScanCleanupEngineVariant;
}

export interface IPreparedOcrPageRaster<TImage> extends IOcrPageRaster<TImage> {
    /** Which Wasm scan-cleanup host variant executed preprocessing (`'single'` or `'threads'`). */
    preprocessVariant?: TScanCleanupEngineVariant;
}

export const OCR_PREPROCESS_TIMEOUT_MS = 30_000;

async function isNonEmptyFile(path: string) {
    try {
        return (await stat(path)).size > 0;
    } catch {
        return false;
    }
}

function parsePreprocessMetadataResult(
    outputPath: string,
    metadataJson: string,
    log: TWorkerLog,
    onDiagnostic?: (diagnostic: IOcrDiagnostic) => void,
): IOcrPreprocessedImage | null {
    try {
        const metadata = decodeNativeScanCleanupOutputMetadataJson(metadataJson);
        return {
            path: outputPath,
            ...readOcrScanCleanupGeometry(metadata),
        };
    } catch (error) {
        const message = `OCR preprocessing metadata is unusable; using raw page render: ${getErrorMessage(error)}`;
        log('warn', message);
        onDiagnostic?.({
            code: 'OCR_PREPROCESSING_FAILED',
            severity: 'warning',
            message,
        });
        return null;
    }
}

function emitUnavailableFallback(
    inputPath: string,
    log: TWorkerLog,
    onDiagnostic?: (diagnostic: IOcrDiagnostic) => void,
): IOcrPreprocessedImage {
    const message = 'OCR preprocessing requested, but scan cleanup is unavailable for this platform';
    log('warn', message);
    onDiagnostic?.({
        code: 'OCR_PREPROCESSING_UNAVAILABLE',
        severity: 'warning',
        message,
    });
    return {path: inputPath};
}

function emitFailedFallback(
    inputPath: string,
    log: TWorkerLog,
    onDiagnostic?: (diagnostic: IOcrDiagnostic) => void,
    warnMessage = 'OCR preprocessing failed; using raw page render',
): IOcrPreprocessedImage {
    log('warn', warnMessage);
    onDiagnostic?.({
        code: 'OCR_PREPROCESSING_FAILED',
        severity: 'warning',
        message: 'OCR preprocessing failed; using raw page render',
    });
    return {path: inputPath};
}

export async function tryPreprocessOcrImage(
    inputPath: string,
    outputPath: string,
    log: TWorkerLog,
    signal: AbortSignal,
    onDiagnostic?: (diagnostic: IOcrDiagnostic) => void,
    _metadataPath = `${outputPath}.json`,
    dpi = 300,
    mode: TOcrScanCleanupMode = 'clean',
    grantedCpuTokens?: number,
    brokerRun?: IJobBrokerRunContext,
    exclusivePage = false,
    pixelCount?: number,
): Promise<IOcrPreprocessedImage> {
    const identity = await getScanCleanupEngineIdentity();
    if (identity === null) {
        return emitUnavailableFallback(inputPath, log, onDiagnostic);
    }

    // When acquiring a leaf broker lease without caller-supplied pixel dimensions,
    // probe the raster header first so the reservation matches the D06/K7 formula.
    const resolvedPixelCount =
        pixelCount !== undefined
            ? pixelCount
            : brokerRun === undefined
              ? ((await probeScanCleanupRasterPixelCount(inputPath)) ?? undefined)
              : undefined;

    const request: IScanCleanupEngineRequest = {
        operation: 'render-page',
        planesMode: 'raw',
        requestJson: JSON.stringify({
            options: createOcrScanCleanupOptions(mode, dpi),
            sourcePageIndex: 0,
            canvasScope: 'page',
            renderMode: 'preview',
        }),
        attachments: [{role: 'input', path: inputPath}],
        outputs: [{outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm'}],
        ...(resolvedPixelCount === undefined ? {} : {memoryHint: {pixelCount: resolvedPixelCount, layeredFinalOutput: false}}),
    };

    const effectiveCpuTokens = Math.min(SCAN_CLEANUP_ENGINE_MAX_THREADS, Math.max(1, grantedCpuTokens ?? 1));
    const runWithActiveLease = (activeBrokerRun: IJobBrokerRunContext) =>
        runScanCleanupEngineCall(request, {
            brokerRun: activeBrokerRun,
            cpuTokens: effectiveCpuTokens,
            exclusivePage,
            signal,
            timeoutMs: OCR_PREPROCESS_TIMEOUT_MS,
        });

    try {
        const result =
            brokerRun !== undefined
                ? await runWithActiveLease(brokerRun)
                : await mainJobBroker.run(
                      {
                          ownerId: 'ocr:preprocess',
                          kind: 'ocr-preprocess',
                          priority: 'user',
                          resources: resolveOcrPreprocessResources({
                              pixelCount: resolvedPixelCount ?? 0,
                              mode,
                              cleanupThreads: effectiveCpuTokens,
                              capacity: mainJobBroker.getSnapshot().capacity,
                          }),
                          signal,
                      },
                      async (acquiredBrokerRun) => {
                          try {
                              return await runWithActiveLease(acquiredBrokerRun);
                          } finally {
                              await releaseScanCleanupEngineLeaseWorkers(acquiredBrokerRun);
                          }
                      },
                  );

        const [output, ...extraOutputs] = result.outputs;
        const singleComposite =
            output !== undefined && extraOutputs.length === 0 && output.planes.length === 1 && output.planes[0]?.role === 'composite';
        if (singleComposite && (await isNonEmptyFile(outputPath))) {
            const parsed = parsePreprocessMetadataResult(outputPath, output.metadataJson, log, onDiagnostic);
            if (parsed === null) {
                return {path: inputPath};
            }
            log(
                'debug',
                `OCR preprocessing completed via Wasm scan-cleanup variant=${result.variant} (cpuTokens=${effectiveCpuTokens}, exclusivePage=${exclusivePage})`,
            );
            return {
                ...parsed,
                variant: result.variant,
            };
        }
        return emitFailedFallback(inputPath, log, onDiagnostic, 'Wasm scan cleanup produced no usable image; using raw page render');
    } catch (error) {
        if (signal.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (isScanCleanupEngineError(error) && error.code === 'ENGINE_UNAVAILABLE') {
            return emitUnavailableFallback(inputPath, log, onDiagnostic);
        }
        return emitFailedFallback(
            inputPath,
            log,
            onDiagnostic,
            `Wasm scan cleanup failed; using raw page render: ${getErrorMessage(error)}`,
        );
    }
}

const RASTER_HEADER_PROBE_BYTES = 64;

function isPngIhdrHeader(header: Buffer, bytesRead: number) {
    return (
        bytesRead >= 24 &&
        header[0] === 0x89 &&
        header[1] === 0x50 &&
        header[2] === 0x4e &&
        header[3] === 0x47 &&
        header[4] === 0x0d &&
        header[5] === 0x0a &&
        header[6] === 0x1a &&
        header[7] === 0x0a &&
        header.toString('ascii', 12, 16) === 'IHDR'
    );
}

/**
 * Inspects a rendered PNM or PNG raster's dimensions by reading only its header
 * bytes instead of loading a 15-35 MiB raw PPM into memory.
 */
export async function readOcrRasterDimensions(path: string): Promise<{
    width: number;
    height: number;
}> {
    const handle = await open(path, 'r');
    try {
        const header = Buffer.alloc(RASTER_HEADER_PROBE_BYTES);
        const {bytesRead} = await handle.read(header, 0, header.length, 0);
        if (bytesRead > 0 && header[0] === 0x50) {
            return readPnmSize(header.subarray(0, bytesRead));
        }
        if (isPngIhdrHeader(header, bytesRead)) {
            const width = header.readUInt32BE(16);
            const height = header.readUInt32BE(20);
            if (width > 0 && height > 0) {
                return {
                    width,
                    height,
                };
            }
        }
    } finally {
        await handle.close();
    }
    const decoded = decodePng(await readFile(path));
    return {
        width: decoded.width,
        height: decoded.height,
    };
}

/** A rendered page file (Poppler's PPM, or a PNG) as the PNM the engine reads. */
async function readOcrRasterFile(path: string) {
    const bytes = await readFile(path);
    if (bytes[0] === 0x50) {
        return {
            ...readPnmSize(bytes),
            image: new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength),
        };
    }
    const png = decodePng(bytes);
    if (png.depth !== 8 || (png.channels !== 1 && png.channels !== 3)) {
        throw new Error(`OCR raster is an unsupported ${png.depth}-bit, ${png.channels}-channel PNG`);
    }
    return {
        width: png.width,
        height: png.height,
        image: encodePnm(png.width, png.height, png.channels, png.data as Uint8Array),
    };
}

interface IPrepareOcrPageRasterInput {
    renderedPath: string;
    pageNumber: number;
    dpi: number;
    cleanupMode: TOcrScanCleanupMode | undefined;
    cleanupThreads?: number;
    exclusivePage?: boolean;
    broker?: JobBroker;
    brokerOwnerId?: string;
    log: TWorkerLog;
    signal: AbortSignal;
}

async function runPreprocessWithBrokerLease(input: {
    renderedPath: string;
    cleanedPath: string;
    metadataPath: string;
    renderedSize: {width: number; height: number};
    dpi: number;
    cleanupMode: TOcrScanCleanupMode;
    cleanupThreads?: number;
    exclusivePage?: boolean;
    broker?: JobBroker;
    brokerOwnerId?: string;
    log: TWorkerLog;
    signal: AbortSignal;
    onDiagnostic: (diagnostic: IOcrDiagnostic) => void;
}) {
    const identity = await getScanCleanupEngineIdentity();
    if (identity === null) {
        return emitUnavailableFallback(input.renderedPath, input.log, input.onDiagnostic);
    }
    const broker = input.broker ?? mainJobBroker;
    const pixelCount = input.renderedSize.width * input.renderedSize.height;
    const requestedThreads = input.cleanupThreads ?? 1;
    // D04 / OCR policy: single-lane clean jobs receive `cleanupThreads >= 2` from
    // `resolveOcrPageConcurrency` and run exclusively on the page, qualifying for
    // Rayon Host B; multi-lane jobs receive `cleanupThreads = 1` and stay on Host A.
    const exclusivePage = input.exclusivePage ?? (input.cleanupMode === 'clean' && requestedThreads >= 2);
    const resources = resolveOcrPreprocessResources({
        pixelCount,
        mode: input.cleanupMode,
        cleanupThreads: requestedThreads,
        capacity: broker.getSnapshot().capacity,
    });
    try {
        return await broker.run(
            {
                ownerId: input.brokerOwnerId ?? 'ocr:preprocess',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources,
                signal: input.signal,
            },
            async (brokerRun) => {
                try {
                    return await tryPreprocessOcrImage(
                        input.renderedPath,
                        input.cleanedPath,
                        input.log,
                        input.signal,
                        input.onDiagnostic,
                        input.metadataPath,
                        input.dpi,
                        input.cleanupMode,
                        Math.max(1, brokerRun.lease.resources.cpuTokens),
                        brokerRun,
                        exclusivePage,
                        pixelCount,
                    );
                } finally {
                    await releaseScanCleanupEngineLeaseWorkers(brokerRun);
                }
            },
        );
    } catch (error) {
        if (input.signal.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        return emitFailedFallback(
            input.renderedPath,
            input.log,
            input.onDiagnostic,
            `Wasm scan cleanup admission failed; using raw page render: ${getErrorMessage(error)}`,
        );
    }
}

/**
 * The raster the engine reads for a rendered page: with a preprocessing mode,
 * the cleaned page as the browser cleans it ('off' still normalizes
 * polarity); a cleanup that failed or changed the page size leaves the
 * rendered page with a diagnostic. Cleanup files go beside `renderedPath`.
 */
export async function prepareOcrPageRaster(input: IPrepareOcrPageRasterInput): Promise<IPreparedOcrPageRaster<Uint8Array>> {
    if (input.cleanupMode === undefined) {
        return readOcrRasterFile(input.renderedPath);
    }
    const renderedSize = await readOcrRasterDimensions(input.renderedPath);
    const cleanedPath = `${input.renderedPath}-clean.pnm`;
    const metadataPath = `${cleanedPath}.json`;
    const pageNumber = requirePageNumber(input.pageNumber);
    let diagnostic: IOcrDiagnostic | undefined;
    let failure: unknown;
    try {
        const cleaned = await runPreprocessWithBrokerLease({
            renderedPath: input.renderedPath,
            cleanedPath,
            metadataPath,
            renderedSize,
            dpi: input.dpi,
            cleanupMode: input.cleanupMode,
            ...(input.cleanupThreads === undefined ? {} : {cleanupThreads: input.cleanupThreads}),
            ...(input.exclusivePage === undefined ? {} : {exclusivePage: input.exclusivePage}),
            ...(input.broker === undefined ? {} : {broker: input.broker}),
            ...(input.brokerOwnerId === undefined ? {} : {brokerOwnerId: input.brokerOwnerId}),
            log: input.log,
            signal: input.signal,
            onDiagnostic: (reported) => {
                diagnostic = {
                    ...reported,
                    pageNumber,
                };
            },
        });
        if (cleaned.path === input.renderedPath) {
            const rendered = await readOcrRasterFile(input.renderedPath);
            return {
                ...rendered,
                ...(diagnostic ? {diagnostic} : {}),
            };
        }
        const page = await readOcrRasterFile(cleaned.path);
        if (page.width !== renderedSize.width || page.height !== renderedSize.height) {
            const rendered = await readOcrRasterFile(input.renderedPath);
            return {
                ...rendered,
                diagnostic: createOcrPreprocessingGeometryDiagnostic(pageNumber, renderedSize, page),
            };
        }
        return {
            width: renderedSize.width,
            height: renderedSize.height,
            image: page.image,
            ...(cleaned.inverseTransform ? {preprocessInverse: ocrAffineFromMatrix(cleaned.inverseTransform.matrix)} : {}),
            ...(cleaned.variant ? {preprocessVariant: cleaned.variant} : {}),
        };
    } catch (error) {
        failure = error;
        throw error;
    } finally {
        if (getUnprovenNativeTerminationDetail(failure) === undefined) {
            await Promise.all([cleanedPath, metadataPath].map((path) => rm(path, {force: true}))).catch(() => undefined);
        }
    }
}

/**
 * File-backed variant of `prepareOcrPageRaster` for desktop OCR: avoids reading
 * 15-35 MiB PNM rasters into main-process memory or structured-cloning them
 * over utility-process IPC. The caller owns deleting the returned file path
 * after recognition settles; unused sibling files are removed immediately.
 */
export async function prepareOcrPageRasterFile(input: IPrepareOcrPageRasterInput): Promise<IPreparedOcrPageRaster<IOcrEngineImageFile>> {
    const renderedSize = await readOcrRasterDimensions(input.renderedPath);
    if (input.cleanupMode === undefined) {
        return {
            ...renderedSize,
            image: {
                kind: 'file',
                path: input.renderedPath,
                ...renderedSize,
            },
        };
    }
    const cleanedPath = `${input.renderedPath}-clean.pnm`;
    const metadataPath = `${cleanedPath}.json`;
    const pageNumber = requirePageNumber(input.pageNumber);
    let diagnostic: IOcrDiagnostic | undefined;
    let keepCleanedPath = false;
    let failure: unknown;
    try {
        const cleaned = await runPreprocessWithBrokerLease({
            renderedPath: input.renderedPath,
            cleanedPath,
            metadataPath,
            renderedSize,
            dpi: input.dpi,
            cleanupMode: input.cleanupMode,
            ...(input.cleanupThreads === undefined ? {} : {cleanupThreads: input.cleanupThreads}),
            ...(input.exclusivePage === undefined ? {} : {exclusivePage: input.exclusivePage}),
            ...(input.broker === undefined ? {} : {broker: input.broker}),
            ...(input.brokerOwnerId === undefined ? {} : {brokerOwnerId: input.brokerOwnerId}),
            log: input.log,
            signal: input.signal,
            onDiagnostic: (reported) => {
                diagnostic = {
                    ...reported,
                    pageNumber,
                };
            },
        });
        if (cleaned.path === input.renderedPath) {
            return {
                ...renderedSize,
                image: {
                    kind: 'file',
                    path: input.renderedPath,
                    ...renderedSize,
                },
                ...(diagnostic ? {diagnostic} : {}),
            };
        }
        const cleanedSize = await readOcrRasterDimensions(cleaned.path);
        if (cleanedSize.width !== renderedSize.width || cleanedSize.height !== renderedSize.height) {
            return {
                ...renderedSize,
                image: {
                    kind: 'file',
                    path: input.renderedPath,
                    ...renderedSize,
                },
                diagnostic: createOcrPreprocessingGeometryDiagnostic(pageNumber, renderedSize, cleanedSize),
            };
        }
        keepCleanedPath = true;
        await rm(input.renderedPath, {force: true}).catch(() => undefined);
        return {
            ...renderedSize,
            image: {
                kind: 'file',
                path: cleaned.path,
                ...cleanedSize,
            },
            ...(cleaned.inverseTransform ? {preprocessInverse: ocrAffineFromMatrix(cleaned.inverseTransform.matrix)} : {}),
            ...(cleaned.variant ? {preprocessVariant: cleaned.variant} : {}),
        };
    } catch (error) {
        failure = error;
        throw error;
    } finally {
        if (getUnprovenNativeTerminationDetail(failure) === undefined) {
            const pathsToRemove = keepCleanedPath ? [metadataPath] : [cleanedPath, metadataPath];
            await Promise.all(pathsToRemove.map((path) => rm(path, {force: true}))).catch(() => undefined);
        }
    }
}
