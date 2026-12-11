import {
    loadVerifiedWasmModule,
    readVerifiedWasmBytesSync,
    readWasmFileIdentitySync,
    readExpectedDesktopWasmSha256,
    isWasmIntegrityError,
} from './verifiedWasmLoader';
import {
    canonicalPathBestEffort,
    fileHostInputs,
    fileHostSink,
    formatWriteErrnoMessage,
    imageCombineProgress,
    inspectOutputIdentityNonBlocking,
    instantiateImageCombineHost,
    isSameCanonicalPath,
    PdfImageCombineHostNativeError,
    readHostErrorEnvelope,
    type IFileHostInputsOptions,
} from './pdfImageCombineHostBindings';
import {resolveImageCombineWorkerPath} from './resolveImageCombineWorkerPath';
import type {
    IHostStagedOnlyCombineReceipt,
    IHostStagedOnlyConvertReceipt,
    IHostStagedOnlyMetrics,
    IPrepareWorkerData,
    ISerializedWorkerFileIdentity,
    IStagedHostWorkerData,
    IWorkerFileIdentity,
    TPrepareWorkerMessage,
    TPrepareWorkerRequest,
    TStagedHostWorkerMessage,
} from './pdfImageCombineWorkerProtocol';
import {randomUUID} from 'node:crypto';
import {
    closeSync,
    constants as fsConstants,
    existsSync,
    fstatSync,
    fsyncSync,
    lstatSync,
    openSync,
    readFileSync,
    readSync,
    renameSync,
    unlinkSync,
} from 'node:fs';
import {open} from 'node:fs/promises';
import {availableParallelism, totalmem} from 'node:os';
import {basename, dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {Worker, type WorkerOptions} from 'node:worker_threads';
import type {INativeWasmStandardExports} from '@contracts/admitNativeWasmTool';
import {getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA} from '@contracts/nativeErrors';
import {createImageCombineHostBinder, type IImageCombineHostSink} from '@contracts/pdfImageCombineHostImports';
import {PDF_COMBINE_MAX_OUTPUT_BYTES} from '@contracts/pdfCombineOutputPolicy';
import {readRasterImageMetadataByRange} from '@pdf-core/rasterImageMetadata';
import type {TPdfImageCombineProgress} from '@contracts/pdfImageCombineProgress';
import {
    decodeHostBuildPdfResponse,
    decodeHostConvertImageResponse,
    decodeHostNetpbmProbeResponse,
    parseHostBuildPdfResponseJson,
    parseHostConvertImageResponseJson,
    parseHostNetpbmProbeResponseJson,
    PDF_IMAGE_COMBINE_HOST_ABI_VERSION,
    PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS,
    PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME,
} from '@contracts/pdfImageCombineHostAbi';
import type {
    HostBuildPdfResponse,
    HostCombineRequest,
    HostConvertFormat,
    HostConvertImageResponse,
    HostImageItem,
    HostPagesMode,
    HostPreparePageRequest,
    HostSinglePageSpec,
    HostSparseFiller,
} from '@contracts/pdfImageCombineHostWire.generated';
import * as v from 'valibot';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MIB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MIB;
const MAX_REQUEST_BYTES = 0x7fff_ffff;
const MAX_SAFE_OFFSET = Number.MAX_SAFE_INTEGER;

export {PDF_IMAGE_COMBINE_HOST_ABI_VERSION, PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME, PdfImageCombineHostNativeError};
export type {
    IHostStagedOnlyCombineReceipt,
    IHostStagedOnlyConvertReceipt,
    IHostStagedOnlyMetrics,
    ISerializedWorkerFileIdentity,
    IWorkerFileIdentity,
};
export const DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS.maxInputBytes;
export const DEFAULT_HOST_COMBINE_MAX_IMAGE_PIXELS = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS.maxImagePixels;
export const DEFAULT_HOST_COMBINE_MAX_BILEVEL_PIXELS = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS.maxBilevelPixels;
export const DEFAULT_HOST_COMBINE_MAX_TIFF_FRAMES = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS.maxTiffFrames;
export const DEFAULT_HOST_COMBINE_MAX_OPEN_INPUT_FDS = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS.maxOpenInputs;
export const DEFAULT_HOST_COMBINE_MAX_IN_FLIGHT_BYTES = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS.maxInFlightBytes;
/**
 * Default per-page working-memory ceiling for a single wasm32 instance so a
 * page that would exhaust the 4 GiB wasm32 linear address space fails cleanly
 * with `too-large` before trapping. Pages above `maxInFlightBytes` and at or
 * below this ceiling still run via exclusive large-page admission.
 */
export const DEFAULT_HOST_COMBINE_MAX_EXCLUSIVE_PAGE_BYTES = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS.maxExclusivePageBytes;

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

export function defaultDesktopImageCombineWasmHighWaterBytes() {
    return totalmem() > FOUR_GIB ? 256 * MIB : 128 * MIB;
}

export type IHostSparseFillerOptions = HostSparseFiller;

export interface IHostCombineCommonOptions {
    outputPath: string;
    /** Optional pre-selected staged sibling path (e.g. owned by a parent worker supervisor for K1 cleanup). */
    stagedOutputPath?: string | undefined;
    defaultDpi?: number | undefined;
    maxPages?: number | undefined;
    maxPixels?: number | undefined;
    maxBilevelPixels?: number | undefined;
    maxOutputBytes?: number | undefined;
    /** Permit file-backed output past the shared 16 MiB byte-returning cap. Defaults to `true` for file outputs. */
    allowLargeOutput?: boolean | undefined;
    /** Per-input byte cap enforced by the host at open time and inside Rust whole-file readers. Defaults to 512 MiB. */
    maxInputBytes?: number | undefined;
    /** Optional override for host-side open preflight byte check (`null` disables host preflight cap for seekable/synthetic files). */
    preflightMaxInputBytes?: number | null | undefined;
    maxTiffFrames?: number | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
    provenanceStampHex?: string | undefined;
    imagePageWidthPoints?: number | undefined;
    sparseFiller?: IHostSparseFillerOptions | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    isCancelled?: (() => boolean) | undefined;
    cancelFlag?: Int32Array | undefined;
    /** Test-only hook to simulate OS write failures (such as ENOSPC disk full) on staged output. */
    injectSinkWriteError?: ((offset: number, length: number) => NodeJS.ErrnoException | null) | undefined;
}

export interface IHostCombineImagesOptions extends IHostCombineCommonOptions {
    inputPaths: readonly string[];
    rotationDegrees?: readonly number[] | undefined;
}

export interface IHostCombineCompactManifestOptions extends IHostCombineCommonOptions {
    lines: readonly string[];
}

export interface IHostCombineImagesToBytesOptions {
    inputPaths: readonly string[];
    rotationDegrees?: readonly number[] | undefined;
    defaultDpi?: number | undefined;
    maxPages?: number | undefined;
    maxPixels?: number | undefined;
    maxBilevelPixels?: number | undefined;
    /** Byte-returning output cap; clamped to the shared 16 MiB ceiling (`PDF_COMBINE_MAX_OUTPUT_BYTES`). */
    maxOutputBytes?: number | undefined;
    maxInputBytes?: number | undefined;
    maxTiffFrames?: number | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
    imagePageWidthPoints?: number | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    isCancelled?: (() => boolean) | undefined;
    stagingDir: string;
}

export interface IHostCombineResult extends HostBuildPdfResponse {
    outputPath: string;
    logicalOutputBytes: number;
    allocatedOutputDiskBytes: number;
    wasmLinearMemoryHighWaterBytes: number;
    wasmLinearMemoryEndBytes: number;
    elapsedMs: number;
    workerCount?: number | undefined;
}

export interface IHostCombineTiffOptions {
    inputPaths: readonly string[];
    outputPath: string;
    stagedOutputPath?: string | undefined;
    dpi?: number | undefined;
    maxPages?: number | undefined;
    maxPixels?: number | undefined;
    maxInputBytes?: number | undefined;
    preflightMaxInputBytes?: number | null | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    isCancelled?: (() => boolean) | undefined;
    cancelFlag?: Int32Array | undefined;
    injectSinkWriteError?: ((offset: number, length: number) => NodeJS.ErrnoException | null) | undefined;
}

export type THostConvertImageFormat = HostConvertFormat;

export interface IHostConvertImageOptions {
    format: THostConvertImageFormat;
    inputPath: string;
    outputPath: string;
    stagedOutputPath?: string | undefined;
    dpi?: number | undefined;
    jpegQuality?: number | undefined;
    maxPixels?: number | undefined;
    maxInputBytes?: number | undefined;
    preflightMaxInputBytes?: number | null | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
    isCancelled?: (() => boolean) | undefined;
    cancelFlag?: Int32Array | undefined;
    injectSinkWriteError?: ((offset: number, length: number) => NodeJS.ErrnoException | null) | undefined;
}

export interface IHostConvertImageResult extends HostConvertImageResponse {
    outputPath: string;
    logicalOutputBytes: number;
    allocatedOutputDiskBytes: number;
    wasmLinearMemoryHighWaterBytes: number;
    wasmLinearMemoryEndBytes: number;
    elapsedMs: number;
}

export interface IHostProbeNetpbmOptions {
    inputPath: string;
    maxPixels?: number | undefined;
    maxInputBytes?: number | null | undefined;
    isCancelled?: (() => boolean) | undefined;
}

export type IHostNetpbmProbeResult = ReturnType<typeof decodeHostNetpbmProbeResponse>;

export interface IHostReadRangeOptions {
    path: string;
    offset: number;
    length: number;
    isCancelled?: (() => boolean) | undefined;
}

export interface IPdfImageCombineHostWasmRunner {
    combineImagesToFile(options: IHostCombineImagesOptions): IHostCombineResult;
    combineCompactManifestToFile(options: IHostCombineCompactManifestOptions): IHostCombineResult;
    combineCompactManifestFileToFile(manifestPath: string, options: IHostCombineCommonOptions): IHostCombineResult;
    combineImagesToBytes(options: IHostCombineImagesToBytesOptions): {
        bytes: Uint8Array;
        result: IHostCombineResult;
    };
    combineTiffToFile(options: IHostCombineTiffOptions): IHostCombineResult;
    convertImageToFile(options: IHostConvertImageOptions): IHostConvertImageResult;
    probeNetpbmFile(options: IHostProbeNetpbmOptions): IHostNetpbmProbeResult;
    readHostSourceRange(options: IHostReadRangeOptions): Uint8Array;
    memoryBytes(): number;
    peakMemoryBytes(): number;
    maybeRecycle(): void;
    dispose(): void;
}

interface IActiveHostSession {
    inputs: IFileHostInputsOptions;
    sink: IImageCombineHostSink | undefined;
    cancelled: boolean;
    startedAtMs: number;
    wasmMemoryHighWaterBytes: number;
    onProgress: ((progress: TPdfImageCombineProgress) => void) | undefined;
    isCancelled: (() => boolean) | undefined;
    cancelFlag: Int32Array | undefined;
}

function hostSession(
    inputs: IFileHostInputsOptions,
    options: Partial<Pick<IActiveHostSession, 'sink' | 'onProgress' | 'isCancelled' | 'cancelFlag'>> = {},
): IActiveHostSession {
    return {
        inputs,
        sink: options.sink,
        cancelled: false,
        startedAtMs: Date.now(),
        wasmMemoryHighWaterBytes: 0,
        onProgress: options.onProgress,
        isCancelled: options.isCancelled,
        cancelFlag: options.cancelFlag,
    };
}

export function createStagedSiblingPath(targetPath: string) {
    return join(dirname(targetPath), `.${basename(targetPath)}.evb-combine-wasm-${process.pid}-${randomUUID()}.tmp`);
}

function unlinkBestEffortSync(filePath: string) {
    try {
        unlinkSync(filePath);
    } catch {
        // Best-effort cleanup of a staged sibling file.
    }
}

function unlinkOwnedStagedFileSync(filePath: string, expectedIdentity: {dev: bigint; ino: bigint; canon: string | null} | null) {
    if (!expectedIdentity) {
        return;
    }
    try {
        const currentStat = lstatSync(filePath, {bigint: true});
        if (!currentStat.isFile()) {
            return;
        }
        if (
            expectedIdentity.ino === 0n ||
            currentStat.ino === 0n ||
            currentStat.dev !== expectedIdentity.dev ||
            currentStat.ino !== expectedIdentity.ino
        ) {
            return;
        }
        unlinkSync(filePath);
    } catch {
        // Best-effort cleanup: ignore ENOENT or races; never unlink a replaced inode.
    }
}

function renameWithRetrySync(sourcePath: string, targetPath: string) {
    const maxAttempts = process.platform === 'win32' ? 5 : 1;
    let lastError: unknown;
    for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
        try {
            renameSync(sourcePath, targetPath);
            return;
        } catch (error) {
            lastError = error;
            const code = (error as NodeJS.ErrnoException | undefined)?.code;
            if (attempt + 1 >= maxAttempts || (code !== 'EPERM' && code !== 'EACCES' && code !== 'EBUSY')) {
                throw error;
            }
            Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 20 * (attempt + 1));
        }
    }
    throw lastError;
}

function fsyncDirectoryBestEffortSync(targetPath: string) {
    if (process.platform === 'win32') {
        return;
    }
    let dirFd: number | null = null;
    try {
        dirFd = openSync(dirname(targetPath), fsConstants.O_RDONLY);
        fsyncSync(dirFd);
    } catch {
        // Best-effort directory durability sync after atomic rename.
    } finally {
        if (dirFd !== null) {
            try {
                closeSync(dirFd);
            } catch {
                // Ignore close failure on directory fsync.
            }
        }
    }
}

function publishStagedOutputSync(stagedPath: string, outputPath: string) {
    renameWithRetrySync(stagedPath, outputPath);
    fsyncDirectoryBestEffortSync(outputPath);
}

function assertStagedOutputSize(bytesWritten: number, size: number) {
    if (bytesWritten !== size) {
        throw new PdfImageCombineHostNativeError(
            'native-failure',
            `Staged image-combine output has ${size} bytes, but the engine reported ${bytesWritten}`,
        );
    }
}

/**
 * Extracts every unique plane path referenced by compact manifest lines so
 * the Wasm engine can reference each plane by compact `sourceIndex`.
 */
