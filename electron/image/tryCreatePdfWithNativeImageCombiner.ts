import {isWasmIntegrityError} from '@node-runtime/verifiedWasmLoader';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {createManagedScratchTempDir, removeManagedScratchTempDir} from '@electron/utils/managedScratchTemp';
import {open, readFile, rm} from 'fs/promises';
import {randomUUID} from 'crypto';
import {dirname, extname, join} from 'path';
import {fileURLToPath} from 'url';
import {
    resolvePdfImageCombineLeaseResources,
    resolvePdfImageCombineThreads,
    runWithAdmittedExecutionTimeout,
} from '@electron/native-tools/pdfImageCombineBudget';
import {mainJobBroker, type IJobBrokerRunContext, type TTerminationProofSink} from '@electron/resources/jobBroker';
import {createNativeFallbackTestError} from '@electron/native-tools/createNativeFallbackTestError';
import {getErrorMessage} from '@electron/utils/error';
import {createLogger} from '@electron/utils/createLogger';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {readJpegExifOrientation} from '@electron/image/imageDpi';
import {includesAsciiToken} from '@electron/utils/includesAsciiToken';
import {
    createPdfCombineOutputTooLargeError,
    isPdfCombineOutputTooLargeError,
    normalizePdfCombineOutputLimit,
    PDF_COMBINE_MAX_OUTPUT_BYTES,
} from '@contracts/pdfCombineOutputPolicy';
import type {TPdfImageCombineProgress} from '@contracts/pdfImageCombineProgress';
import {runtimeConfig} from '@electron/runtimeConfig';
import {
    DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES,
    PdfImageCombineHostNativeError,
    runPdfImageCombineHostInWorker,
    tryResolvePdfImageCombineHostWasmPath,
} from '@node-runtime/pdfImageCombineHostWasmRunner';

interface INativePdfImageCombineOptions {
    combineThreads?: number;
    maxPages?: number;
    /** Maximum input size passed to the decoder. */
    maxInputBytes?: number;
    /** Maximum output size accepted from the writer. */
    maxOutputBytes?: number;
    /** Permit a validated output path to exceed the byte-returning cap. */
    outputMode?: 'memory' | 'file-backed';
    /** Optional provenance stamp hex embedded into the PDF trailer/metadata. */
    provenanceStampHex?: string;
    onProgress?: (progress: TPdfImageCombineProgress) => void;
    signal?: AbortSignal;
    /** Execution deadline in milliseconds enforced after broker admission. Defaults to 5 minutes. */
    timeoutMs?: number;
    rotationDegrees?: readonly number[];
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
}

const logger = createLogger('nativePdfImageCombine');
const __dirname = dirname(fileURLToPath(import.meta.url));
const isPackaged = __dirname.includes('app.asar');
const SUPPORTED_NATIVE_BITMAP_EXTENSIONS = new Set(['.png', '.jpg', '.jpeg', '.jp2', '.bmp', '.gif', '.webp', '.tif', '.tiff']);
const SUPPORTED_NATIVE_NETPBM_EXTENSIONS = new Set(['.pgm', '.ppm']);
const NATIVE_PDF_IMAGE_COMBINE_TIMEOUT_MS = 5 * 60 * 1000;
const PDF_HEADER_SCAN_BYTES = 1024;
const PDF_EOF_SCAN_BYTES = 1024 * 1024;
const JPEG_ORIENTATION_SCAN_MAX_BYTES = 4 * 1024 * 1024;
const FILE_BACKED_NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES = Number.MAX_SAFE_INTEGER;
const NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES = PDF_COMBINE_MAX_OUTPUT_BYTES;

export function isNativePdfImageCombineDisabled() {
    return process.env.VITEST === 'true' && !runtimeConfig.test.nativePdfImageCombineEnabled;
}

export function resolveHostImageCombineWasmPath() {
    return tryResolvePdfImageCombineHostWasmPath({
        currentDir: __dirname,
        isPackaged,
    });
}