export function collectCompactManifestPlanePaths(lines: readonly string[]): string[] {
    const paths = new Set<string>();
    for (const rawLine of lines) {
        const line = rawLine.trimEnd();
        if (line.trim().length === 0) {
            continue;
        }
        const parts = line.split('\t');
        const kind = parts[0];
        switch (kind) {
            case 'image':
            case 'image-bilevel':
            case 'image-bw':
            case 'mask':
                if (parts[3]) {
                    paths.add(parts[3]);
                }
                break;
            case 'image-jpeg':
                if (parts[4]) {
                    paths.add(parts[4]);
                }
                break;
            case 'photo-jpeg':
                if (parts.length >= 6) {
                    const last = parts[parts.length - 1];
                    if (last) {
                        paths.add(last);
                    }
                }
                break;
            case 'layered':
                if (parts[3]) {
                    paths.add(parts[3]);
                }
                if (parts[4]) {
                    paths.add(parts[4]);
                }
                break;
            case 'layered-jpeg':
            case 'soft-layered-jpeg':
            case 'layered-color-jpeg':
                if (parts[4]) {
                    paths.add(parts[4]);
                }
                if (parts[5]) {
                    paths.add(parts[5]);
                }
                break;
            case 'affine-masked-layered-jpeg':
                if (parts[4]) {
                    paths.add(parts[4]);
                }
                if (parts[5]) {
                    paths.add(parts[5]);
                }
                if (parts[6]) {
                    paths.add(parts[6]);
                }
                break;
            default:
                break;
        }
    }
    return [...paths];
}

export interface IParsedCompactManifestFile {
    lines: string[];
    provenanceStampHex?: string | undefined;
}

/**
 * Parses any of the three compact manifest encodings accepted by the native
 * combiner CLI: TSV lines, JSON envelope (`{ provenanceStampHex, pages }`),
 * or JSONL (`evb-pdf-image-combine-jsonl` header line + tab-separated page lines).
 */
export function parseCompactManifestFileSync(manifestPath: string): IParsedCompactManifestFile {
    const raw = readFileSync(manifestPath, 'utf8');
    const trimmed = raw.trimStart();
    if (trimmed.startsWith('{')) {
        const newlineIndex = raw.indexOf('\n');
        const firstLine = newlineIndex >= 0 ? raw.slice(0, newlineIndex) : raw;
        try {
            const firstJson = JSON.parse(firstLine) as Record<string, unknown>;
            if (firstJson && firstJson.format === 'evb-pdf-image-combine-jsonl') {
                if (firstJson.schemaVersion !== 1) {
                    throw new PdfImageCombineHostNativeError(
                        'invalid-request',
                        `Unsupported compact JSONL manifest schemaVersion: ${String(firstJson.schemaVersion)}`,
                    );
                }
                const expectedCount = firstJson.pageCount;
                const lines = raw
                    .slice(newlineIndex >= 0 ? newlineIndex + 1 : raw.length)
                    .split(/\r?\n/u)
                    .map((line) => line.trimEnd())
                    .filter((line) => line.trim().length > 0);
                if (typeof expectedCount === 'number' && lines.length !== expectedCount) {
                    throw new PdfImageCombineHostNativeError(
                        'invalid-request',
                        `Compact JSONL manifest declared ${expectedCount} pages but contained ${lines.length}`,
                    );
                }
                return {
                    lines,
                    provenanceStampHex: typeof firstJson.provenanceStampHex === 'string' ? firstJson.provenanceStampHex : undefined,
                };
            }
        } catch (error) {
            if (error instanceof PdfImageCombineHostNativeError) {
                throw error;
            }
            // Pretty-printed JSON envelope; parse full payload below.
        }
        const parsed = JSON.parse(raw) as {
            provenanceStampHex?: string;
            pages?: Array<string | string[]>;
        };
        if (!Array.isArray(parsed.pages)) {
            throw new PdfImageCombineHostNativeError('invalid-request', 'Invalid compact image manifest JSON: missing pages');
        }
        const lines = parsed.pages
            .map((entry) => (Array.isArray(entry) ? entry.join('\t') : entry))
            .map((line) => line.trimEnd())
            .filter((line) => line.trim().length > 0);
        return {
            lines,
            provenanceStampHex: parsed.provenanceStampHex,
        };
    }

    const lines = raw
        .split(/\r?\n/u)
        .map((line) => line.trimEnd())
        .filter((line) => line.trim().length > 0);
    return {lines};
}

export interface IHostResolveWasmPathOptions {
    overridePath?: string | undefined;
    projectRoot?: string | undefined;
    currentDir?: string | undefined;
    isPackaged?: boolean | undefined;
    resourcesPath?: string | undefined;
}

function collectHostWasmPathCandidates(options?: IHostResolveWasmPathOptions): string[] {
    const candidates: string[] = [];
    const pushUnique = (value: string | undefined) => {
        if (typeof value === 'string' && value.trim().length > 0) {
            const normalized = resolve(value.trim());
            if (!candidates.includes(normalized)) {
                candidates.push(normalized);
            }
        }
    };

    pushUnique(options?.overridePath);
    pushUnique(process.env.EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH);

    const currentDir = options?.currentDir ?? __dirname;
    const isPackaged = options?.isPackaged ?? currentDir.includes('app.asar');
    if (isPackaged) {
        const resourcesPath = options?.resourcesPath ?? (process as NodeJS.Process & {resourcesPath?: string}).resourcesPath;
        if (resourcesPath) {
            pushUnique(join(resourcesPath, 'app.asar.unpacked', 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
            pushUnique(join(resourcesPath, 'app.asar', 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
        }
        pushUnique(join(currentDir, '..', 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
        return candidates;
    }

    const root = options?.projectRoot ?? resolve(__dirname, '..', '..');
    pushUnique(join(root, 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
    pushUnique(join(process.cwd(), 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
    pushUnique(join(currentDir, '..', 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
    pushUnique(join(currentDir, '..', '..', 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
    pushUnique(join(currentDir, '..', '..', '..', 'resources', 'wasm', PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME));
    pushUnique(join(root, 'native', 'target', 'wasm-host', 'wasm32-unknown-unknown', 'release', 'evb_pdf_image_combine.wasm'));
    pushUnique(join(process.cwd(), 'native', 'target', 'wasm-host', 'wasm32-unknown-unknown', 'release', 'evb_pdf_image_combine.wasm'));
    pushUnique(join(root, 'native', 'target-wasm-host', 'wasm32-unknown-unknown', 'release', 'evb_pdf_image_combine.wasm'));
    pushUnique(join(process.cwd(), 'native', 'target-wasm-host', 'wasm32-unknown-unknown', 'release', 'evb_pdf_image_combine.wasm'));
    return candidates;
}

export function tryResolvePdfImageCombineHostWasmPath(options?: IHostResolveWasmPathOptions): string | null {
    for (const candidate of collectHostWasmPathCandidates(options)) {
        if (existsSync(candidate)) {
            return candidate;
        }
    }
    return null;
}

export function resolvePdfImageCombineHostWasmPath(options?: IHostResolveWasmPathOptions): string {
    const resolved = tryResolvePdfImageCombineHostWasmPath(options);
    if (resolved) {
        return resolved;
    }
    const candidates = collectHostWasmPathCandidates(options);
    throw new PdfImageCombineHostNativeError(
        'io',
        `Could not locate ${PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME}. Checked: ${candidates.join(', ')}`,
    );
}

const cachedHostWasmDigests = new Map<string, {identity: string; sha256: string}>();
const cachedSharedHostRunners = new Map<string, {sha256: string; runner: IPdfImageCombineHostWasmRunner}>();
const HOST_WASM_ROLE = 'pdf-image-combine-host';

export function getPdfImageCombineHostWasmIdentity(options?: IHostResolveWasmPathOptions): string | null {
    const filePath = tryResolvePdfImageCombineHostWasmPath(options);
    if (!filePath) {
        return null;
    }
    try {
        const expected = readExpectedDesktopWasmSha256(HOST_WASM_ROLE);
        const identity = readWasmFileIdentitySync(filePath);
        if (identity === null) {
            return null;
        }
        const existing = cachedHostWasmDigests.get(filePath);
        if (existing?.identity === identity && existing.sha256 === expected) {
            return existing.sha256;
        }
        const {sha256} = readVerifiedWasmBytesSync({role: HOST_WASM_ROLE, filePath, expectedFileIdentity: identity});
        cachedHostWasmDigests.set(filePath, {identity, sha256});
        return sha256;
    } catch (error) {
        if (isWasmIntegrityError(error)) {
            throw error;
        }
        return null;
    }
}

export async function getCachedPdfImageCombineHostWasmModule(wasmPath?: string, expectedSha256?: string) {
    const filePath = resolvePdfImageCombineHostWasmPath({overridePath: wasmPath});
    return {wasmPath: filePath, ...(await loadVerifiedWasmModule({role: HOST_WASM_ROLE, filePath, expectedSha256}))};
}

export async function getSharedPdfImageCombineHostWasmRunner(wasmPath?: string): Promise<IPdfImageCombineHostWasmRunner> {
    const {wasmPath: resolvedPath, module, sha256} = await getCachedPdfImageCombineHostWasmModule(wasmPath);
    const existing = cachedSharedHostRunners.get(resolvedPath);
    if (existing && existing.sha256 === sha256) {
        return existing.runner;
    }
    existing?.runner.dispose();
    const runner = createPdfImageCombineHostWasmRunner(module);
    cachedSharedHostRunners.set(resolvedPath, {sha256, runner});
    return runner;
}

export const PDF_IMAGE_COMBINE_HOST_MAX_PARALLEL_WORKERS = 4;

export function resolveHostWasmParallelWorkerCount(
    pageSpecCount: number,
    maxWorkers?: number,
    logicalCpus = availableParallelism(),
): number {
    if (pageSpecCount <= 4) {
        return 1;
    }
    const cpuBound = Math.min(PDF_IMAGE_COMBINE_HOST_MAX_PARALLEL_WORKERS, Math.max(1, Math.floor(logicalCpus) - 1));
    const requested =
        typeof maxWorkers === 'number' && Number.isFinite(maxWorkers) ? Math.max(1, Math.min(cpuBound, Math.trunc(maxWorkers))) : cpuBound;
    return Math.min(requested, pageSpecCount);
}

interface IPreparedSingleSpecPlan {
    spec: {kind: 'image'; item: HostImageItem & {rotationDegrees: number}} | Extract<HostSinglePageSpec, {kind: 'compact-line'}>;
}

interface IPreparedHostBuildPlan extends IPreparedStagedHostPlan {
    maxInFlightBytes: number;
    pageSpecCount: number;
    perPageSpecs: IPreparedSingleSpecPlan[];
    requestPayload: {operation: Extract<HostCombineRequest['operation'], {kind: 'build-pdf'}>};
}

interface IPreparedStagedHostPlan {
    sourcePaths: readonly string[];
    maxOpenInputFds: number;
    preflightMaxInputBytes: number | null;
    requestPayload: HostCombineRequest;
}

interface IHostBuildRequestPolicyOptions {
    defaultDpi?: number | undefined;
    maxPages?: number | undefined;
    maxPixels?: number | undefined;
    maxBilevelPixels?: number | undefined;
    maxOutputBytes?: number | undefined;
    allowLargeOutput?: boolean | undefined;
    maxInputBytes?: number | undefined;
    preflightMaxInputBytes?: number | null | undefined;
    maxTiffFrames?: number | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
    provenanceStampHex?: string | undefined;
    imagePageWidthPoints?: number | undefined;
    sparseFiller?: IHostSparseFillerOptions | undefined;
}

function buildHostBuildPlan(
    sourcePaths: readonly string[],
    modePayload: HostPagesMode,
    perPageSpecs: IPreparedSingleSpecPlan[],
    buildOptions: IHostBuildRequestPolicyOptions,
    defaultMaxPagesFloor: number,
): IPreparedHostBuildPlan {
    const maxOpenInputFds = Math.max(1, buildOptions.maxOpenInputFds ?? DEFAULT_HOST_COMBINE_MAX_OPEN_INPUT_FDS);
    const maxInFlightBytes = buildOptions.maxInFlightBytes ?? DEFAULT_HOST_COMBINE_MAX_IN_FLIGHT_BYTES;
    const maxInputBytes = Math.max(1, buildOptions.maxInputBytes ?? DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES);
    const preflightMaxInputBytes = buildOptions.preflightMaxInputBytes === undefined ? maxInputBytes : buildOptions.preflightMaxInputBytes;
    const allowLargeOutput = buildOptions.allowLargeOutput ?? true;
    const maxOutputBytes = allowLargeOutput
        ? (buildOptions.maxOutputBytes ?? MAX_SAFE_OFFSET)
        : Math.min(buildOptions.maxOutputBytes ?? PDF_COMBINE_MAX_OUTPUT_BYTES, PDF_COMBINE_MAX_OUTPUT_BYTES);
    const maxExclusivePageBytes =
        buildOptions.maxExclusivePageBytes === undefined
            ? DEFAULT_HOST_COMBINE_MAX_EXCLUSIVE_PAGE_BYTES
            : buildOptions.maxExclusivePageBytes;

    return {
        sourcePaths,
        maxOpenInputFds,
        maxInFlightBytes,
        preflightMaxInputBytes,
        pageSpecCount: perPageSpecs.length,
        perPageSpecs,
        requestPayload: {
            operation: {
                kind: 'build-pdf',
                ...(buildOptions.defaultDpi === undefined ? {} : {defaultDpi: buildOptions.defaultDpi}),
                maxPages: buildOptions.maxPages ?? Math.max(defaultMaxPagesFloor, 500),
                maxPixels: buildOptions.maxPixels ?? DEFAULT_HOST_COMBINE_MAX_IMAGE_PIXELS,
                maxBilevelPixels: buildOptions.maxBilevelPixels ?? DEFAULT_HOST_COMBINE_MAX_BILEVEL_PIXELS,
                maxOutputBytes,
                allowLargeOutput,
                maxInputBytes,
                maxTiffFrames: buildOptions.maxTiffFrames ?? DEFAULT_HOST_COMBINE_MAX_TIFF_FRAMES,
                maxOpenInputFds,
                maxInFlightBytes,
                ...(maxExclusivePageBytes === null ? {} : {maxExclusivePageBytes}),
                ...(buildOptions.provenanceStampHex === undefined ? {} : {provenanceStampHex: buildOptions.provenanceStampHex}),
                ...(buildOptions.imagePageWidthPoints === undefined ? {} : {imagePageWidthPoints: buildOptions.imagePageWidthPoints}),
                ...(buildOptions.sparseFiller === undefined ? {} : {sparseFiller: buildOptions.sparseFiller}),
                mode: modePayload,
            },
        },
    };
}

function prepareImagesBuildPlan(
    inputPaths: readonly string[],
    rotationDegrees: readonly number[] | undefined,
    policyOptions: IHostBuildRequestPolicyOptions,
): IPreparedHostBuildPlan {
    if (inputPaths.length === 0) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'At least one image input is required');
    }
    if (rotationDegrees !== undefined && rotationDegrees.length !== inputPaths.length) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'Image transform list must contain one value per input');
    }
    const items = inputPaths.map((inputPath, index) => ({
        sourceIndex: index,
        fileName: basename(inputPath),
        rotationDegrees: rotationDegrees?.[index] ?? 0,
    }));
    const perPageSpecs: IPreparedSingleSpecPlan[] = items.map((item) => ({
        spec: {
            kind: 'image',
            item,
        },
    }));
    return buildHostBuildPlan(
        inputPaths,
        {
            kind: 'images',
            items,
        },
        perPageSpecs,
        policyOptions,
        inputPaths.length,
    );
}

function prepareCompactManifestBuildPlan(
    rawLines: readonly string[],
    policyOptions: IHostBuildRequestPolicyOptions,
): IPreparedHostBuildPlan {
    const lines = rawLines.map((line) => line.trimEnd()).filter((line) => line.trim().length > 0);
    if (lines.length === 0) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'At least one compact manifest line is required');
    }
    const uniquePaths = collectCompactManifestPlanePaths(lines);
    const sourceByPath = new Map<string, {key: string; sourceIndex: number; fileName: string}>();
    const sources = uniquePaths.map((planePath, index) => {
        const entry = {
            key: planePath,
            sourceIndex: index,
            fileName: basename(planePath),
        };
        sourceByPath.set(planePath, entry);
        return entry;
    });
    const perPageSpecs: IPreparedSingleSpecPlan[] = lines.map((line, index) => {
        const linePaths = collectCompactManifestPlanePaths([line]);
        const localSources = linePaths
            .map((p) => sourceByPath.get(p))
            .filter((entry): entry is {key: string; sourceIndex: number; fileName: string} => entry !== undefined);
        return {
            spec: {
                kind: 'compact-line',
                lineNumber: index + 1,
                pageNumber: index + 1,
                sources: localSources,
                line,
            },
        };
    });
    return buildHostBuildPlan(
        uniquePaths,
        {
            kind: 'compact-manifest',
            sources,
            lines,
        },
        perPageSpecs,
        policyOptions,
        lines.length,
    );
}

function prepareCompactManifestFileBuildPlan(manifestPath: string, policyOptions: IHostBuildRequestPolicyOptions): IPreparedHostBuildPlan {
    const parsed = parseCompactManifestFileSync(manifestPath);
    return prepareCompactManifestBuildPlan(parsed.lines, {
        ...policyOptions,
        provenanceStampHex: policyOptions.provenanceStampHex ?? parsed.provenanceStampHex,
    });
}

function prepareCombineTiffPlan(options: {
    inputPaths: readonly string[];
    dpi?: number | undefined;
    maxPages?: number | undefined;
    maxPixels?: number | undefined;
    maxInputBytes?: number | undefined;
    preflightMaxInputBytes?: number | null | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
}): IPreparedStagedHostPlan {
    if (options.inputPaths.length === 0) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'No pages available for TIFF export');
    }
    const maxOpenInputFds = Math.max(1, options.maxOpenInputFds ?? DEFAULT_HOST_COMBINE_MAX_OPEN_INPUT_FDS);
    const maxInputBytes = Math.max(1, options.maxInputBytes ?? DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES);
    const preflightMaxInputBytes = options.preflightMaxInputBytes === undefined ? maxInputBytes : options.preflightMaxInputBytes;
    const maxExclusivePageBytes =
        options.maxExclusivePageBytes === undefined ? DEFAULT_HOST_COMBINE_MAX_EXCLUSIVE_PAGE_BYTES : options.maxExclusivePageBytes;
    const dpi =
        typeof options.dpi === 'number' && Number.isFinite(options.dpi) && options.dpi > 0
            ? Math.max(1, Math.round(options.dpi))
            : undefined;
    return {
        sourcePaths: options.inputPaths,
        maxOpenInputFds,
        preflightMaxInputBytes,
        requestPayload: {
            operation: {
                kind: 'combine-tiff',
                items: options.inputPaths.map((inputPath, index) => ({
                    sourceIndex: index,
                    fileName: basename(inputPath),
                })),
                ...(dpi === undefined ? {} : {dpi}),
                maxPages: options.maxPages ?? Math.max(options.inputPaths.length, 10_000),
                maxPixels: options.maxPixels ?? DEFAULT_HOST_COMBINE_MAX_IMAGE_PIXELS,
                maxOpenInputFds,
                maxInFlightBytes: options.maxInFlightBytes ?? DEFAULT_HOST_COMBINE_MAX_IN_FLIGHT_BYTES,
                ...(maxExclusivePageBytes === null ? {} : {maxExclusivePageBytes}),
            },
        },
    };
}

function prepareConvertImagePlan(options: {
    format: THostConvertImageFormat;
    inputPath: string;
    dpi?: number | undefined;
    jpegQuality?: number | undefined;
    maxPixels?: number | undefined;
    maxInputBytes?: number | undefined;
    preflightMaxInputBytes?: number | null | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
}): IPreparedStagedHostPlan {
    if (!options.inputPath) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'An input image path is required');
    }
    const maxOpenInputFds = Math.max(1, options.maxOpenInputFds ?? DEFAULT_HOST_COMBINE_MAX_OPEN_INPUT_FDS);
    const maxInputBytes = Math.max(1, options.maxInputBytes ?? DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES);
    const preflightMaxInputBytes = options.preflightMaxInputBytes === undefined ? maxInputBytes : options.preflightMaxInputBytes;
    const maxExclusivePageBytes =
        options.maxExclusivePageBytes === undefined ? DEFAULT_HOST_COMBINE_MAX_EXCLUSIVE_PAGE_BYTES : options.maxExclusivePageBytes;
    const dpi =
        typeof options.dpi === 'number' && Number.isFinite(options.dpi) && options.dpi > 0
            ? Math.max(1, Math.round(options.dpi))
            : undefined;
    return {
        sourcePaths: [options.inputPath],
        maxOpenInputFds,
        preflightMaxInputBytes,
        requestPayload: {
            operation: {
                kind: 'convert-image',
                format: options.format,
                sourceIndex: 0,
                fileName: basename(options.inputPath),
                ...(dpi === undefined ? {} : {dpi}),
                ...(options.jpegQuality === undefined ? {} : {jpegQuality: Math.max(1, Math.min(100, Math.round(options.jpegQuality)))}),
                maxPixels: options.maxPixels ?? DEFAULT_HOST_COMBINE_MAX_IMAGE_PIXELS,
                maxOpenInputFds,
                maxInFlightBytes: options.maxInFlightBytes ?? DEFAULT_HOST_COMBINE_MAX_IN_FLIGHT_BYTES,
                ...(maxExclusivePageBytes === null ? {} : {maxExclusivePageBytes}),
            },
        },
    };
}

export async function loadPdfImageCombineHostWasmModule(wasmPath?: string): Promise<WebAssembly.Module> {
    return (await getCachedPdfImageCombineHostWasmModule(wasmPath)).module;
}

/**
 * Reusable single-threaded Node host runner over one compiled
 * `evb-pdf-image-combine-host.wasm` module with synchronous positional
 * `fs` imports (`evb_host`), lazy input opening with K4 alias checks,
 * staged atomic output publication, progress reporting, and cancellation.
 */
export function createPdfImageCombineHostWasmRunner(
    wasmModule: WebAssembly.Module,
    options: {
        highWaterBytes?: number | undefined;
    } = {},
): IPdfImageCombineHostWasmRunner {
    const highWaterBytes = options.highWaterBytes ?? defaultDesktopImageCombineWasmHighWaterBytes();
    let tool: INativeWasmStandardExports | null = null;
    let runnerPeakMemoryBytes = 0;

    function recordMemoryHighWater(session: IActiveHostSession | null) {
        const memBytes = tool?.memory.buffer.byteLength ?? 0;
        if (memBytes > runnerPeakMemoryBytes) {
            runnerPeakMemoryBytes = memBytes;
        }
        if (session && memBytes > session.wasmMemoryHighWaterBytes) {
            session.wasmMemoryHighWaterBytes = memBytes;
        }
    }

    function isSessionCancelled(session: IActiveHostSession): boolean {
        if (session.cancelled) {
            return true;
        }
        if (session.cancelFlag && Atomics.load(session.cancelFlag, 0) !== 0) {
            session.cancelled = true;
            return true;
        }
        if (session.isCancelled?.()) {
            session.cancelled = true;
            return true;
        }
        return false;
    }

    const host = createImageCombineHostBinder();

    function getTool(): INativeWasmStandardExports {
        if (!tool) {
            tool = instantiateImageCombineHost(wasmModule, host.imports);
            recordMemoryHighWater(null);
        }
        return tool;
    }

    function dispose() {
        tool = null;
    }

    function maybeRecycle() {
        if (tool && tool.memory.buffer.byteLength > highWaterBytes) {
            dispose();
        }
    }

    function runHostCall(requestPayload: HostCombineRequest, session: IActiveHostSession): Uint8Array {
        const request = textEncoder.encode(JSON.stringify(requestPayload));
        if (request.byteLength === 0 || request.byteLength > MAX_REQUEST_BYTES) {
            throw new PdfImageCombineHostNativeError('too-large', 'Image-combine host WASM request exceeds the admission ceiling');
        }
        const active = getTool();
        const pointer = active.alloc(request.byteLength);
        if (pointer === 0) {
            dispose();
            throw new PdfImageCombineHostNativeError('too-large', 'Image-combine host WASM could not allocate request memory');
        }
        recordMemoryHighWater(session);

        const {onProgress} = session;
        let resultCode: number;
        try {
            getCheckedWasmMemoryView(active.memory, pointer, request.byteLength, 'evb-pdf-image-combine-host request').set(request);
            resultCode = host.run(
                active.memory,
                {
                    inputs: fileHostInputs(session.inputs),
                    sink: session.sink,
                    isCancelled: () => isSessionCancelled(session),
                    observe: () => recordMemoryHighWater(session),
                    onProgress:
                        onProgress && ((processed, total) => onProgress(imageCombineProgress(processed, total, session.startedAtMs))),
                },
                () => active.run(pointer, request.byteLength),
            ).value;
            recordMemoryHighWater(session);
        } catch (error) {
            dispose();
            throw new PdfImageCombineHostNativeError(
                error instanceof WebAssembly.RuntimeError ? 'panic' : 'native-failure',
                error instanceof Error ? error.message : String(error),
                session.cancelled,
            );
        }

        try {
            if (resultCode !== 0) {
                const envelope = readHostErrorEnvelope(active, resultCode);
                throw new PdfImageCombineHostNativeError(envelope.code, envelope.message, session.cancelled);
            }
            const outputLength = active.outputLen();
            const outputBytes =
                outputLength === 0
                    ? new Uint8Array(0)
                    : getCheckedWasmMemoryView(
                          active.memory,
                          active.outputPtr(),
                          outputLength,
                          'evb-pdf-image-combine-host output',
                      ).slice();
            return outputBytes;
        } finally {
            try {
                active.free(pointer, request.byteLength);
            } catch {
                dispose();
            }
        }
    }

    function executeStagedBuild(
        plan: IPreparedStagedHostPlan,
        buildOptions: {
            outputPath: string;
            stagedOutputPath?: string | undefined;
            onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
            isCancelled?: (() => boolean) | undefined;
            cancelFlag?: Int32Array | undefined;
            injectSinkWriteError?: ((offset: number, length: number) => NodeJS.ErrnoException | null) | undefined;
        },
    ): IHostCombineResult {
        const startedAtMs = Date.now();
        const outputPath = buildOptions.outputPath;
        // Reject non-regular existing output paths (including unread FIFOs on Unix) before staging.
        inspectOutputIdentityNonBlocking(outputPath);

        const stagedPath = buildOptions.stagedOutputPath ?? createStagedSiblingPath(outputPath);
        let createdStagedFile = false;
        let stagedFd: number | null = null;
        let published = false;

        try {
            stagedFd = openSync(stagedPath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR, 0o600);
            createdStagedFile = true;
            const stagedStat = fstatSync(stagedFd, {bigint: true});

            const session = hostSession(
                {
                    sourcePaths: plan.sourcePaths,
                    maxOpenInputFds: plan.maxOpenInputFds,
                    preflightMaxInputBytes: plan.preflightMaxInputBytes,
                    outputPath,
                    stagedIdentity: {dev: stagedStat.dev, ino: stagedStat.ino, canon: canonicalPathBestEffort(stagedPath)},
                },
                {
                    sink: fileHostSink(stagedFd, buildOptions.injectSinkWriteError),
                    onProgress: buildOptions.onProgress,
                    isCancelled: buildOptions.isCancelled,
                    cancelFlag: buildOptions.cancelFlag,
                },
            );

            const rawResponse = runHostCall(plan.requestPayload, session);
            const wireResponse = parseHostBuildPdfResponseJson(textDecoder.decode(rawResponse));

            // Final cancellation check before fsync + atomic publication.
            if (isSessionCancelled(session)) {
                throw new PdfImageCombineHostNativeError('io', 'PDF image combine was cancelled', true);
            }

            const finalStagedStat = fstatSync(stagedFd);
            assertStagedOutputSize(wireResponse.bytesWritten, finalStagedStat.size);
            try {
                fsyncSync(stagedFd);
            } catch (error) {
                throw new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'flushing staged output'));
            }
            closeSync(stagedFd);
            stagedFd = null;

            publishStagedOutputSync(stagedPath, outputPath);
            published = true;

            const wasmLinearMemoryEndBytes = tool?.memory.buffer.byteLength ?? 0;
            const elapsedMs = Math.max(0, Date.now() - startedAtMs);
            return {
                outputPath,
                pageCount: wireResponse.pageCount,
                processedSpecs: wireResponse.processedSpecs,
                bytesWritten: wireResponse.bytesWritten,
                logicalOutputBytes: finalStagedStat.size,
                allocatedOutputDiskBytes: finalStagedStat.blocks * 512,
                peakOpenFds: wireResponse.peakOpenFds,
                peakInFlightBytes: wireResponse.peakInFlightBytes,
                exclusiveAdmissions: wireResponse.exclusiveAdmissions,
                wasmLinearMemoryHighWaterBytes: session.wasmMemoryHighWaterBytes,
                wasmLinearMemoryEndBytes,
                elapsedMs,
                workerCount: 1,
            };
        } finally {
            if (stagedFd !== null) {
                try {
                    closeSync(stagedFd);
                } catch {
                    // Ignore close failure on unwind.
                }
            }
            if (createdStagedFile && !published) {
                unlinkBestEffortSync(stagedPath);
            }
        }
    }

    function executeStagedConvertImage(plan: IPreparedStagedHostPlan, convertOptions: IHostConvertImageOptions): IHostConvertImageResult {
        const startedAtMs = Date.now();
        const outputPath = convertOptions.outputPath;
        inspectOutputIdentityNonBlocking(outputPath);

        const stagedPath = convertOptions.stagedOutputPath ?? createStagedSiblingPath(outputPath);
        let createdStagedFile = false;
        let stagedFd: number | null = null;
        let published = false;

        try {
            stagedFd = openSync(stagedPath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR, 0o600);
            createdStagedFile = true;
            const stagedStat = fstatSync(stagedFd, {bigint: true});

            const session = hostSession(
                {
                    sourcePaths: plan.sourcePaths,
                    maxOpenInputFds: plan.maxOpenInputFds,
                    preflightMaxInputBytes: plan.preflightMaxInputBytes,
                    outputPath,
                    stagedIdentity: {dev: stagedStat.dev, ino: stagedStat.ino, canon: canonicalPathBestEffort(stagedPath)},
                },
                {
                    sink: fileHostSink(stagedFd, convertOptions.injectSinkWriteError),
                    isCancelled: convertOptions.isCancelled,
                    cancelFlag: convertOptions.cancelFlag,
                },
            );

            const rawResponse = runHostCall(plan.requestPayload, session);
            const wireResponse = parseHostConvertImageResponseJson(textDecoder.decode(rawResponse));

            if (isSessionCancelled(session)) {
                throw new PdfImageCombineHostNativeError('io', 'Image conversion was cancelled', true);
            }

            const finalStagedStat = fstatSync(stagedFd);
            assertStagedOutputSize(wireResponse.bytesWritten, finalStagedStat.size);
            try {
                fsyncSync(stagedFd);
            } catch (error) {
                throw new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'flushing staged image output'));
            }
            closeSync(stagedFd);
            stagedFd = null;

            publishStagedOutputSync(stagedPath, outputPath);
            published = true;

            const wasmLinearMemoryEndBytes = tool?.memory.buffer.byteLength ?? 0;
            const elapsedMs = Math.max(0, Date.now() - startedAtMs);
            return {
                outputPath,
                width: wireResponse.width,
                height: wireResponse.height,
                channels: wireResponse.channels,
                bytesWritten: wireResponse.bytesWritten,
                logicalOutputBytes: finalStagedStat.size,
                allocatedOutputDiskBytes: finalStagedStat.blocks * 512,
                wasmLinearMemoryHighWaterBytes: session.wasmMemoryHighWaterBytes,
                wasmLinearMemoryEndBytes,
                elapsedMs,
            };
        } finally {
            if (stagedFd !== null) {
                try {
                    closeSync(stagedFd);
                } catch {
                    // Ignore close failure on unwind.
                }
            }
            if (createdStagedFile && !published) {
                unlinkBestEffortSync(stagedPath);
            }
        }
    }

    function combineImagesToFile(combineOptions: IHostCombineImagesOptions): IHostCombineResult {
        const plan = prepareImagesBuildPlan(combineOptions.inputPaths, combineOptions.rotationDegrees, combineOptions);
        return executeStagedBuild(plan, combineOptions);
    }

    function combineCompactManifestToFile(combineOptions: IHostCombineCompactManifestOptions): IHostCombineResult {
        const plan = prepareCompactManifestBuildPlan(combineOptions.lines, combineOptions);
        return executeStagedBuild(plan, combineOptions);
    }

    function combineCompactManifestFileToFile(manifestPath: string, combineOptions: IHostCombineCommonOptions): IHostCombineResult {
        const plan = prepareCompactManifestFileBuildPlan(manifestPath, combineOptions);
        return executeStagedBuild(plan, combineOptions);
    }

    function combineTiffToFile(tiffOptions: IHostCombineTiffOptions): IHostCombineResult {
        const plan = prepareCombineTiffPlan(tiffOptions);
        return executeStagedBuild(plan, tiffOptions);
    }

    function convertImageToFile(convertOptions: IHostConvertImageOptions): IHostConvertImageResult {
        const plan = prepareConvertImagePlan(convertOptions);
        return executeStagedConvertImage(plan, convertOptions);
    }

    function probeNetpbmFile(probeOptions: IHostProbeNetpbmOptions): IHostNetpbmProbeResult {
        const session = hostSession(
            {
                sourcePaths: [probeOptions.inputPath],
                maxOpenInputFds: 2,
                preflightMaxInputBytes:
                    probeOptions.maxInputBytes === undefined ? DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES : probeOptions.maxInputBytes,
                outputPath: null,
                stagedIdentity: null,
            },
            {isCancelled: probeOptions.isCancelled},
        );
        const raw = runHostCall(
            {
                operation: {
                    kind: 'probe-netpbm',
                    sourceIndex: 0,
                    maxPixels: probeOptions.maxPixels ?? DEFAULT_HOST_COMBINE_MAX_IMAGE_PIXELS,
                },
            },
            session,
        );
        return parseHostNetpbmProbeResponseJson(textDecoder.decode(raw));
    }

    function combineImagesToBytes(combineOptions: IHostCombineImagesToBytesOptions): {
        bytes: Uint8Array;
        result: IHostCombineResult;
    } {
        const tempOutputPath = join(combineOptions.stagingDir, `.evb-combine-bytes-${process.pid}-${randomUUID()}.pdf`);
        try {
            const result = combineImagesToFile({
                outputPath: tempOutputPath,
                inputPaths: combineOptions.inputPaths,
                rotationDegrees: combineOptions.rotationDegrees,
                defaultDpi: combineOptions.defaultDpi,
                maxPages: combineOptions.maxPages,
                maxPixels: combineOptions.maxPixels,
                maxBilevelPixels: combineOptions.maxBilevelPixels,
                maxOutputBytes: Math.min(combineOptions.maxOutputBytes ?? PDF_COMBINE_MAX_OUTPUT_BYTES, PDF_COMBINE_MAX_OUTPUT_BYTES),
                allowLargeOutput: false,
                maxInputBytes: combineOptions.maxInputBytes,
                maxTiffFrames: combineOptions.maxTiffFrames,
                maxOpenInputFds: combineOptions.maxOpenInputFds,
                maxInFlightBytes: combineOptions.maxInFlightBytes,
                maxExclusivePageBytes: combineOptions.maxExclusivePageBytes,
                imagePageWidthPoints: combineOptions.imagePageWidthPoints,
                onProgress: combineOptions.onProgress,
                isCancelled: combineOptions.isCancelled,
            });
            const bytes = new Uint8Array(readFileSync(tempOutputPath));
            return {
                bytes,
                result,
            };
        } finally {
            unlinkBestEffortSync(tempOutputPath);
        }
    }

    function readHostSourceRange(rangeOptions: IHostReadRangeOptions): Uint8Array {
        const session = hostSession(
            {sourcePaths: [rangeOptions.path], maxOpenInputFds: 2, preflightMaxInputBytes: null, outputPath: null, stagedIdentity: null},
            {isCancelled: rangeOptions.isCancelled},
        );
        return runHostCall(
            {
                operation: {
                    kind: 'read-source-range',
                    sourceIndex: 0,
                    offset: rangeOptions.offset,
                    len: rangeOptions.length,
                },
            },
            session,
        );
    }

    return {
        combineImagesToFile,
        combineCompactManifestToFile,
        combineCompactManifestFileToFile,
        combineImagesToBytes,
        combineTiffToFile,
        convertImageToFile,
        probeNetpbmFile,
        readHostSourceRange,
        memoryBytes: () => tool?.memory.buffer.byteLength ?? 0,
        peakMemoryBytes: () => runnerPeakMemoryBytes,
        maybeRecycle,
        dispose,
    };
}