function canUseHostImageCombine(inputPaths: string[], supportedExtensions: Set<string>) {
    return inputPaths.length > 0 && inputPaths.every((path) => supportedExtensions.has(extname(path).toLowerCase()));
}

export function isNativePdfImageCombineBitmapPath(inputPath: string) {
    return SUPPORTED_NATIVE_BITMAP_EXTENSIONS.has(extname(inputPath).toLowerCase());
}

function exifOrientationToPdfTransform(orientation: 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8) {
    switch (orientation) {
        case 1:
            return 0;
        case 2:
            return 360;
        case 3:
            return 180;
        case 4:
            return 540;
        case 5:
            return 450;
        case 6:
            return 90;
        case 7:
            return 630;
        case 8:
            return 270;
    }
}

async function isStructurallyPlausiblePdfFile(outputPath: string) {
    const handle = await open(outputPath, 'r');
    try {
        const fileStat = await handle.stat();
        if (!fileStat.isFile() || fileStat.size <= 0) {
            return false;
        }

        const headerLength = Math.min(fileStat.size, PDF_HEADER_SCAN_BYTES);
        const eofLength = Math.min(fileStat.size, PDF_EOF_SCAN_BYTES);
        const header = Buffer.alloc(headerLength);
        const eof = Buffer.alloc(eofLength);

        await handle.read(header, 0, headerLength, 0);
        await handle.read(eof, 0, eofLength, Math.max(0, fileStat.size - eofLength));

        return includesAsciiToken(header, '%PDF-', 0, header.byteLength) && includesAsciiToken(eof, '%%EOF', 0, eof.byteLength);
    } finally {
        await handle.close();
    }
}

function normalizeOutputLimit(value: number | undefined, outputMode: INativePdfImageCombineOptions['outputMode'] = 'memory') {
    if (outputMode === 'file-backed') {
        return typeof value === 'number' && Number.isSafeInteger(value) && value >= 1
            ? Math.min(value, FILE_BACKED_NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES)
            : FILE_BACKED_NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES;
    }

    return Math.min(NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES, normalizePdfCombineOutputLimit(value));
}

async function assertNativePdfOutputSize(outputPath: string, maxOutputBytes: number) {
    const outputHandle = await open(outputPath, 'r');
    try {
        const outputStat = await outputHandle.stat();
        if (outputStat.size > maxOutputBytes) {
            throw createPdfCombineOutputTooLargeError();
        }
    } finally {
        await outputHandle.close();
    }
}

async function isNativePdfOutputPlausibleAfterSizeCheck(outputPath: string) {
    return isStructurallyPlausiblePdfFile(outputPath);
}

async function readNativePdfOutputAfterSizeCheck(outputPath: string) {
    if (!(await isNativePdfOutputPlausibleAfterSizeCheck(outputPath))) {
        return null;
    }
    return new Uint8Array(await readFile(outputPath));
}

async function handleInvalidNativePdfOutput<T>(outputPath: string, fallbackDetail: string, fallbackCause: unknown, fallbackValue: T) {
    await rm(outputPath, {force: true}).catch(() => undefined);
    const testFailure = createNativeFallbackTestError(
        runtimeConfig.test.nativePdfImageCombineEnabled,
        'Native image PDF combine',
        fallbackDetail,
        fallbackCause,
    );
    if (testFailure) {
        throw testFailure;
    }
    return fallbackValue;
}

async function validateNativePdfOutput<T>(
    outputPath: string,
    validateOutput: (path: string) => Promise<T | null | false>,
    fallbackValue: T,
    maxOutputBytes = NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES,
    assertOutputSizeOutsideTry = false,
): Promise<T> {
    if (assertOutputSizeOutsideTry) {
        await assertNativePdfOutputSize(outputPath, maxOutputBytes);
    }
    let fallbackDetail = `native output at "${outputPath}" could not be validated`;
    let fallbackCause: unknown;

    try {
        if (!assertOutputSizeOutsideTry) {
            await assertNativePdfOutputSize(outputPath, maxOutputBytes);
        }
        const output = await validateOutput(outputPath);
        if (output) {
            return output;
        }
        logger.warn('Native image PDF combine produced invalid PDF output', {outputPath});
        fallbackDetail = `native output at "${outputPath}" is not a structurally valid PDF`;
    } catch (error) {
        if (isPdfCombineOutputTooLargeError(error)) {
            await rm(outputPath, {force: true}).catch(() => undefined);
            throw error;
        }
        logger.warn('Native image PDF combine output is unavailable', {outputPath, errorMessage: getErrorMessage(error)});
        fallbackDetail = `native output at "${outputPath}" could not be read`;
        fallbackCause = error;
    }

    return handleInvalidNativePdfOutput(outputPath, fallbackDetail, fallbackCause, fallbackValue);
}