export interface IHostWasmWorkerCancellationResult {
    terminated: true;
    terminationExitCode: number;
    stagedPath: string;
    stagedCleanedUpAfterTermination: boolean;
    cancelToReleaseMs: number;
}

export interface IHostWasmParallelDispatchEvent {
    seq: number;
    phase: 'start' | 'end';
    activeCount: number;
    exclusive: boolean;
    estimatedBytes: number;
    activeReservedBytes: number;
    bufferedReorderBytes: number;
}

export interface IHostWasmWorkerRunOptions extends IHostBuildRequestPolicyOptions {
    wasmPath?: string | undefined;
    outputPath: string;
    stagedOutputPath?: string | undefined;
    inputPaths?: readonly string[] | undefined;
    compactManifestLines?: readonly string[] | undefined;
    compactManifestPath?: string | undefined;
    rotationDegrees?: readonly number[] | undefined;
    /** Optional upper bound on parallel page-preparation workers (clamped to 1..=min(4, max(1, cpus - 1))). */
    maxWorkers?: number | undefined;
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    /** Receives a promise that settles `true` only once all spawned workers have exited (K1/K7). */
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
    /** Optional artificial delay (ms) between pages inside the worker for deterministic abort testing. */
    debugDelayPerPageMs?: number | undefined;
    /** Optional diagnostic hook observing coordinator dispatch/completion admission state in tests. */
    debugOnDispatch?: ((event: IHostWasmParallelDispatchEvent) => void) | undefined;
    /** Optional worker constructor override for deterministic failure-injection tests. */
    createWorker?: ((fileName: string, options: WorkerOptions) => Worker) | undefined;
}

export interface IHostWasmTiffWorkerOptions {
    wasmPath?: string | undefined;
    inputPaths: readonly string[];
    outputPath: string;
    stagedOutputPath?: string | undefined;
    dpi?: number | undefined;
    maxPages?: number | undefined;
    maxPixels?: number | undefined;
    maxInputBytes?: number | undefined;
    preflightMaxInputBytes?: number | null | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
}

export interface IHostWasmConvertImageWorkerOptions {
    wasmPath?: string | undefined;
    format: THostConvertImageFormat;
    inputPath: string;
    outputPath: string;
    stagedOutputPath?: string | undefined;
    dpi?: number | undefined;
    jpegQuality?: number | undefined;
    maxPixels?: number | undefined;
    maxInputBytes?: number | undefined;
    preflightMaxInputBytes?: number | null | undefined;
    maxOpenInputFds?: number | undefined;
    maxInFlightBytes?: number | undefined;
    maxExclusivePageBytes?: number | null | undefined;
    signal?: AbortSignal | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
}

export interface IHostWasmProbeNetpbmWorkerOptions {
    wasmPath?: string | undefined;
    inputPath: string;
    maxPixels?: number | undefined;
    maxInputBytes?: number | null | undefined;
    signal?: AbortSignal | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
}

function createAbortError(message: string): PdfImageCombineHostNativeError {
    const abortError = new PdfImageCombineHostNativeError('io', message, true);
    abortError.name = 'AbortError';
    return abortError;
}

interface IInspectedSourceMeta {
    fileSize: number;
    isTiff: boolean;
    format: 'netpbm' | 'png' | 'jpeg' | 'bmp' | 'tiff' | 'other';
    width: number;
    height: number;
    channels: number;
    rawDecodedBytes: number;
}

function isTiffHeaderMagic(buf: Uint8Array, len: number): boolean {
    if (len < 4) {
        return false;
    }
    return (
        (buf[0] === 0x49 && buf[1] === 0x49 && (buf[2] === 0x2a || buf[2] === 0x2b) && buf[3] === 0x00) ||
        (buf[0] === 0x4d && buf[1] === 0x4d && buf[2] === 0x00 && (buf[3] === 0x2a || buf[3] === 0x2b))
    );
}

function inspectHostSourceMeta(filePath: string, fileName: string): IInspectedSourceMeta {
    const extIsTiff = /\.(?:tif|tiff)$/iu.test(fileName);
    const nonBlock = typeof fsConstants.O_NONBLOCK === 'number' ? fsConstants.O_NONBLOCK : 0;
    let fd: number | null = null;
    try {
        fd = openSync(filePath, fsConstants.O_RDONLY | nonBlock);
        const st = fstatSync(fd);
        if (!st.isFile()) {
            return {
                fileSize: 0,
                isTiff: extIsTiff,
                format: extIsTiff ? 'tiff' : 'other',
                width: 0,
                height: 0,
                channels: 0,
                rawDecodedBytes: 0,
            };
        }
        const fileSize = Math.max(0, st.size);
        const descriptor = fd;
        const read = (offset: number, length: number) => {
            const bytes = Buffer.allocUnsafe(length);
            return bytes.subarray(0, readSync(descriptor, bytes, 0, length, offset));
        };
        const header = read(0, Math.min(4, fileSize));
        if (isTiffHeaderMagic(header, header.length) || extIsTiff) {
            return {fileSize, isTiff: true, format: 'tiff', width: 0, height: 0, channels: 0, rawDecodedBytes: fileSize};
        }
        const metadata = readRasterImageMetadataByRange(fileSize, read);
        if (metadata?.format === 'netpbm' || metadata?.format === 'png' || metadata?.format === 'bmp' || metadata?.format === 'jpeg') {
            const {format, width, height} = metadata;
            const channels = format === 'bmp' ? 3 : (metadata.channels ?? 3);
            const rawDecodedBytes =
                format === 'netpbm' && metadata.bitsPerSample === 1 ? Math.ceil(width / 8) * height : width * height * channels;
            return {fileSize, isTiff: false, format, width, height, channels, rawDecodedBytes};
        }
        if (header[0] === 0xff && header[1] === 0xd8) {
            return {fileSize, isTiff: false, format: 'jpeg', width: 0, height: 0, channels: 3, rawDecodedBytes: fileSize};
        }
        return {fileSize, isTiff: false, format: 'other', width: 0, height: 0, channels: 0, rawDecodedBytes: fileSize};
    } catch {
        return {fileSize: 0, isTiff: extIsTiff, format: extIsTiff ? 'tiff' : 'other', width: 0, height: 0, channels: 0, rawDecodedBytes: 0};
    } finally {
        if (fd !== null) {
            try {
                closeSync(fd);
            } catch {
                // Ignore close failure during pre-dispatch inspection.
            }
        }
    }
}

const OPTIMIZED_HUFFMAN_MAX_PIXELS = 16_000_000;

function estimateJpegEncodeWorkingSetBytes(width: number, height: number, channels: number): number {
    if (width <= 0 || height <= 0) {
        return 0;
    }
    const comps = channels === 1 ? 1 : 3;
    const mcu = comps === 1 ? 8 : 16;
    const bufferWidth = Math.ceil(width / mcu) * mcu;
    if (width * height <= OPTIMIZED_HUFFMAN_MAX_PIXELS) {
        const bufferHeight = Math.ceil(height / mcu) * mcu;
        // Matches Rust `estimate_jpeg_encode_working_set_bytes`: full-frame padded `row` (`u8`) + `blocks` (`[i16; 64]`).
        return bufferWidth * bufferHeight * comps * 3;
    }
    return bufferWidth * mcu * comps;
}

function estimateSourcePrepareFootprintBytes(
    meta: IInspectedSourceMeta,
    options: {rotated?: boolean; bilevelProcessing?: boolean; jpegEncoding?: boolean},
): number {
    if (meta.fileSize <= 0 && meta.rawDecodedBytes <= 0) {
        return 0;
    }
    const baseLoaded = meta.fileSize;
    const isBytePerChannelRaster = meta.rawDecodedBytes >= meta.width * meta.height;
    const jpegExtra =
        options.jpegEncoding && isBytePerChannelRaster ? estimateJpegEncodeWorkingSetBytes(meta.width, meta.height, meta.channels) : 0;
    if (meta.format === 'netpbm') {
        const raster = Math.max(baseLoaded, meta.rawDecodedBytes);
        const bwExtra = options.bilevelProcessing ? meta.width * meta.height * 3 : 0;
        // Loaded raster + Flate/JPEG/bilevel encode working set (matches Rust estimate_loaded_spec_decode_bytes).
        return raster + meta.rawDecodedBytes + bwExtra + jpegExtra;
    }
    if (meta.format === 'jpeg') {
        if (options.rotated || options.bilevelProcessing || options.jpegEncoding) {
            return baseLoaded + meta.rawDecodedBytes * 2 + jpegExtra;
        }
        // Unrotated JPEG passes compressed bytes straight through to PDF.
        return baseLoaded;
    }
    if (meta.format === 'png' || meta.format === 'bmp') {
        return baseLoaded + meta.rawDecodedBytes * 2 + jpegExtra;
    }
    return Math.max(baseLoaded * 2, meta.rawDecodedBytes) + jpegExtra;
}

function inspectPlanSources(plan: IPreparedHostBuildPlan): IInspectedSourceMeta[] {
    const fileNames = new Array<string>(plan.sourcePaths.length);
    for (const specPlan of plan.perPageSpecs) {
        if (specPlan.spec.kind === 'image') {
            fileNames[specPlan.spec.item.sourceIndex] = specPlan.spec.item.fileName;
        } else {
            for (const src of specPlan.spec.sources) {
                fileNames[src.sourceIndex] = src.fileName;
            }
        }
    }
    return plan.sourcePaths.map((sourcePath, index) => inspectHostSourceMeta(sourcePath, fileNames[index] ?? basename(sourcePath)));
}

function planHasTiffImageSpec(plan: IPreparedHostBuildPlan, sourceMetas: readonly IInspectedSourceMeta[]): boolean {
    for (const specPlan of plan.perPageSpecs) {
        if (specPlan.spec.kind === 'image') {
            const meta = sourceMetas[specPlan.spec.item.sourceIndex];
            if (meta?.isTiff || /\.(?:tif|tiff)$/iu.test(specPlan.spec.item.fileName)) {
                return true;
            }
        }
    }
    return false;
}

function estimateSingleSpecPrepareBytes(specPlan: IPreparedSingleSpecPlan, sourceMetas: readonly IInspectedSourceMeta[]): number {
    if (specPlan.spec.kind === 'image') {
        const meta = sourceMetas[specPlan.spec.item.sourceIndex];
        if (!meta) {
            return 0;
        }
        const rotated = ((specPlan.spec.item.rotationDegrees % 360) + 360) % 360 !== 0;
        return estimateSourcePrepareFootprintBytes(meta, {rotated});
    }
    const lineKind = specPlan.spec.line.split('\t', 1)[0] ?? '';
    const bilevelProcessing = lineKind === 'image-bw';
    const jpegEncoding = lineKind.endsWith('-jpeg');
    let total = 0;
    const seen = new Set<number>();
    for (const src of specPlan.spec.sources) {
        if (seen.has(src.sourceIndex)) {
            continue;
        }
        seen.add(src.sourceIndex);
        const meta = sourceMetas[src.sourceIndex];
        if (meta) {
            total += estimateSourcePrepareFootprintBytes(meta, {bilevelProcessing, jpegEncoding});
        }
    }
    return total;
}

function readPreparedBatchHeaderMetrics(payload: Uint8Array): {
    peakOpenFds: number;
    peakInFlightBytes: number;
    exclusiveAdmissions: number;
} {
    // EVBPP01\0 header layout: 8-byte magic + u32 peak_open_fds + u64 peak_in_flight_bytes + u32 exclusive_admissions + u32 page_count.
    if (payload.byteLength < 28) {
        return {peakOpenFds: 0, peakInFlightBytes: payload.byteLength, exclusiveAdmissions: 0};
    }
    const view = new DataView(payload.buffer, payload.byteOffset, 28);
    const peakOpenFds = view.getUint32(8, true);
    const peakInFlightBytes = Number(view.getBigUint64(12, true));
    const exclusiveAdmissions = view.getUint32(20, true);
    return {peakOpenFds, peakInFlightBytes, exclusiveAdmissions};
}

const DECIMAL_UINT_PATTERN = /^\d+$/u;

export function serializeWorkerFileIdentity(identity: IWorkerFileIdentity): ISerializedWorkerFileIdentity {
    return {
        dev: identity.dev.toString(10),
        ino: identity.ino.toString(10),
        canon: identity.canon,
    };
}

export function deserializeWorkerFileIdentity(serialized: ISerializedWorkerFileIdentity): IWorkerFileIdentity {
    if (!DECIMAL_UINT_PATTERN.test(serialized.dev) || !DECIMAL_UINT_PATTERN.test(serialized.ino)) {
        throw new PdfImageCombineHostNativeError('native-failure', 'Invalid staged file identity received from worker');
    }
    return {
        dev: BigInt(serialized.dev),
        ino: BigInt(serialized.ino),
        canon: serialized.canon,
    };
}

export function sameWorkerFileIdentity(left: IWorkerFileIdentity, right: IWorkerFileIdentity): boolean {
    if (left.ino !== 0n && right.ino !== 0n) {
        return left.dev === right.dev && left.ino === right.ino;
    }
    return isSameCanonicalPath(left.canon, right.canon);
}

function statMatchesWorkerFileIdentity(
    stat: {isFile(): boolean; dev: bigint; ino: bigint},
    filePath: string,
    expectedIdentity: IWorkerFileIdentity,
): boolean {
    if (!stat.isFile()) {
        return false;
    }
    if (expectedIdentity.ino !== 0n && stat.ino !== 0n) {
        return stat.dev === expectedIdentity.dev && stat.ino === expectedIdentity.ino;
    }
    return isSameCanonicalPath(canonicalPathBestEffort(filePath), expectedIdentity.canon);
}

function createStagingFileExclusively(stagedOutputPath: string): IWorkerFileIdentity {
    let fd: number | null = null;
    try {
        fd = openSync(stagedOutputPath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR, 0o600);
        const st = fstatSync(fd, {bigint: true});
        return {
            dev: st.dev,
            ino: st.ino,
            canon: canonicalPathBestEffort(stagedOutputPath),
        };
    } catch (error) {
        const errnoCode = (error as NodeJS.ErrnoException | null)?.code;
        throw new PdfImageCombineHostNativeError(
            'io',
            formatWriteErrnoMessage(error, 'creating staged output'),
            false,
            typeof errnoCode === 'string' ? errnoCode : undefined,
        );
    } finally {
        if (fd !== null) {
            try {
                closeSync(fd);
            } catch {
                // Ignore close failure on unwind.
            }
        }
    }
}

export function prepareExclusiveStagedOutput(
    outputPath: string,
    stagedOutputPath?: string,
): {stagedOutputPath: string; stagedIdentity: IWorkerFileIdentity} {
    inspectOutputIdentityNonBlocking(outputPath);
    const resolvedStagedPath = stagedOutputPath ?? createStagedSiblingPath(outputPath);
    const stagedIdentity = createStagingFileExclusively(resolvedStagedPath);
    return {
        stagedOutputPath: resolvedStagedPath,
        stagedIdentity,
    };
}

export function discardOwnedStagedOutput(stagedOutputPath: string, expectedIdentity: IWorkerFileIdentity | null): void {
    unlinkOwnedStagedFileSync(stagedOutputPath, expectedIdentity);
}

export async function validateAndPublishStagedOutput(params: {
    outputPath: string;
    stagedOutputPath: string;
    expectedIdentity: IWorkerFileIdentity;
    expectedBytesWritten: number;
    maxOutputBytes?: number | undefined;
    signal?: AbortSignal | undefined;
    cancelMessage?: string | undefined;
}): Promise<{logicalOutputBytes: number; allocatedOutputDiskBytes: number}> {
    if (params.maxOutputBytes !== undefined && params.expectedBytesWritten > params.maxOutputBytes) {
        throw new PdfImageCombineHostNativeError(
            'too-large',
            `Staged image-combine output exceeds maximum allowed size (${params.expectedBytesWritten} > ${params.maxOutputBytes})`,
        );
    }
    try {
        const stagedFile = await open(params.stagedOutputPath, fsConstants.O_RDWR);
        try {
            const stagedStat = await stagedFile.stat({bigint: true});
            if (!statMatchesWorkerFileIdentity(stagedStat, params.stagedOutputPath, params.expectedIdentity)) {
                throw new PdfImageCombineHostNativeError('native-failure', 'Staged image-combine output identity changed');
            }
            assertStagedOutputSize(params.expectedBytesWritten, Number(stagedStat.size));
            await stagedFile.sync();
        } finally {
            await stagedFile.close();
        }
        if (params.signal?.aborted) {
            throw createAbortError(params.cancelMessage ?? 'PDF image combine was cancelled');
        }
        const finalStagedStat = lstatSync(params.stagedOutputPath, {bigint: true});
        if (!statMatchesWorkerFileIdentity(finalStagedStat, params.stagedOutputPath, params.expectedIdentity)) {
            throw new PdfImageCombineHostNativeError('native-failure', 'Staged image-combine output identity changed');
        }
        assertStagedOutputSize(params.expectedBytesWritten, Number(finalStagedStat.size));
        publishStagedOutputSync(params.stagedOutputPath, params.outputPath);
        return {
            logicalOutputBytes: Number(finalStagedStat.size),
            allocatedOutputDiskBytes: Number(finalStagedStat.blocks) * 512,
        };
    } catch (error) {
        if (error instanceof PdfImageCombineHostNativeError) {
            throw error;
        }
        throw new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'flushing or publishing staged output'));
    }
}

interface ISingleStagedHostWorkerParams extends IPreparedStagedHostPlan {
    wasmModule: WebAssembly.Module;
    outputPath: string | null;
    stagedOutputPath: string | null;
    stagedIdentity: IWorkerFileIdentity | null;
    stagedHostWorkerPath?: string | undefined;
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
    debugDelayPerPageMs?: number | undefined;
}

const stagedWorkerMetricsSchema = v.strictObject({
    wasmLinearMemoryHighWaterBytes: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    wasmLinearMemoryEndBytes: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    elapsedMs: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
});

function runSingleStagedHostWorkerRaw(
    params: ISingleStagedHostWorkerParams & {responseKind: 'combine'},
): Promise<IHostStagedOnlyCombineReceipt>;
function runSingleStagedHostWorkerRaw(
    params: ISingleStagedHostWorkerParams & {responseKind: 'convert'},
): Promise<IHostStagedOnlyConvertReceipt>;
function runSingleStagedHostWorkerRaw(params: ISingleStagedHostWorkerParams & {responseKind: 'probe'}): Promise<IHostNetpbmProbeResult>;
async function runSingleStagedHostWorkerRaw(
    params: ISingleStagedHostWorkerParams & {responseKind: 'combine' | 'convert' | 'probe'},
): Promise<IHostStagedOnlyCombineReceipt | IHostStagedOnlyConvertReceipt | IHostNetpbmProbeResult> {
    if (params.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }

    const {stagedOutputPath, stagedIdentity} = params;
    const cancelBuffer = new SharedArrayBuffer(4);
    const cancelFlag = new Int32Array(cancelBuffer);

    return new Promise((resolvePromise, rejectPromise) => {
        type TWorkerOutcome =
            | {
                  kind: 'staged';
                  result: HostBuildPdfResponse | HostConvertImageResponse;
                  metrics: v.InferOutput<typeof stagedWorkerMetricsSchema>;
              }
            | {kind: 'probe'; result: IHostNetpbmProbeResult}
            | {kind: 'error'; error: Error};

        let settled = false;
        let abortRequested = false;
        let workerExited = false;
        let outcome: TWorkerOutcome | null = null;
        let terminatingPromise: Promise<number> | null = null;
        const exitProof = Promise.withResolvers<boolean>();

        let worker: Worker;
        try {
            const workerPath = params.stagedHostWorkerPath ?? resolveImageCombineWorkerPath('pdf-image-combine-staged-host-worker.js');
            worker = new Worker(workerPath, {
                workerData: {
                    wasmModule: params.wasmModule,
                    outputPath: params.outputPath,
                    stagedOutputPath,
                    stagedIdentity,
                    sourcePaths: params.sourcePaths,
                    maxOpenInputFds: params.maxOpenInputFds,
                    preflightMaxInputBytes: params.preflightMaxInputBytes,
                    requestPayload: params.requestPayload,
                    cancelBuffer,
                    debugDelayPerPageMs: params.debugDelayPerPageMs ?? 0,
                } satisfies IStagedHostWorkerData,
            });
        } catch (error) {
            exitProof.resolve(true);
            params.onTerminationProof?.(exitProof.promise);
            rejectPromise(
                error instanceof PdfImageCombineHostNativeError
                    ? error
                    : new PdfImageCombineHostNativeError('native-failure', error instanceof Error ? error.message : String(error)),
            );
            return;
        }
        params.onTerminationProof?.(exitProof.promise);

        const cleanupListener = () => {
            params.signal?.removeEventListener('abort', onAbort);
        };

        const terminateWorkerOnce = () => {
            if (!workerExited && !terminatingPromise) {
                terminatingPromise = worker.terminate();
            }
        };

        const onAbort = () => {
            if (settled) {
                return;
            }
            abortRequested = true;
            Atomics.store(cancelFlag, 0, 1);
            Atomics.notify(cancelFlag, 0);
            terminateWorkerOnce();
        };

        params.signal?.addEventListener('abort', onAbort, {once: true});

        const finalizeAfterExit = async (exitCode: number) => {
            if (terminatingPromise) {
                try {
                    await terminatingPromise;
                } catch {
                    // Worker exit was already observed.
                }
            }
            if (settled) {
                return;
            }
            settled = true;
            cleanupListener();

            try {
                if (abortRequested || params.signal?.aborted) {
                    throw createAbortError('PDF image combine was cancelled');
                }
                if (outcome?.kind === 'error') {
                    throw outcome.error;
                }
                if (outcome?.kind === 'probe') {
                    resolvePromise(outcome.result);
                    return;
                }
                if (!outcome || !stagedOutputPath || !stagedIdentity || params.outputPath === null) {
                    throw new PdfImageCombineHostNativeError(
                        'native-failure',
                        `PDF image combine host worker exited unexpectedly with code ${exitCode}`,
                    );
                }
                const {result, metrics} = outcome;
                const finalStagedStat = lstatSync(stagedOutputPath, {bigint: true});
                if (!statMatchesWorkerFileIdentity(finalStagedStat, stagedOutputPath, stagedIdentity)) {
                    throw new PdfImageCombineHostNativeError('native-failure', 'Staged image-combine output identity changed');
                }
                assertStagedOutputSize(result.bytesWritten, Number(finalStagedStat.size));
                const verifiedIdentity: IWorkerFileIdentity = {
                    dev: finalStagedStat.dev,
                    ino: finalStagedStat.ino,
                    canon: canonicalPathBestEffort(stagedOutputPath) ?? stagedIdentity.canon,
                };
                if (params.responseKind === 'combine') {
                    resolvePromise({
                        stagedOutputPath,
                        stagedIdentity: serializeWorkerFileIdentity(verifiedIdentity),
                        result: result as HostBuildPdfResponse,
                        metrics: {...metrics, workerCount: 1},
                    });
                } else {
                    resolvePromise({
                        stagedOutputPath,
                        stagedIdentity: serializeWorkerFileIdentity(verifiedIdentity),
                        result: result as HostConvertImageResponse,
                        metrics,
                    });
                }
            } catch (error) {
                rejectPromise(
                    error instanceof PdfImageCombineHostNativeError || (outcome?.kind === 'error' && error === outcome.error)
                        ? error
                        : new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'verifying staged output')),
                );
            } finally {
                // The caller can release its staging directory after this proof settles.
                exitProof.resolve(true);
            }
        };

        worker.on('message', (message: unknown) => {
            if (settled || !message || typeof message !== 'object') {
                return;
            }
            const record = message as TStagedHostWorkerMessage;
            if (record.type === 'progress') {
                if (params.onProgress) {
                    try {
                        params.onProgress(record.progress);
                    } catch (error) {
                        outcome ??= {
                            kind: 'error',
                            error: error instanceof Error ? error : new Error(String(error)),
                        };
                        Atomics.store(cancelFlag, 0, 1);
                        Atomics.notify(cancelFlag, 0);
                        terminateWorkerOnce();
                    }
                }
                return;
            }
            if (outcome || (record.type !== 'staged' && record.type !== 'error')) {
                return;
            }
            try {
                if (record.type === 'error') {
                    const envelope = v.parse(NATIVE_ERROR_ENVELOPE_SCHEMA, record.envelope);
                    const cancelled = record.cancelled === true;
                    const error = new PdfImageCombineHostNativeError(envelope.code, envelope.message, cancelled);
                    if (cancelled) {
                        error.name = 'AbortError';
                    }
                    outcome = {kind: 'error', error};
                } else if (params.responseKind === 'probe') {
                    outcome = {kind: 'probe', result: decodeHostNetpbmProbeResponse(record.result)};
                } else {
                    outcome = {
                        kind: 'staged',
                        result:
                            params.responseKind === 'combine'
                                ? decodeHostBuildPdfResponse(record.result)
                                : decodeHostConvertImageResponse(record.result),
                        metrics: v.parse(stagedWorkerMetricsSchema, record.metrics),
                    };
                }
            } catch (error) {
                outcome = {
                    kind: 'error',
                    error: new PdfImageCombineHostNativeError('native-failure', `Invalid image-combine worker receipt: ${String(error)}`),
                };
            }
            terminateWorkerOnce();
        });

        worker.on('error', (error) => {
            outcome ??= {
                kind: 'error',
                error: new PdfImageCombineHostNativeError('native-failure', error instanceof Error ? error.message : String(error)),
            };
            terminateWorkerOnce();
        });

        worker.on('exit', (code) => {
            workerExited = true;
            void finalizeAfterExit(code);
        });
    });
}