async function readValidatedNativePdfOutput(outputPath: string) {
    return validateNativePdfOutput(outputPath, readNativePdfOutputAfterSizeCheck, null, NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES, true);
}

async function validateNativePdfOutputFile(outputPath: string, maxOutputBytes = NATIVE_PDF_IMAGE_COMBINE_MAX_OUTPUT_BYTES) {
    return validateNativePdfOutput(outputPath, isNativePdfOutputPlausibleAfterSizeCheck, false, maxOutputBytes);
}

function forwardTerminationProof(options?: Pick<INativePdfImageCombineOptions, 'brokerRun' | 'onTerminationProof'>) {
    const brokerSink = options?.brokerRun?.onTerminationProof;
    const directSink = options?.onTerminationProof;
    if (!brokerSink && !directSink) {
        return undefined;
    }
    return (proof: Promise<boolean>) => {
        try {
            brokerSink?.(proof);
        } finally {
            if (directSink && directSink !== brokerSink) {
                directSink(proof);
            }
        }
    };
}

function normalizeMaxPagesOption(value: number | undefined): number | undefined {
    if (typeof value !== 'number' || !Number.isFinite(value) || value < 1) {
        return undefined;
    }
    return Math.trunc(value);
}

function normalizeMaxInputBytesOption(value: number | undefined): number {
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 1) {
        return DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES;
    }
    return value;
}

export async function tryWritePdfWithNativeImageCombiner(
    inputPaths: string[],
    outputPath: string,
    options?: INativePdfImageCombineOptions,
): Promise<boolean> {
    if (!canUseHostImageCombine(inputPaths, SUPPORTED_NATIVE_BITMAP_EXTENSIONS)) {
        return false;
    }
    const rotationDegrees = await readInputRotationDegrees(inputPaths, options?.signal);
    if (rotationDegrees === null) {
        return false;
    }
    return writePdfWithHostWasmCombiner(inputPaths, outputPath, {
        ...options,
        rotationDegrees,
    });
}

function hasCompleteJpegMetadataPrefix(bytes: Uint8Array) {
    if (bytes.byteLength < 2 || bytes[0] !== 0xff || bytes[1] !== 0xd8) {
        return true;
    }
    let offset = 2;
    while (offset < bytes.byteLength) {
        while (offset < bytes.byteLength && bytes[offset] === 0xff) {
            offset += 1;
        }
        if (offset >= bytes.byteLength) {
            return false;
        }
        const marker = bytes[offset]!;
        offset += 1;
        if (marker === 0xda || marker === 0xd9) {
            return true;
        }
        if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
            continue;
        }
        if (offset + 2 > bytes.byteLength) {
            return false;
        }
        const segmentLength = (bytes[offset]! << 8) | bytes[offset + 1]!;
        if (segmentLength < 2 || offset + segmentLength > bytes.byteLength) {
            return false;
        }
        offset += segmentLength;
    }
    return false;
}

async function readBoundedJpegMetadata(inputPath: string, signal?: AbortSignal) {
    const handle = await open(inputPath, 'r');
    try {
        const fileStat = await handle.stat();
        if (!fileStat.isFile()) {
            throw new Error(`Input path is not a regular file: ${inputPath}`);
        }
        const byteLength = Math.min(fileStat.size, JPEG_ORIENTATION_SCAN_MAX_BYTES);
        const bytes = Buffer.alloc(byteLength);
        let bytesRead = 0;
        while (bytesRead < byteLength) {
            if (signal?.aborted) {
                throw abortErrorFromSignal(signal);
            }
            const result = await handle.read(bytes, bytesRead, byteLength - bytesRead, bytesRead);
            if (result.bytesRead <= 0) {
                break;
            }
            bytesRead += result.bytesRead;
        }
        return bytes.subarray(0, bytesRead);
    } finally {
        await handle.close();
    }
}