function runSingleStagedHostWorker(
    params: Omit<ISingleStagedHostWorkerParams, 'stagedIdentity'> & {responseKind: 'combine'},
): Promise<IHostCombineResult>;
function runSingleStagedHostWorker(
    params: Omit<ISingleStagedHostWorkerParams, 'stagedIdentity'> & {responseKind: 'convert'},
): Promise<IHostConvertImageResult>;
function runSingleStagedHostWorker(
    params: Omit<ISingleStagedHostWorkerParams, 'stagedIdentity'> & {responseKind: 'probe'},
): Promise<IHostNetpbmProbeResult>;
async function runSingleStagedHostWorker(
    params: Omit<ISingleStagedHostWorkerParams, 'stagedIdentity'> & {responseKind: 'combine' | 'convert' | 'probe'},
): Promise<IHostCombineResult | IHostConvertImageResult | IHostNetpbmProbeResult> {
    if (params.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }

    if (params.responseKind === 'probe') {
        return runSingleStagedHostWorkerRaw({
            ...params,
            responseKind: 'probe',
            outputPath: null,
            stagedOutputPath: null,
            stagedIdentity: null,
        });
    }

    if (params.outputPath === null) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'Output path is required for staged output');
    }

    const prepared = prepareExclusiveStagedOutput(params.outputPath, params.stagedOutputPath ?? undefined);
    try {
        if (params.responseKind === 'combine') {
            const receipt = await runSingleStagedHostWorkerRaw({
                ...params,
                responseKind: 'combine',
                stagedOutputPath: prepared.stagedOutputPath,
                stagedIdentity: prepared.stagedIdentity,
            });
            const publishedStats = await validateAndPublishStagedOutput({
                outputPath: params.outputPath,
                stagedOutputPath: prepared.stagedOutputPath,
                expectedIdentity: prepared.stagedIdentity,
                expectedBytesWritten: receipt.result.bytesWritten,
                signal: params.signal,
            });
            return {
                ...receipt.result,
                ...receipt.metrics,
                outputPath: params.outputPath,
                logicalOutputBytes: publishedStats.logicalOutputBytes,
                allocatedOutputDiskBytes: publishedStats.allocatedOutputDiskBytes,
                workerCount: receipt.metrics.workerCount ?? 1,
            };
        }

        const receipt = await runSingleStagedHostWorkerRaw({
            ...params,
            responseKind: 'convert',
            stagedOutputPath: prepared.stagedOutputPath,
            stagedIdentity: prepared.stagedIdentity,
        });
        const publishedStats = await validateAndPublishStagedOutput({
            outputPath: params.outputPath,
            stagedOutputPath: prepared.stagedOutputPath,
            expectedIdentity: prepared.stagedIdentity,
            expectedBytesWritten: receipt.result.bytesWritten,
            signal: params.signal,
        });
        return {
            ...receipt.result,
            ...receipt.metrics,
            outputPath: params.outputPath,
            logicalOutputBytes: publishedStats.logicalOutputBytes,
            allocatedOutputDiskBytes: publishedStats.allocatedOutputDiskBytes,
        };
    } catch (error) {
        discardOwnedStagedOutput(prepared.stagedOutputPath, prepared.stagedIdentity);
        throw error;
    }
}

async function runParallelPdfCombineHostWorkersStaged(params: {
    wasmModule: WebAssembly.Module;
    plan: IPreparedHostBuildPlan;
    sourceMetas: readonly IInspectedSourceMeta[];
    outputPath: string;
    stagedOutputPath: string;
    stagedIdentity: IWorkerFileIdentity;
    workerCount: number;
    prepareWorkerPath?: string | undefined;
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
    debugDelayPerPageMs?: number | undefined;
    debugOnDispatch?: ((event: IHostWasmParallelDispatchEvent) => void) | undefined;
    createWorker?: ((fileName: string, options: WorkerOptions) => Worker) | undefined;
}): Promise<IHostStagedOnlyCombineReceipt> {
    const startedAtMs = Date.now();
    const {wasmModule, plan, sourceMetas, outputPath, stagedOutputPath, workerCount} = params;
    const totalSpecs = plan.pageSpecCount;
    const op = plan.requestPayload.operation;
    const spawnWorker = params.createWorker ?? ((fileName: string, workerOptions: WorkerOptions) => new Worker(fileName, workerOptions));

    if (params.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }

    inspectOutputIdentityNonBlocking(outputPath);

    let stagedFd: number | null = null;
    let stagedIdentity: IWorkerFileIdentity = params.stagedIdentity;
    let coordinatorMemory: WebAssembly.Memory | null = null;
    let coordinatorHighWaterBytes = 0;
    let workerPeakMemoryBytes = 0;

    const recordCoordinatorMem = () => {
        if (coordinatorMemory && coordinatorMemory.buffer.byteLength > coordinatorHighWaterBytes) {
            coordinatorHighWaterBytes = coordinatorMemory.buffer.byteLength;
        }
    };

    try {
        try {
            stagedFd = openSync(stagedOutputPath, fsConstants.O_RDWR);
        } catch (error) {
            const errnoCode = (error as NodeJS.ErrnoException | null)?.code;
            throw new PdfImageCombineHostNativeError(
                'io',
                formatWriteErrnoMessage(error, 'opening staged PDF output'),
                false,
                typeof errnoCode === 'string' ? errnoCode : undefined,
            );
        }
        const stagedStat = fstatSync(stagedFd, {bigint: true});
        if (!statMatchesWorkerFileIdentity(stagedStat, stagedOutputPath, stagedIdentity)) {
            throw new PdfImageCombineHostNativeError('native-failure', `Staged output identity changed before write: ${stagedOutputPath}`);
        }
        stagedIdentity = {
            dev: stagedStat.dev,
            ino: stagedStat.ino,
            canon: canonicalPathBestEffort(stagedOutputPath) ?? stagedIdentity.canon,
        };

        const coordinatorHost = createImageCombineHostBinder();
        const coordinator = instantiateImageCombineHost(wasmModule, coordinatorHost.imports);
        coordinatorMemory = coordinator.memory;
        recordCoordinatorMem();

        const invokeCoordinatorBytes = (requestBytes: Uint8Array): Uint8Array => {
            if (requestBytes.byteLength === 0 || requestBytes.byteLength > MAX_REQUEST_BYTES) {
                throw new PdfImageCombineHostNativeError('too-large', 'Coordinator host WASM request exceeds admission ceiling');
            }
            const pointer = coordinator.alloc(requestBytes.byteLength);
            if (pointer === 0) {
                throw new PdfImageCombineHostNativeError('too-large', 'Coordinator host WASM could not allocate request memory');
            }
            try {
                getCheckedWasmMemoryView(coordinator.memory, pointer, requestBytes.byteLength, 'coordinator request').set(requestBytes);
                // The coordinator writes the session's output; workers read the inputs.
                const sink = stagedFd === null ? undefined : fileHostSink(stagedFd);
                const {value: rc} = coordinatorHost.run(coordinator.memory, {sink, observe: recordCoordinatorMem}, () =>
                    coordinator.run(pointer, requestBytes.byteLength),
                );
                recordCoordinatorMem();
                if (rc !== 0) {
                    const envelope = readHostErrorEnvelope(coordinator, rc);
                    throw new PdfImageCombineHostNativeError(envelope.code, envelope.message);
                }
                const outLen = coordinator.outputLen();
                return outLen === 0
                    ? new Uint8Array(0)
                    : getCheckedWasmMemoryView(coordinator.memory, coordinator.outputPtr(), outLen, 'coordinator output').slice();
            } finally {
                try {
                    coordinator.free(pointer, requestBytes.byteLength);
                } catch {
                    // Best-effort free on unwind.
                }
            }
        };

        const invokeCoordinatorJson = (payload: HostCombineRequest): Uint8Array =>
            invokeCoordinatorBytes(textEncoder.encode(JSON.stringify(payload)));

        // Begin streaming PDF session on coordinator.
        invokeCoordinatorJson({
            operation: {
                kind: 'pdf-session-begin',
                totalSpecs,
                maxPages: op.maxPages,
                maxOutputBytes: op.maxOutputBytes,
                allowLargeOutput: op.allowLargeOutput,
                ...(op.provenanceStampHex === undefined ? {} : {provenanceStampHex: op.provenanceStampHex}),
                ...(op.imagePageWidthPoints === undefined || op.imagePageWidthPoints === null
                    ? {}
                    : {imagePageWidthPoints: op.imagePageWidthPoints}),
                ...(op.sparseFiller === undefined ? {} : {sparseFiller: op.sparseFiller}),
            },
        });

        const cancelBuffer = new SharedArrayBuffer(4);
        const cancelFlag = new Int32Array(cancelBuffer);
        // R2-02: Never allow workerCount * perWorkerOpenFds to exceed the job's FD ceiling.
        const perWorkerOpenFds = Math.max(1, Math.floor(plan.maxOpenInputFds / workerCount));
        // S1 + R2-01: Enforce job-wide memory admission in the coordinator BEFORE dispatching work.
        // Never raise a caller-supplied maxExclusivePageBytes ceiling on ordinary dispatch.
        const jobInFlightBudgetBytes = Math.max(1, plan.maxInFlightBytes);
        const ordinaryPerPageCapBytes = Math.max(1, Math.min(jobInFlightBudgetBytes, Math.floor(jobInFlightBudgetBytes / workerCount)));
        const callerExclusiveCapBytes = op.maxExclusivePageBytes ?? undefined;
        const effectiveMaxExclusivePageBytes = callerExclusiveCapBytes ?? Number.POSITIVE_INFINITY;
        const ordinaryDispatchCapBytes =
            callerExclusiveCapBytes === undefined
                ? ordinaryPerPageCapBytes
                : Math.max(1, Math.min(ordinaryPerPageCapBytes, callerExclusiveCapBytes));
        const prepareCommon = {
            ...(op.defaultDpi === undefined ? {} : {defaultDpi: op.defaultDpi}),
            maxPixels: op.maxPixels,
            ...(op.maxBilevelPixels === undefined ? {} : {maxBilevelPixels: op.maxBilevelPixels}),
            maxInputBytes: op.maxInputBytes,
            maxTiffFrames: op.maxTiffFrames,
            maxOpenInputFds: perWorkerOpenFds,
            maxInFlightBytes: ordinaryDispatchCapBytes,
            ...(callerExclusiveCapBytes === undefined ? {} : {maxExclusivePageBytes: callerExclusiveCapBytes}),
        } satisfies Omit<HostPreparePageRequest, 'spec'>;

        const specEstimates = plan.perPageSpecs.map((specPlan) => {
            const estimatedBytes = estimateSingleSpecPrepareBytes(specPlan, sourceMetas);
            return {
                estimatedBytes,
                isOversized: estimatedBytes > ordinaryDispatchCapBytes && effectiveMaxExclusivePageBytes > ordinaryDispatchCapBytes,
            };
        });

        const workers: Worker[] = [];
        const exitPromises: Promise<void>[] = [];
        const idleWorkers: Worker[] = [];
        const reorderBuffer = new Map<number, Uint8Array>();
        const activeDispatches = new Map<number, {estimatedBytes: number; isExclusive: boolean}>();
        const pendingExclusiveRetries: number[] = [];
        const pendingRedispatches: number[] = [];
        const retriedExclusiveSeqs = new Set<number>();
        let activeReservedBytes = 0;
        let exclusiveDispatchActive = false;
        let bufferedReorderBytes = 0;
        let aggregatePeakInFlightBytes = 0;
        let aggregatePeakOpenFds = 0;
        let aggregateExclusiveAdmissions = 0;
        let nextDispatchSeq = 0;
        let nextEmitSeq = 0;
        const maxReorderWindow = Math.max(workerCount * 2, 4);

        let abortRequested = false;
        let failureError: Error | null = null;
        let shuttingDown = false;
        const workDone = Promise.withResolvers<void>();

        const stopAllWorkers = () => {
            if (shuttingDown) {
                return;
            }
            shuttingDown = true;
            Atomics.store(cancelFlag, 0, 1);
            Atomics.notify(cancelFlag, 0);
            for (const worker of workers) {
                void worker.terminate();
            }
        };

        const failWith = (error: Error) => {
            if (!failureError) {
                failureError = error;
            }
            stopAllWorkers();
            workDone.resolve();
        };

        const onAbort = () => {
            abortRequested = true;
            failWith(createAbortError('PDF image combine was cancelled'));
        };
        params.signal?.addEventListener('abort', onAbort, {once: true});

        const dispatchSpecToWorker = (worker: Worker, seq: number, exclusive: boolean) => {
            const specPlan = plan.perPageSpecs[seq]!;
            const estimatedBytes = specEstimates[seq]?.estimatedBytes ?? 0;
            activeDispatches.set(seq, {estimatedBytes, isExclusive: exclusive});
            activeReservedBytes += estimatedBytes;
            if (exclusive) {
                exclusiveDispatchActive = true;
            }
            const projectedAggregate = activeReservedBytes + bufferedReorderBytes;
            if (projectedAggregate > aggregatePeakInFlightBytes) {
                aggregatePeakInFlightBytes = projectedAggregate;
            }
            params.debugOnDispatch?.({
                seq,
                phase: 'start',
                activeCount: activeDispatches.size,
                exclusive,
                estimatedBytes,
                activeReservedBytes,
                bufferedReorderBytes,
            });
            worker.postMessage({
                type: 'prepare',
                seq,
                spec: specPlan.spec,
                maxInFlightBytes: ordinaryDispatchCapBytes,
                // Only permit exclusive Rust admission when the parent has serialized this page,
                // and never raise a caller-supplied maxExclusivePageBytes ceiling.
                ...(exclusive
                    ? callerExclusiveCapBytes === undefined
                        ? {}
                        : {maxExclusivePageBytes: callerExclusiveCapBytes}
                    : {maxExclusivePageBytes: ordinaryDispatchCapBytes}),
            } satisfies TPrepareWorkerRequest);
        };

        const pumpWorkers = () => {
            if (shuttingDown || failureError || abortRequested) {
                return;
            }
            while (idleWorkers.length > 0) {
                if (exclusiveDispatchActive) {
                    break;
                }
                if (pendingExclusiveRetries.length > 0) {
                    // Run an unpredicted oversized retry exclusively once all active sibling prep drains.
                    if (activeDispatches.size > 0) {
                        break;
                    }
                    pendingExclusiveRetries.sort((a, b) => a - b);
                    const retrySeq = pendingExclusiveRetries.shift()!;
                    // S1: Release buffered future pages so exclusive retry runs with 0 buffered bytes
                    // and never deadlocks waiting for page 0 to drain page 1+.
                    if (reorderBuffer.size > 0) {
                        for (const bufferedSeq of reorderBuffer.keys()) {
                            pendingRedispatches.push(bufferedSeq);
                        }
                        reorderBuffer.clear();
                        bufferedReorderBytes = 0;
                        pendingRedispatches.sort((a, b) => a - b);
                    }
                    const worker = idleWorkers.pop()!;
                    dispatchSpecToWorker(worker, retrySeq, true);
                    break;
                }
                const fromRedispatch = pendingRedispatches.length > 0;
                const candidateSeq = fromRedispatch ? pendingRedispatches[0]! : nextDispatchSeq;
                if (candidateSeq >= totalSpecs) {
                    break;
                }
                const nextEstimate = specEstimates[candidateSeq]!;
                if (nextEstimate.isOversized || retriedExclusiveSeqs.has(candidateSeq)) {
                    // S1: Serialize oversized pages — zero concurrent sibling prep AND wait until
                    // all outstanding prepared buffers drain before dispatching the oversized page.
                    if (activeDispatches.size > 0 || bufferedReorderBytes > 0) {
                        break;
                    }
                    const worker = idleWorkers.pop()!;
                    const seq = fromRedispatch ? pendingRedispatches.shift()! : nextDispatchSeq++;
                    dispatchSpecToWorker(worker, seq, true);
                    break;
                }
                const inFlightWindow = activeDispatches.size + reorderBuffer.size;
                const mustDispatchHead = activeDispatches.size === 0 && candidateSeq === nextEmitSeq;
                const projectedBytes = activeReservedBytes + bufferedReorderBytes + nextEstimate.estimatedBytes;
                if (!mustDispatchHead && (inFlightWindow >= maxReorderWindow || projectedBytes > jobInFlightBudgetBytes)) {
                    break;
                }
                const worker = idleWorkers.pop()!;
                const seq = fromRedispatch ? pendingRedispatches.shift()! : nextDispatchSeq++;
                dispatchSpecToWorker(worker, seq, false);
            }
        };

        const drainOrderedPages = () => {
            while (!shuttingDown && !failureError && !abortRequested && reorderBuffer.has(nextEmitSeq)) {
                const payload = reorderBuffer.get(nextEmitSeq)!;
                reorderBuffer.delete(nextEmitSeq);
                bufferedReorderBytes = Math.max(0, bufferedReorderBytes - payload.byteLength);
                invokeCoordinatorBytes(payload);
                nextEmitSeq += 1;
                if (params.onProgress) {
                    params.onProgress(imageCombineProgress(nextEmitSeq, totalSpecs, startedAtMs));
                }
            }
            if (nextEmitSeq >= totalSpecs && !shuttingDown && !failureError && !abortRequested) {
                workDone.resolve();
            }
        };

        // S5: Register termination proof and construct ALL workers INSIDE the try/finally
        // shutdown scope so a synchronous constructor failure on worker N still terminates
        // workers 0..N-1 with K1 exit proof before any staging cleanup runs.
        const allExitedProof = Promise.withResolvers<boolean>();
        params.onTerminationProof?.(allExitedProof.promise);

        try {
            const workerPath = params.prepareWorkerPath ?? resolveImageCombineWorkerPath('pdf-image-combine-prepare-worker.js');
            for (let workerIndex = 0; workerIndex < workerCount; workerIndex += 1) {
                const worker = spawnWorker(workerPath, {
                    workerData: {
                        wasmModule,
                        outputPath,
                        stagedIdentity,
                        sourcePaths: plan.sourcePaths,
                        maxOpenInputFds: perWorkerOpenFds,
                        preflightMaxInputBytes: plan.preflightMaxInputBytes,
                        prepareCommon,
                        cancelBuffer,
                        debugDelayPerPageMs: params.debugDelayPerPageMs ?? 0,
                    } satisfies IPrepareWorkerData,
                });
                workers.push(worker);
                exitPromises.push(
                    new Promise<void>((resolveExit) => {
                        worker.once('exit', (code) => {
                            if (!shuttingDown && !failureError && !abortRequested && nextEmitSeq < totalSpecs) {
                                failWith(
                                    new PdfImageCombineHostNativeError(
                                        'native-failure',
                                        `PDF image combine prepare worker exited unexpectedly with code ${code}`,
                                    ),
                                );
                            }
                            resolveExit();
                        });
                    }),
                );
                worker.on('message', (message: unknown) => {
                    if (shuttingDown || failureError || abortRequested || !message || typeof message !== 'object') {
                        return;
                    }
                    const record = message as TPrepareWorkerMessage;
                    if (record.type === 'prepared') {
                        const {seq} = record;
                        const {payload} = record;
                        const highWater = typeof record.wasmMemoryHighWaterBytes === 'number' ? record.wasmMemoryHighWaterBytes : 0;
                        if (highWater > workerPeakMemoryBytes) {
                            workerPeakMemoryBytes = highWater;
                        }
                        const batchMetrics = readPreparedBatchHeaderMetrics(payload);
                        const dispatch = activeDispatches.get(seq);
                        const otherActiveBytes = Math.max(0, activeReservedBytes - (dispatch?.estimatedBytes ?? 0));
                        const concurrentPeakDuringSpec =
                            Math.max(dispatch?.estimatedBytes ?? 0, batchMetrics.peakInFlightBytes) +
                            otherActiveBytes +
                            bufferedReorderBytes;
                        if (concurrentPeakDuringSpec > aggregatePeakInFlightBytes) {
                            aggregatePeakInFlightBytes = concurrentPeakDuringSpec;
                        }
                        const concurrentFds = Math.min(
                            plan.maxOpenInputFds,
                            Math.max(batchMetrics.peakOpenFds, 1) + Math.max(0, activeDispatches.size - 1),
                        );
                        if (concurrentFds > aggregatePeakOpenFds) {
                            aggregatePeakOpenFds = concurrentFds;
                        }
                        if (dispatch?.isExclusive || batchMetrics.exclusiveAdmissions > 0) {
                            aggregateExclusiveAdmissions += Math.max(1, batchMetrics.exclusiveAdmissions);
                        }
                        if (dispatch) {
                            activeDispatches.delete(seq);
                            activeReservedBytes = Math.max(0, activeReservedBytes - dispatch.estimatedBytes);
                            if (dispatch.isExclusive) {
                                exclusiveDispatchActive = false;
                            }
                        }
                        reorderBuffer.set(seq, payload);
                        bufferedReorderBytes += payload.byteLength;
                        const postCompleteAggregate = activeReservedBytes + bufferedReorderBytes;
                        if (postCompleteAggregate > aggregatePeakInFlightBytes) {
                            aggregatePeakInFlightBytes = postCompleteAggregate;
                        }
                        params.debugOnDispatch?.({
                            seq,
                            phase: 'end',
                            activeCount: activeDispatches.size,
                            exclusive: dispatch?.isExclusive ?? false,
                            estimatedBytes: dispatch?.estimatedBytes ?? 0,
                            activeReservedBytes,
                            bufferedReorderBytes,
                        });
                        idleWorkers.push(worker);
                        try {
                            drainOrderedPages();
                            pumpWorkers();
                        } catch (error) {
                            failWith(error instanceof Error ? error : new Error(String(error)));
                        }
                        return;
                    }
                    if (record.type === 'error') {
                        const seq = typeof record.seq === 'number' ? record.seq : -1;
                        const {envelope} = record;
                        const cancelled = record.cancelled === true;
                        const dispatch = seq >= 0 ? activeDispatches.get(seq) : undefined;
                        if (
                            !cancelled &&
                            dispatch &&
                            !dispatch.isExclusive &&
                            envelope.code === 'too-large' &&
                            !retriedExclusiveSeqs.has(seq) &&
                            effectiveMaxExclusivePageBytes > ordinaryDispatchCapBytes
                        ) {
                            // Unpredicted oversized page hit ordinary concurrent cap: serialize and retry once exclusively.
                            retriedExclusiveSeqs.add(seq);
                            activeDispatches.delete(seq);
                            activeReservedBytes = Math.max(0, activeReservedBytes - dispatch.estimatedBytes);
                            pendingExclusiveRetries.push(seq);
                            idleWorkers.push(worker);
                            pumpWorkers();
                            return;
                        }
                        const err = new PdfImageCombineHostNativeError(envelope.code, envelope.message, cancelled);
                        if (cancelled) {
                            err.name = 'AbortError';
                        }
                        failWith(err);
                    }
                });
                worker.on('error', (error) => {
                    failWith(new PdfImageCombineHostNativeError('native-failure', error instanceof Error ? error.message : String(error)));
                });
                idleWorkers.push(worker);
            }

            pumpWorkers();
            await workDone.promise;
        } finally {
            params.signal?.removeEventListener('abort', onAbort);
            // K1: ALWAYS terminate and await confirmed exit of EVERY started worker before
            // finishing/publishing or unlinking the staged sibling output.
            stopAllWorkers();
            await Promise.allSettled(exitPromises);
            allExitedProof.resolve(true);
            reorderBuffer.clear();
        }

        if (abortRequested || params.signal?.aborted) {
            try {
                invokeCoordinatorJson({operation: {kind: 'pdf-session-abort'}});
            } catch {
                // Best-effort session drop.
            }
            throw createAbortError('PDF image combine was cancelled');
        }
        if (failureError) {
            try {
                invokeCoordinatorJson({operation: {kind: 'pdf-session-abort'}});
            } catch {
                // Best-effort session drop.
            }
            throw failureError;
        }

        const finishRaw = invokeCoordinatorJson({operation: {kind: 'pdf-session-finish'}});
        const wireResponse = parseHostBuildPdfResponseJson(textDecoder.decode(finishRaw));

        if (params.signal?.aborted) {
            throw createAbortError('PDF image combine was cancelled');
        }

        const finalStagedStat = fstatSync(stagedFd, {bigint: true});
        if (!statMatchesWorkerFileIdentity(finalStagedStat, stagedOutputPath, stagedIdentity)) {
            throw new PdfImageCombineHostNativeError('native-failure', 'Staged image-combine output identity changed');
        }
        assertStagedOutputSize(wireResponse.bytesWritten, Number(finalStagedStat.size));
        closeSync(stagedFd);
        stagedFd = null;

        const verifiedIdentity: IWorkerFileIdentity = {
            dev: finalStagedStat.dev,
            ino: finalStagedStat.ino,
            canon: canonicalPathBestEffort(stagedOutputPath) ?? stagedIdentity.canon,
        };
        return {
            stagedOutputPath,
            stagedIdentity: serializeWorkerFileIdentity(verifiedIdentity),
            result: {
                pageCount: wireResponse.pageCount,
                processedSpecs: wireResponse.processedSpecs,
                bytesWritten: wireResponse.bytesWritten,
                peakOpenFds: Math.max(wireResponse.peakOpenFds, aggregatePeakOpenFds),
                peakInFlightBytes: Math.max(wireResponse.peakInFlightBytes, aggregatePeakInFlightBytes),
                exclusiveAdmissions: Math.max(wireResponse.exclusiveAdmissions, aggregateExclusiveAdmissions),
            },
            metrics: {
                wasmLinearMemoryHighWaterBytes: Math.max(coordinatorHighWaterBytes, workerPeakMemoryBytes),
                wasmLinearMemoryEndBytes: coordinator.memory.buffer.byteLength,
                elapsedMs: Math.max(0, Date.now() - startedAtMs),
                workerCount,
            },
        };
    } finally {
        if (stagedFd !== null) {
            try {
                closeSync(stagedFd);
            } catch {
                // Ignore close failure on unwind.
            }
        }
    }
}