async function readInputRotationDegrees(inputPaths: string[], signal?: AbortSignal): Promise<number[] | null> {
    const rotations: number[] = [];
    for (const inputPath of inputPaths) {
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const extension = extname(inputPath).toLowerCase();
        if (extension !== '.jpg' && extension !== '.jpeg') {
            rotations.push(0);
            continue;
        }
        const metadata = await readBoundedJpegMetadata(inputPath, signal);
        if (!hasCompleteJpegMetadataPrefix(metadata)) {
            return null;
        }
        const orientation = readJpegExifOrientation(metadata);
        rotations.push(exifOrientationToPdfTransform(orientation));
    }
    return rotations;
}

export async function tryBuildOptimizedPdfWithNativeImageCombiner(
    imagePaths: string[],
    dpi: number,
    onPageProcessed?: (pageNum: number, totalPages: number) => void,
    options: Pick<INativePdfImageCombineOptions, 'brokerRun' | 'combineThreads' | 'onTerminationProof' | 'signal'> = {},
): Promise<Uint8Array | null> {
    if (!Number.isFinite(dpi) || dpi <= 0 || !canUseHostImageCombine(imagePaths, SUPPORTED_NATIVE_NETPBM_EXTENSIONS)) {
        return null;
    }

    const wasmPath = resolveHostImageCombineWasmPath();
    if (!wasmPath) {
        const testFailure = createNativeFallbackTestError(
            runtimeConfig.test.nativePdfImageCombineEnabled,
            'Native image PDF combine',
            'host WASM path could not be resolved',
        );
        if (testFailure) {
            throw testFailure;
        }
        return null;
    }

    const scratchRoot = getAppTempDir();
    const tempDir = await createManagedScratchTempDir('pdfExport-scope-', scratchRoot);
    let cleanedUp = false;
    const cleanupTempDir = async () => {
        if (cleanedUp) {
            return;
        }
        cleanedUp = true;
        await removeManagedScratchTempDir(tempDir, 'pdfExport-scope-', scratchRoot).catch(() => undefined);
    };
    let latestProof: Promise<boolean> | null = null;
    let retainScratch = false;
    const wrappedOnTerminationProof: TTerminationProofSink = (proof) => {
        latestProof = proof;
        options.onTerminationProof?.(proof);
    };
    try {
        const outputPath = join(tempDir, `${randomUUID()}.pdf`);
        const ok = await runHostWasmPdfCombine(wasmPath, outputPath, {
            inputPaths: imagePaths,
            defaultDpi: Math.round(dpi),
            outputMode: 'memory',
            ...(onPageProcessed ? {onProgress: (progress) => onPageProcessed(progress.processed, progress.total)} : {}),
            ...(options.brokerRun === undefined ? {} : {brokerRun: options.brokerRun}),
            ...(options.combineThreads === undefined ? {} : {combineThreads: options.combineThreads}),
            onTerminationProof: wrappedOnTerminationProof,
            ...(options.signal === undefined ? {} : {signal: options.signal}),
        });
        if (!ok) {
            return null;
        }
        return await readValidatedNativePdfOutput(outputPath);
    } catch (error) {
        if (isWasmIntegrityError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            retainScratch = true;
            if (latestProof) {
                void (latestProof as Promise<boolean>).then((proven) => {
                    if (proven) {
                        void cleanupTempDir();
                    }
                });
            }
        }
        throw error;
    } finally {
        if (!retainScratch) {
            await cleanupTempDir();
        }
    }
}