async function runParallelPdfCombineHostWorkers(params: {
    wasmModule: WebAssembly.Module;
    plan: IPreparedHostBuildPlan;
    sourceMetas: readonly IInspectedSourceMeta[];
    outputPath: string;
    stagedOutputPath: string;
    workerCount: number;
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
    debugDelayPerPageMs?: number | undefined;
    debugOnDispatch?: ((event: IHostWasmParallelDispatchEvent) => void) | undefined;
    createWorker?: ((fileName: string, options: WorkerOptions) => Worker) | undefined;
}): Promise<IHostCombineResult> {
    if (params.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }
    const prepared = prepareExclusiveStagedOutput(params.outputPath, params.stagedOutputPath);
    try {
        const receipt = await runParallelPdfCombineHostWorkersStaged({
            ...params,
            stagedOutputPath: prepared.stagedOutputPath,
            stagedIdentity: prepared.stagedIdentity,
        });
        const publishedStats = await validateAndPublishStagedOutput({
            outputPath: params.outputPath,
            stagedOutputPath: prepared.stagedOutputPath,
            expectedIdentity: prepared.stagedIdentity,
            expectedBytesWritten: receipt.result.bytesWritten,
            signal: params.signal,
        });
        return {
            ...receipt.result,
            ...receipt.metrics,
            outputPath: params.outputPath,
            logicalOutputBytes: publishedStats.logicalOutputBytes,
            allocatedOutputDiskBytes: publishedStats.allocatedOutputDiskBytes,
            workerCount: receipt.metrics.workerCount ?? params.workerCount,
        };
    } catch (error) {
        discardOwnedStagedOutput(prepared.stagedOutputPath, prepared.stagedIdentity);
        throw error;
    }
}

/**
 * Runs a file-backed host-I/O Wasm combine inside isolated, killable Node
 * `worker_threads.Worker` instance(s). Multi-page jobs (`pageCount > 4`) fan out
 * per-page decode/encode preparation across up to `min(4, max(1, cpus - 1))`
 * workers sharing one compiled `WebAssembly.Module`, while one coordinator owns
 * ordered `HostSink` emission. Jobs containing TIFF image inputs route through
 * the streaming single-worker path so multi-frame TIFFs stream frame-by-frame
 * with bounded memory. Enforces K1 (confirmed exit of all workers before atomic
 * publish/cleanup), K4 alias checks, and K7 broker termination proofs.
 */
export async function runPdfImageCombineHostInWorker(options: IHostWasmWorkerRunOptions): Promise<IHostCombineResult> {
    if (options.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }

    const expectedSha256 = readExpectedDesktopWasmSha256(HOST_WASM_ROLE, {stagedArtifactId: HOST_WASM_ROLE});
    const {module: wasmModule} = await getCachedPdfImageCombineHostWasmModule(options.wasmPath, expectedSha256);
    const plan = options.compactManifestPath
        ? prepareCompactManifestFileBuildPlan(options.compactManifestPath, options)
        : options.compactManifestLines
          ? prepareCompactManifestBuildPlan(options.compactManifestLines, options)
          : prepareImagesBuildPlan(options.inputPaths ?? [], options.rotationDegrees, options);

    const requestedWorkerCount = Math.min(
        resolveHostWasmParallelWorkerCount(plan.pageSpecCount, options.maxWorkers),
        Math.max(1, Math.floor(plan.maxOpenInputFds)),
    );
    if (requestedWorkerCount > 1) {
        const sourceMetas = inspectPlanSources(plan);
        // S2: Route any job with a TIFF image input through the streaming single-worker path so
        // multi-frame TIFFs stream straight to HostSink one frame at a time with bounded memory.
        if (!planHasTiffImageSpec(plan, sourceMetas)) {
            const stagedOutputPath = options.stagedOutputPath ?? createStagedSiblingPath(options.outputPath);
            return runParallelPdfCombineHostWorkers({
                wasmModule,
                plan,
                sourceMetas,
                outputPath: options.outputPath,
                stagedOutputPath,
                workerCount: requestedWorkerCount,
                signal: options.signal,
                onProgress: options.onProgress,
                onTerminationProof: options.onTerminationProof,
                debugDelayPerPageMs: options.debugDelayPerPageMs,
                debugOnDispatch: options.debugOnDispatch,
                createWorker: options.createWorker,
            });
        }
    }

    return runSingleStagedHostWorker({
        wasmModule,
        responseKind: 'combine',
        outputPath: options.outputPath,
        stagedOutputPath: options.stagedOutputPath ?? null,
        sourcePaths: plan.sourcePaths,
        maxOpenInputFds: plan.maxOpenInputFds,
        preflightMaxInputBytes: plan.preflightMaxInputBytes,
        requestPayload: plan.requestPayload,
        signal: options.signal,
        onProgress: options.onProgress,
        onTerminationProof: options.onTerminationProof,
        debugDelayPerPageMs: options.debugDelayPerPageMs,
    });
}

/**
 * Combines PPM/PGM or single-frame TIFF pages into a Deflate-compressed multi-page
 * TIFF via the host-I/O Wasm engine in a killable worker thread (K1 + K4 + K7).
 */
export async function runPdfImageCombineHostTiffInWorker(options: IHostWasmTiffWorkerOptions): Promise<IHostCombineResult> {
    if (options.signal?.aborted) {
        throw createAbortError('TIFF combine worker aborted before start');
    }
    const {module: wasmModule} = await getCachedPdfImageCombineHostWasmModule(options.wasmPath);
    const plan = prepareCombineTiffPlan(options);
    return runSingleStagedHostWorker({
        wasmModule,
        responseKind: 'combine',
        outputPath: options.outputPath,
        stagedOutputPath: options.stagedOutputPath ?? null,
        sourcePaths: plan.sourcePaths,
        maxOpenInputFds: plan.maxOpenInputFds,
        preflightMaxInputBytes: plan.preflightMaxInputBytes,
        requestPayload: plan.requestPayload,
        signal: options.signal,
        onProgress: options.onProgress,
        onTerminationProof: options.onTerminationProof,
    });
}

/**
 * Encodes a single Netpbm input file to PNG, JPEG, or single-page TIFF with DPI
 * metadata via the host-I/O Wasm engine in a killable worker thread (K1 + K4 + K7).
 */
export async function runPdfImageCombineHostConvertImageInWorker(
    options: IHostWasmConvertImageWorkerOptions,
): Promise<IHostConvertImageResult> {
    if (options.signal?.aborted) {
        throw createAbortError('Image convert worker aborted before start');
    }
    const {module: wasmModule} = await getCachedPdfImageCombineHostWasmModule(options.wasmPath);
    const plan = prepareConvertImagePlan(options);
    return runSingleStagedHostWorker({
        wasmModule,
        responseKind: 'convert',
        outputPath: options.outputPath,
        stagedOutputPath: options.stagedOutputPath ?? null,
        sourcePaths: plan.sourcePaths,
        maxOpenInputFds: plan.maxOpenInputFds,
        preflightMaxInputBytes: plan.preflightMaxInputBytes,
        requestPayload: plan.requestPayload,
        signal: options.signal,
        onTerminationProof: options.onTerminationProof,
    });
}

/**
 * Probes a Netpbm (P4/P5/P6) file for DjVu compact raster/mask statistics via
 * the host-I/O Wasm engine in a killable worker thread.
 */
export async function runPdfImageCombineHostProbeNetpbmInWorker(
    options: IHostWasmProbeNetpbmWorkerOptions,
): Promise<IHostNetpbmProbeResult> {
    if (options.signal?.aborted) {
        throw createAbortError('Netpbm probe worker aborted before start');
    }
    const {module: wasmModule} = await getCachedPdfImageCombineHostWasmModule(options.wasmPath);
    return runSingleStagedHostWorker({
        wasmModule,
        responseKind: 'probe',
        outputPath: null,
        stagedOutputPath: null,
        sourcePaths: [options.inputPath],
        maxOpenInputFds: 2,
        preflightMaxInputBytes: options.maxInputBytes === undefined ? DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES : options.maxInputBytes,
        requestPayload: {
            operation: {
                kind: 'probe-netpbm',
                sourceIndex: 0,
                maxPixels: options.maxPixels ?? DEFAULT_HOST_COMBINE_MAX_IMAGE_PIXELS,
            },
        },
        signal: options.signal,
        onTerminationProof: options.onTerminationProof,
    });
}

export interface IHostUtilityCombineOptions extends Omit<IHostWasmWorkerRunOptions, 'wasmPath' | 'stagedOutputPath'> {
    wasmModule: WebAssembly.Module;
    stagedOutputPath: string;
    stagedIdentity: IWorkerFileIdentity;
    stagedHostWorkerPath?: string | undefined;
    prepareWorkerPath?: string | undefined;
}

export interface IHostUtilityTiffOptions extends Omit<IHostWasmTiffWorkerOptions, 'wasmPath' | 'stagedOutputPath'> {
    wasmModule: WebAssembly.Module;
    stagedOutputPath: string;
    stagedIdentity: IWorkerFileIdentity;
    stagedHostWorkerPath?: string | undefined;
}

export interface IHostUtilityConvertImageOptions extends Omit<IHostWasmConvertImageWorkerOptions, 'wasmPath' | 'stagedOutputPath'> {
    wasmModule: WebAssembly.Module;
    stagedOutputPath: string;
    stagedIdentity: IWorkerFileIdentity;
    stagedHostWorkerPath?: string | undefined;
}

export interface IHostUtilityProbeNetpbmOptions extends Omit<IHostWasmProbeNetpbmWorkerOptions, 'wasmPath'> {
    wasmModule: WebAssembly.Module;
    stagedHostWorkerPath?: string | undefined;
}

/**
 * Staged-only combine runner for the dedicated desktop utility-process adapter.
 * Writes only to the parent-owned staged file and never publishes or unlinks it.
 */
export async function runPdfImageCombineHostStagedOnlyInUtility(
    options: IHostUtilityCombineOptions,
): Promise<IHostStagedOnlyCombineReceipt> {
    if (options.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }
    const plan = options.compactManifestPath
        ? prepareCompactManifestFileBuildPlan(options.compactManifestPath, options)
        : options.compactManifestLines
          ? prepareCompactManifestBuildPlan(options.compactManifestLines, options)
          : prepareImagesBuildPlan(options.inputPaths ?? [], options.rotationDegrees, options);

    const requestedWorkerCount = Math.min(
        resolveHostWasmParallelWorkerCount(plan.pageSpecCount, options.maxWorkers),
        Math.max(1, Math.floor(plan.maxOpenInputFds)),
    );
    if (requestedWorkerCount > 1) {
        const sourceMetas = inspectPlanSources(plan);
        if (!planHasTiffImageSpec(plan, sourceMetas)) {
            return runParallelPdfCombineHostWorkersStaged({
                wasmModule: options.wasmModule,
                plan,
                sourceMetas,
                outputPath: options.outputPath,
                stagedOutputPath: options.stagedOutputPath,
                stagedIdentity: options.stagedIdentity,
                workerCount: requestedWorkerCount,
                prepareWorkerPath: options.prepareWorkerPath,
                signal: options.signal,
                onProgress: options.onProgress,
                onTerminationProof: options.onTerminationProof,
                debugDelayPerPageMs: options.debugDelayPerPageMs,
                debugOnDispatch: options.debugOnDispatch,
                createWorker: options.createWorker,
            });
        }
    }

    return runSingleStagedHostWorkerRaw({
        wasmModule: options.wasmModule,
        responseKind: 'combine',
        outputPath: options.outputPath,
        stagedOutputPath: options.stagedOutputPath,
        stagedIdentity: options.stagedIdentity,
        stagedHostWorkerPath: options.stagedHostWorkerPath,
        sourcePaths: plan.sourcePaths,
        maxOpenInputFds: plan.maxOpenInputFds,
        preflightMaxInputBytes: plan.preflightMaxInputBytes,
        requestPayload: plan.requestPayload,
        signal: options.signal,
        onProgress: options.onProgress,
        onTerminationProof: options.onTerminationProof,
        debugDelayPerPageMs: options.debugDelayPerPageMs,
    });
}

/**
 * Staged-only multi-page TIFF combine runner for the dedicated image-encode utility process.
 */
export async function runPdfImageCombineHostTiffStagedOnlyInUtility(
    options: IHostUtilityTiffOptions,
): Promise<IHostStagedOnlyCombineReceipt> {
    if (options.signal?.aborted) {
        throw createAbortError('TIFF combine worker aborted before start');
    }
    const plan = prepareCombineTiffPlan(options);
    return runSingleStagedHostWorkerRaw({
        wasmModule: options.wasmModule,
        responseKind: 'combine',
        outputPath: options.outputPath,
        stagedOutputPath: options.stagedOutputPath,
        stagedIdentity: options.stagedIdentity,
        stagedHostWorkerPath: options.stagedHostWorkerPath,
        sourcePaths: plan.sourcePaths,
        maxOpenInputFds: plan.maxOpenInputFds,
        preflightMaxInputBytes: plan.preflightMaxInputBytes,
        requestPayload: plan.requestPayload,
        signal: options.signal,
        onProgress: options.onProgress,
        onTerminationProof: options.onTerminationProof,
    });
}

/**
 * Staged-only single-image conversion runner for the dedicated image-encode utility process.
 */
export async function runPdfImageCombineHostConvertImageStagedOnlyInUtility(
    options: IHostUtilityConvertImageOptions,
): Promise<IHostStagedOnlyConvertReceipt> {
    if (options.signal?.aborted) {
        throw createAbortError('Image convert worker aborted before start');
    }
    const plan = prepareConvertImagePlan(options);
    return runSingleStagedHostWorkerRaw({
        wasmModule: options.wasmModule,
        responseKind: 'convert',
        outputPath: options.outputPath,
        stagedOutputPath: options.stagedOutputPath,
        stagedIdentity: options.stagedIdentity,
        stagedHostWorkerPath: options.stagedHostWorkerPath,
        sourcePaths: plan.sourcePaths,
        maxOpenInputFds: plan.maxOpenInputFds,
        preflightMaxInputBytes: plan.preflightMaxInputBytes,
        requestPayload: plan.requestPayload,
        signal: options.signal,
        onTerminationProof: options.onTerminationProof,
    });
}

/**
 * Netpbm probe runner for the dedicated image-encode utility process.
 */
export async function runPdfImageCombineHostProbeNetpbmInUtility(options: IHostUtilityProbeNetpbmOptions): Promise<IHostNetpbmProbeResult> {
    if (options.signal?.aborted) {
        throw createAbortError('Netpbm probe worker aborted before start');
    }
    return runSingleStagedHostWorkerRaw({
        wasmModule: options.wasmModule,
        responseKind: 'probe',
        outputPath: null,
        stagedOutputPath: null,
        stagedIdentity: null,
        stagedHostWorkerPath: options.stagedHostWorkerPath,
        sourcePaths: [options.inputPath],
        maxOpenInputFds: 2,
        preflightMaxInputBytes: options.maxInputBytes === undefined ? DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES : options.maxInputBytes,
        requestPayload: {
            operation: {
                kind: 'probe-netpbm',
                sourceIndex: 0,
                maxPixels: options.maxPixels ?? DEFAULT_HOST_COMBINE_MAX_IMAGE_PIXELS,
            },
        },
        signal: options.signal,
        onTerminationProof: options.onTerminationProof,
    });
}