async function writePdfWithHostWasmCombiner(inputPaths: string[], outputPath: string, options?: INativePdfImageCombineOptions) {
    const wasmPath = resolveHostImageCombineWasmPath();
    if (!wasmPath) {
        const testFailure = createNativeFallbackTestError(
            runtimeConfig.test.nativePdfImageCombineEnabled,
            'Native image PDF combine',
            'host WASM path could not be resolved',
        );
        if (testFailure) {
            throw testFailure;
        }
        return false;
    }

    try {
        const ok = await runHostWasmPdfCombine(wasmPath, outputPath, {
            ...options,
            inputPaths,
        });
        if (!ok) {
            await rm(outputPath, {force: true}).catch(() => undefined);
            return false;
        }
        return await validateNativePdfOutputFile(outputPath, normalizeOutputLimit(options?.maxOutputBytes, options?.outputMode));
    } catch (error) {
        if (
            error instanceof Error &&
            getUnprovenNativeTerminationDetail(error) === undefined &&
            error.message.startsWith('Native image PDF combine fallback is not allowed in tests:')
        ) {
            await rm(outputPath, {force: true}).catch(() => undefined);
        }
        throw error;
    }
}

/**
 * Writes the pages a compact manifest describes (TSV, JSON envelope, or JSONL),
 * straight to `outputPath` via the host-I/O WASM combiner under `mainJobBroker`.
 */
export async function writePdfWithNativeImageCombineManifest(
    manifestPath: string,
    outputPath: string,
    options?: INativePdfImageCombineOptions,
): Promise<boolean> {
    const wasmPath = resolveHostImageCombineWasmPath();
    if (!wasmPath) {
        const testFailure = createNativeFallbackTestError(
            runtimeConfig.test.nativePdfImageCombineEnabled,
            'Native image PDF combine',
            'host WASM path could not be resolved',
        );
        if (testFailure) {
            throw testFailure;
        }
        return false;
    }

    try {
        const ok = await runHostWasmPdfCombine(wasmPath, outputPath, {
            ...options,
            compactManifestPath: manifestPath,
            timeoutMs: options?.timeoutMs ?? NATIVE_PDF_IMAGE_COMBINE_TIMEOUT_MS,
        });
        if (!ok) {
            await rm(outputPath, {force: true}).catch(() => undefined);
            return false;
        }
        return await validateNativePdfOutputFile(outputPath, normalizeOutputLimit(options?.maxOutputBytes, options?.outputMode));
    } catch (error) {
        if (
            error instanceof Error &&
            getUnprovenNativeTerminationDetail(error) === undefined &&
            error.message.startsWith('Native image PDF combine fallback is not allowed in tests:')
        ) {
            await rm(outputPath, {force: true}).catch(() => undefined);
        }
        throw error;
    }
}

async function runHostWasmPdfCombine(
    wasmPath: string,
    outputPath: string,
    options: INativePdfImageCombineOptions & {
        inputPaths?: readonly string[];
        compactManifestPath?: string;
        defaultDpi?: number;
    },
): Promise<boolean> {
    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }

    const maxPages = normalizeMaxPagesOption(options.maxPages);
    const maxInputBytes = normalizeMaxInputBytesOption(options.maxInputBytes);
    const maxOutputBytes = normalizeOutputLimit(options.maxOutputBytes, options.outputMode);
    const allowLargeOutput = options.outputMode === 'file-backed';
    const activeBrokerRun = options.brokerRun && options.brokerRun.broker.isActive(options.brokerRun.lease) ? options.brokerRun : undefined;

    const timeoutMs =
        typeof options.timeoutMs === 'number' && Number.isFinite(options.timeoutMs) && options.timeoutMs > 0
            ? Math.trunc(options.timeoutMs)
            : undefined;
    const executeCombine = async (effectiveBrokerRun: IJobBrokerRunContext) => {
        const onTerminationProof = forwardTerminationProof({
            brokerRun: effectiveBrokerRun,
            ...(options.onTerminationProof === undefined ? {} : {onTerminationProof: options.onTerminationProof}),
        });
        // Derive maxWorkers explicitly from the admitted broker lease so a
        // 1-CPU-token leaf lease never oversubscribes CPU tokens across parallel workers.
        const leaseMaxWorkers = resolvePdfImageCombineThreads(effectiveBrokerRun.lease.resources);
        const requestedWorkers =
            typeof options.combineThreads === 'number' && Number.isFinite(options.combineThreads) && options.combineThreads >= 1
                ? Math.trunc(options.combineThreads)
                : leaseMaxWorkers;
        const maxWorkers = Math.max(1, Math.min(leaseMaxWorkers, requestedWorkers));
        const invokeHostWorker = async (executionSignal?: AbortSignal) => {
            await runPdfImageCombineHostInWorker({
                wasmPath,
                outputPath,
                ...(options.inputPaths === undefined ? {} : {inputPaths: options.inputPaths}),
                ...(options.compactManifestPath === undefined ? {} : {compactManifestPath: options.compactManifestPath}),
                ...(options.provenanceStampHex === undefined ? {} : {provenanceStampHex: options.provenanceStampHex}),
                ...(options.rotationDegrees === undefined ? {} : {rotationDegrees: options.rotationDegrees}),
                ...(options.defaultDpi === undefined ? {} : {defaultDpi: options.defaultDpi}),
                ...(maxPages === undefined ? {} : {maxPages}),
                maxInputBytes,
                maxOutputBytes,
                allowLargeOutput,
                maxWorkers,
                ...(options.onProgress === undefined ? {} : {onProgress: options.onProgress}),
                ...(executionSignal === undefined ? {} : {signal: executionSignal}),
                ...(onTerminationProof === undefined ? {} : {onTerminationProof}),
            });
        };
        if (timeoutMs !== undefined) {
            await runWithAdmittedExecutionTimeout(
                {
                    timeoutMs,
                    label: 'evb-pdf-image-combine-host(build-pdf)',
                    signal: options.signal,
                },
                invokeHostWorker,
            );
        } else {
            await invokeHostWorker(options.signal);
        }
    };

    try {
        if (activeBrokerRun) {
            await executeCombine(activeBrokerRun);
        } else {
            const capacity = mainJobBroker.getSnapshot().capacity;
            const requestedPageCount =
                options.inputPaths?.length ?? maxPages ?? (options.combineThreads !== undefined && options.combineThreads > 1 ? 5 : 1);
            const requestedCpuBudget =
                typeof options.combineThreads === 'number' && Number.isFinite(options.combineThreads) && options.combineThreads >= 1
                    ? Math.min(capacity.cpuTokens, Math.trunc(options.combineThreads))
                    : 1;
            const {resources} = resolvePdfImageCombineLeaseResources({
                capacity: {
                    ...capacity,
                    cpuTokens: requestedCpuBudget,
                },
                pageCount: requestedPageCount,
            });
            await mainJobBroker.run(
                {
                    ownerId: `pdf-image-combine:${outputPath}`,
                    kind: 'pdf-image-combine',
                    priority: 'user',
                    resources,
                    ...(options.signal ? {signal: options.signal} : {}),
                },
                (leafBrokerRun) => executeCombine(leafBrokerRun),
            );
        }
        return true;
    } catch (cause) {
        const error = cause instanceof Error ? cause : new Error(String(cause));
        if (isWasmIntegrityError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (options.signal?.aborted) {
            throw abortErrorFromSignal(options.signal);
        }
        if (isAbortError(error) || (error instanceof PdfImageCombineHostNativeError && error.cancelled)) {
            throw error;
        }
        if (error instanceof PdfImageCombineHostNativeError && error.code === 'too-large') {
            throw createPdfCombineOutputTooLargeError(error.message);
        }
        if (isPdfCombineOutputTooLargeError(error)) {
            throw error;
        }

        const detail = error instanceof PdfImageCombineHostNativeError ? `${error.code}: ${error.message}` : getErrorMessage(error);
        const failure = createNativeFallbackTestError(
            runtimeConfig.test.nativePdfImageCombineEnabled,
            'Native image PDF combine',
            detail,
            error,
        );
        if (failure) {
            throw failure;
        }
        logger.warn('Host WASM PDF image combine failed', {detail});
        return false;
    }
}
