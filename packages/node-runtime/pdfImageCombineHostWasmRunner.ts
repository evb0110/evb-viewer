import {createHash, randomUUID} from 'node:crypto';
import {
    closeSync,
    constants as fsConstants,
    existsSync,
    fstatSync,
    fsyncSync,
    ftruncateSync,
    lstatSync,
    openSync,
    readFileSync,
    readSync,
    realpathSync,
    renameSync,
    statSync,
    unlinkSync,
    writeSync,
} from 'node:fs';
import {readFile, stat} from 'node:fs/promises';
import {availableParallelism, totalmem} from 'node:os';
import {basename, dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {Worker, type WorkerOptions} from 'node:worker_threads';
import {getCheckedWasmMemoryView, WASM_REQUEST_ALLOCATION_ABI_VERSION} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope, type TNativeErrorCode} from '@contracts/nativeErrors';
import {PDF_COMBINE_MAX_OUTPUT_BYTES} from '@contracts/pdfCombineOutputPolicy';
import type {TPdfImageCombineProgress} from '@contracts/pdfImageCombineProgress';
import {
    PDF_IMAGE_COMBINE_HOST_ABI_VERSION,
    PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS,
    PDF_IMAGE_COMBINE_HOST_PROGRESS_POLL,
    PDF_IMAGE_COMBINE_HOST_STATUS,
    PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME,
} from '@contracts/pdfImageCombineHostAbi';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MIB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MIB;
const MAX_REQUEST_BYTES = 0x7fff_ffff;
const MAX_SAFE_OFFSET = Number.MAX_SAFE_INTEGER;
const PROGRESS_CANCEL_POLL_SENTINEL = PDF_IMAGE_COMBINE_HOST_PROGRESS_POLL;

const {
    io: HOST_ERR_IO,
    tooLarge: HOST_ERR_TOO_LARGE,
    nativeFailure: HOST_ERR_NATIVE_FAILURE,
    invalidRequest: HOST_ERR_INVALID_REQUEST,
    cancelled: HOST_ERR_CANCELLED,
} = PDF_IMAGE_COMBINE_HOST_STATUS;

export {PDF_IMAGE_COMBINE_HOST_ABI_VERSION, PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME};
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

export class PdfImageCombineHostNativeError extends Error {
    readonly code: TNativeErrorCode;
    readonly cancelled: boolean;
    readonly errnoCode?: string | undefined;

    constructor(code: TNativeErrorCode, message: string, cancelled = false, errnoCode?: string) {
        super(message);
        this.name = 'PdfImageCombineHostNativeError';
        this.code = code;
        this.cancelled = cancelled;
        if (errnoCode !== undefined) {
            this.errnoCode = errnoCode;
        }
    }
}

interface IPdfImageCombineHostWasmExports {
    memory: WebAssembly.Memory;
    alloc(byteLength: number): number;
    free(pointer: number, byteLength: number): void;
    buildPdfHost(pointer: number, byteLength: number): number;
    outputPtr(): number;
    outputLen(): number;
    errorPtr(): number;
    errorLen(): number;
}

interface IHostOpenHandle {
    fd: number;
    len: number;
    path: string;
}

interface IFileIdentity {
    dev: bigint;
    ino: bigint;
    canonicalPath: string | null;
}

export interface IHostSparseFillerOptions {
    afterPageSpecs: number;
    byteLength: number;
}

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
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    isCancelled?: (() => boolean) | undefined;
    stagingDir: string;
}

export interface IHostCombineResult {
    outputPath: string;
    pageCount: number;
    processedSpecs: number;
    bytesWritten: number;
    logicalOutputBytes: number;
    allocatedOutputDiskBytes: number;
    peakOpenFds: number;
    peakInFlightBytes: number;
    exclusiveAdmissions: number;
    wasmLinearMemoryHighWaterBytes: number;
    wasmLinearMemoryEndBytes: number;
    elapsedMs: number;
    workerCount?: number | undefined;
}

interface IHostBuildPdfWireResponse {
    pageCount: number;
    processedSpecs: number;
    bytesWritten: number;
    peakOpenFds: number;
    peakInFlightBytes: number;
    exclusiveAdmissions: number;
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

export type THostConvertImageFormat = 'png' | 'jpeg' | 'tiff-single';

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

export interface IHostConvertImageResult {
    outputPath: string;
    width: number;
    height: number;
    channels: number;
    bytesWritten: number;
    logicalOutputBytes: number;
    allocatedOutputDiskBytes: number;
    wasmLinearMemoryHighWaterBytes: number;
    wasmLinearMemoryEndBytes: number;
    elapsedMs: number;
}

interface IHostConvertImageWireResponse {
    width: number;
    height: number;
    channels: number;
    bytesWritten: number;
}

export interface IHostProbeNetpbmOptions {
    inputPath: string;
    maxPixels?: number | undefined;
    maxInputBytes?: number | null | undefined;
    isCancelled?: (() => boolean) | undefined;
}

export interface IHostNetpbmProbeResult {
    magic: 'P4' | 'P5' | 'P6';
    width: number;
    height: number;
    dataOffset: number;
    nonWhiteRatio: number;
    darkRatio: number;
    colorRatio: number;
    maxDarkRunRatio: number;
    minChannel: number;
    maxChannel: number;
    blackRatio: number;
    maxBlackRunRatio: number;
    dominantColor: [number, number, number];
}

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
    sourcePaths: readonly string[];
    outputPath: string | null;
    stagedPath: string | null;
    stagedFd: number | null;
    stagedIdentity: IFileIdentity | null;
    openHandles: Map<number, IHostOpenHandle>;
    nextHandle: number;
    maxOpenInputFds: number;
    preflightMaxInputBytes: number | null;
    lastError: string;
    cancelled: boolean;
    startedAtMs: number;
    memory: WebAssembly.Memory | null;
    wasmMemoryHighWaterBytes: number;
    onProgress: ((progress: TPdfImageCombineProgress) => void) | undefined;
    isCancelled: (() => boolean) | undefined;
    cancelFlag: Int32Array | undefined;
    injectSinkWriteError: ((offset: number, length: number) => NodeJS.ErrnoException | null) | undefined;
}

function isWasmFn(value: WebAssembly.ExportValue | undefined): value is (...args: number[]) => number {
    return typeof value === 'function';
}

function readHostExports(exports: WebAssembly.Exports): IPdfImageCombineHostWasmExports {
    const memory = exports.memory;
    const allocAbiVersion = exports.evb_wasm_request_allocation_abi_version;
    const hostAbiVersion = exports.evb_pdf_image_combine_host_abi_version;
    const alloc = exports.evb_pdf_image_combine_alloc;
    const free = exports.evb_pdf_image_combine_free;
    const buildPdfHost = exports.evb_pdf_image_combine_build_pdf_host;
    const outputPtr = exports.evb_pdf_image_combine_output_ptr;
    const outputLen = exports.evb_pdf_image_combine_output_len;
    const errorPtr = exports.evb_pdf_image_combine_error_ptr;
    const errorLen = exports.evb_pdf_image_combine_error_len;
    if (
        !(memory instanceof WebAssembly.Memory) ||
        !isWasmFn(allocAbiVersion) ||
        allocAbiVersion() !== WASM_REQUEST_ALLOCATION_ABI_VERSION ||
        !isWasmFn(hostAbiVersion) ||
        hostAbiVersion() !== PDF_IMAGE_COMBINE_HOST_ABI_VERSION ||
        !isWasmFn(alloc) ||
        !isWasmFn(free) ||
        !isWasmFn(buildPdfHost) ||
        !isWasmFn(outputPtr) ||
        !isWasmFn(outputLen) ||
        !isWasmFn(errorPtr) ||
        !isWasmFn(errorLen)
    ) {
        throw new PdfImageCombineHostNativeError(
            'native-failure',
            `${PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} does not match this version of the app`,
        );
    }
    return {
        memory,
        alloc,
        free,
        buildPdfHost,
        outputPtr,
        outputLen,
        errorPtr,
        errorLen,
    };
}

function readErrorEnvelope(tool: IPdfImageCombineHostWasmExports, resultCode: number): INativeErrorEnvelope {
    const length = tool.errorLen();
    const encoded =
        length === 0
            ? null
            : textDecoder.decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, 'evb-pdf-image-combine-host').slice());
    return (
        decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, {allowBareJsonString: true}) ?? {
            code: 'native-failure',
            message: encoded ?? `evb-pdf-image-combine-host failed with result code ${resultCode}`,
        }
    );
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

function canonicalPathBestEffort(filePath: string): string | null {
    try {
        return realpathSync(filePath);
    } catch {
        return null;
    }
}

function isSameCanonicalPath(left: string | null, right: string | null): boolean {
    if (!left || !right) {
        return false;
    }
    return process.platform === 'win32' ? left.toLowerCase() === right.toLowerCase() : left === right;
}

function openNonBlockingReadFlags(): number {
    const nonBlock = typeof fsConstants.O_NONBLOCK === 'number' ? fsConstants.O_NONBLOCK : 0;
    return fsConstants.O_RDONLY | nonBlock;
}

/**
 * Inspects an existing output path without blocking on unread Unix FIFOs.
 * Returns `null` when the output does not yet exist; throws
 * `PdfImageCombineHostNativeError` if it exists and is not a regular file.
 */
function inspectOutputIdentityNonBlocking(outputPath: string): IFileIdentity | null {
    let fd: number | null = null;
    try {
        fd = openSync(outputPath, openNonBlockingReadFlags());
        const st = fstatSync(fd, {bigint: true});
        if (!st.isFile()) {
            throw new PdfImageCombineHostNativeError('native-failure', `Output is not a regular file: ${outputPath}`);
        }
        return {
            dev: st.dev,
            ino: st.ino,
            canonicalPath: canonicalPathBestEffort(outputPath),
        };
    } catch (error) {
        if (error instanceof PdfImageCombineHostNativeError) {
            throw error;
        }
        const code = (error as NodeJS.ErrnoException | undefined)?.code;
        if (code === 'ENOENT') {
            return null;
        }
        if (code === 'EACCES' || code === 'EPERM') {
            const st = statSync(outputPath, {bigint: true});
            if (!st.isFile()) {
                throw new PdfImageCombineHostNativeError('native-failure', `Output is not a regular file: ${outputPath}`);
            }
            return {
                dev: st.dev,
                ino: st.ino,
                canonicalPath: canonicalPathBestEffort(outputPath),
            };
        }
        throw new PdfImageCombineHostNativeError('io', error instanceof Error ? error.message : String(error));
    } finally {
        if (fd !== null) {
            try {
                closeSync(fd);
            } catch {
                // Ignore close failure on identity probe.
            }
        }
    }
}

function identitiesAlias(inputDev: bigint, inputIno: bigint, inputCanonical: string | null, target: IFileIdentity | null): boolean {
    if (!target) {
        return false;
    }
    if (inputIno !== 0n && target.ino !== 0n && inputDev === target.dev && inputIno === target.ino) {
        return true;
    }
    return isSameCanonicalPath(inputCanonical, target.canonicalPath);
}

function writeExactSync(fd: number, source: Uint8Array, offset: number): void {
    let total = 0;
    while (total < source.byteLength) {
        const written = writeSync(fd, source, total, source.byteLength - total, offset + total);
        if (written <= 0) {
            const error = new Error('Short write while writing staged PDF output') as NodeJS.ErrnoException;
            error.code = 'EIO';
            throw error;
        }
        total += written;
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

function formatWriteErrnoMessage(error: unknown, phase: string): string {
    const err = error as NodeJS.ErrnoException | undefined;
    const code = err?.code;
    if (code === 'ENOSPC' || code === 'EDQUOT') {
        return `No space left on device (${code}) while ${phase}`;
    }
    return err?.message ?? String(error);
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

interface ICachedWasmDigestEntry {
    size: number;
    mtimeMs: number;
    sha256: string;
}

interface ICachedWasmModuleEntry {
    size: number;
    mtimeMs: number;
    sha256: string;
    module: WebAssembly.Module;
}

const cachedHostWasmDigests = new Map<string, ICachedWasmDigestEntry>();
const cachedHostWasmModules = new Map<string, ICachedWasmModuleEntry>();
const cachedSharedHostRunners = new Map<string, {sha256: string; runner: IPdfImageCombineHostWasmRunner}>();

export function getPdfImageCombineHostWasmIdentity(options?: IHostResolveWasmPathOptions): string | null {
    const resolvedPath = tryResolvePdfImageCombineHostWasmPath(options);
    if (!resolvedPath) {
        return null;
    }
    try {
        const st = statSync(resolvedPath);
        const existing = cachedHostWasmDigests.get(resolvedPath);
        if (existing && existing.size === st.size && existing.mtimeMs === st.mtimeMs) {
            return existing.sha256;
        }
        const bytes = readFileSync(resolvedPath);
        const sha256 = createHash('sha256').update(bytes).digest('hex');
        cachedHostWasmDigests.set(resolvedPath, {
            size: st.size,
            mtimeMs: st.mtimeMs,
            sha256,
        });
        return sha256;
    } catch {
        return null;
    }
}

export function getCachedPdfImageCombineHostWasmModuleSync(wasmPath?: string): {
    wasmPath: string;
    module: WebAssembly.Module;
    sha256: string;
} {
    const resolvedPath = resolvePdfImageCombineHostWasmPath({overridePath: wasmPath});
    const st = statSync(resolvedPath);
    const existing = cachedHostWasmModules.get(resolvedPath);
    if (existing && existing.size === st.size && existing.mtimeMs === st.mtimeMs) {
        return {
            wasmPath: resolvedPath,
            module: existing.module,
            sha256: existing.sha256,
        };
    }
    const bytes = readFileSync(resolvedPath);
    const sha256 = createHash('sha256').update(bytes).digest('hex');
    const module = new WebAssembly.Module(bytes);
    cachedHostWasmDigests.set(resolvedPath, {
        size: st.size,
        mtimeMs: st.mtimeMs,
        sha256,
    });
    cachedHostWasmModules.set(resolvedPath, {
        size: st.size,
        mtimeMs: st.mtimeMs,
        sha256,
        module,
    });
    return {
        wasmPath: resolvedPath,
        module,
        sha256,
    };
}

export async function getCachedPdfImageCombineHostWasmModule(wasmPath?: string): Promise<{
    wasmPath: string;
    module: WebAssembly.Module;
    sha256: string;
}> {
    const resolvedPath = resolvePdfImageCombineHostWasmPath({overridePath: wasmPath});
    const st = await stat(resolvedPath);
    const existing = cachedHostWasmModules.get(resolvedPath);
    if (existing && existing.size === st.size && existing.mtimeMs === st.mtimeMs) {
        return {
            wasmPath: resolvedPath,
            module: existing.module,
            sha256: existing.sha256,
        };
    }
    const bytes = await readFile(resolvedPath);
    const sha256 = createHash('sha256').update(bytes).digest('hex');
    const module = new WebAssembly.Module(bytes);
    cachedHostWasmDigests.set(resolvedPath, {
        size: st.size,
        mtimeMs: st.mtimeMs,
        sha256,
    });
    cachedHostWasmModules.set(resolvedPath, {
        size: st.size,
        mtimeMs: st.mtimeMs,
        sha256,
        module,
    });
    return {
        wasmPath: resolvedPath,
        module,
        sha256,
    };
}

export function getSharedPdfImageCombineHostWasmRunner(wasmPath?: string): IPdfImageCombineHostWasmRunner {
    const {wasmPath: resolvedPath, module, sha256} = getCachedPdfImageCombineHostWasmModuleSync(wasmPath);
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
    spec:
        | {
              kind: 'image';
              item: {
                  sourceIndex: number;
                  fileName: string;
                  rotationDegrees: number;
              };
          }
        | {
              kind: 'compact-line';
              lineNumber: number;
              pageNumber: number;
              sources: Array<{
                  key: string;
                  sourceIndex: number;
                  fileName: string;
              }>;
              line: string;
          };
}

interface IPreparedHostBuildPlan {
    sourcePaths: readonly string[];
    maxOpenInputFds: number;
    maxInFlightBytes: number;
    preflightMaxInputBytes: number | null;
    pageSpecCount: number;
    perPageSpecs: IPreparedSingleSpecPlan[];
    requestPayload: {
        operation: {
            kind: 'build-pdf';
            defaultDpi?: number;
            maxPages: number;
            maxPixels: number;
            maxBilevelPixels: number;
            maxOutputBytes: number;
            allowLargeOutput: boolean;
            maxInputBytes: number;
            maxTiffFrames: number;
            maxOpenInputFds: number;
            maxInFlightBytes: number;
            maxExclusivePageBytes?: number;
            provenanceStampHex?: string;
            sparseFiller?: IHostSparseFillerOptions;
            mode: Record<string, unknown>;
        };
    };
}

interface IPreparedStagedGenericPlan {
    sourcePaths: readonly string[];
    maxOpenInputFds: number;
    preflightMaxInputBytes: number | null;
    requestPayload: Record<string, unknown>;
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
    sparseFiller?: IHostSparseFillerOptions | undefined;
}

function buildHostBuildPlan(
    sourcePaths: readonly string[],
    modePayload: Record<string, unknown>,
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
}): IPreparedStagedGenericPlan {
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
}): IPreparedStagedGenericPlan {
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
    const resolvedPath = resolvePdfImageCombineHostWasmPath({overridePath: wasmPath});
    const bytes = await readFile(resolvedPath);
    return new WebAssembly.Module(bytes);
}

export function loadPdfImageCombineHostWasmModuleSync(wasmPath?: string): WebAssembly.Module {
    const resolvedPath = resolvePdfImageCombineHostWasmPath({overridePath: wasmPath});
    const bytes = readFileSync(resolvedPath);
    return new WebAssembly.Module(bytes);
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
    let tool: IPdfImageCombineHostWasmExports | null = null;
    let activeSession: IActiveHostSession | null = null;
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

    function setHostError(session: IActiveHostSession, status: number, message: string): number {
        session.lastError = message;
        return status;
    }

    const hostImports: WebAssembly.Imports = {
        evb_host: {
            evb_host_input_open(sourceIndex: number): number {
                const session = activeSession;
                if (!session) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                recordMemoryHighWater(session);
                if (isSessionCancelled(session)) {
                    return setHostError(session, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                if (sourceIndex < 0 || sourceIndex >= session.sourcePaths.length) {
                    return setHostError(session, HOST_ERR_INVALID_REQUEST, `Out-of-range host source index: ${sourceIndex}`);
                }
                if (session.openHandles.size >= session.maxOpenInputFds) {
                    return setHostError(
                        session,
                        HOST_ERR_TOO_LARGE,
                        `Open input file descriptors reached the ${session.maxOpenInputFds}-FD host ceiling`,
                    );
                }
                const inputPath = session.sourcePaths[sourceIndex]!;
                let outputIdentity: IFileIdentity | null = null;
                if (session.outputPath !== null) {
                    try {
                        outputIdentity = inspectOutputIdentityNonBlocking(session.outputPath);
                    } catch (error) {
                        if (error instanceof PdfImageCombineHostNativeError && error.code === 'native-failure') {
                            return setHostError(session, HOST_ERR_NATIVE_FAILURE, error.message);
                        }
                        return setHostError(session, HOST_ERR_IO, error instanceof Error ? error.message : String(error));
                    }
                }
                let fd: number | null = null;
                try {
                    fd = openSync(inputPath, openNonBlockingReadFlags());
                    const st = fstatSync(fd, {bigint: true});
                    if (!st.isFile()) {
                        closeSync(fd);
                        fd = null;
                        return setHostError(session, HOST_ERR_NATIVE_FAILURE, `Input is not a regular file: ${inputPath}`);
                    }
                    const inputCanonical = canonicalPathBestEffort(inputPath);
                    if (
                        identitiesAlias(st.dev, st.ino, inputCanonical, outputIdentity) ||
                        identitiesAlias(st.dev, st.ino, inputCanonical, session.stagedIdentity)
                    ) {
                        closeSync(fd);
                        fd = null;
                        return setHostError(session, HOST_ERR_NATIVE_FAILURE, `Output aliases an input file: ${inputPath}`);
                    }
                    if (session.preflightMaxInputBytes !== null && st.size > BigInt(session.preflightMaxInputBytes)) {
                        closeSync(fd);
                        fd = null;
                        return setHostError(session, HOST_ERR_TOO_LARGE, `Input file is too large to combine safely: ${inputPath}`);
                    }
                    const lenNumber = Number(st.size);
                    if (!Number.isSafeInteger(lenNumber) || lenNumber < 0) {
                        closeSync(fd);
                        fd = null;
                        return setHostError(
                            session,
                            HOST_ERR_TOO_LARGE,
                            `Input file length exceeds safe 64-bit integer ceiling: ${inputPath}`,
                        );
                    }
                    const handle = session.nextHandle++;
                    session.openHandles.set(handle, {
                        fd,
                        len: lenNumber,
                        path: inputPath,
                    });
                    fd = null;
                    return handle;
                } catch (error) {
                    if (fd !== null) {
                        try {
                            closeSync(fd);
                        } catch {
                            // Ignore close error on open failure.
                        }
                    }
                    return setHostError(session, HOST_ERR_IO, error instanceof Error ? error.message : String(error));
                }
            },

            evb_host_input_len(handle: number): number {
                const session = activeSession;
                if (!session) {
                    return -1;
                }
                const entry = session.openHandles.get(handle);
                if (!entry) {
                    session.lastError = `Invalid host input handle: ${handle}`;
                    return -1;
                }
                return entry.len;
            },

            evb_host_input_read(handle: number, offset: number, pointer: number, len: number): number {
                const session = activeSession;
                if (!session || !session.memory) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                recordMemoryHighWater(session);
                if (isSessionCancelled(session)) {
                    return setHostError(session, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                const entry = session.openHandles.get(handle);
                if (!entry) {
                    return setHostError(session, HOST_ERR_INVALID_REQUEST, `Invalid host input handle: ${handle}`);
                }
                if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                    return setHostError(session, HOST_ERR_INVALID_REQUEST, `Invalid host input read range: offset=${offset}, len=${len}`);
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const view = getCheckedWasmMemoryView(session.memory, pointer, len, 'evb_host_input_read');
                    const bytesRead = readSync(entry.fd, view, 0, len, BigInt(offset));
                    return bytesRead;
                } catch (error) {
                    return setHostError(session, HOST_ERR_IO, error instanceof Error ? error.message : String(error));
                }
            },

            evb_host_input_close(handle: number): number {
                const session = activeSession;
                if (!session) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                const entry = session.openHandles.get(handle);
                if (!entry) {
                    return 0;
                }
                session.openHandles.delete(handle);
                try {
                    closeSync(entry.fd);
                    return 0;
                } catch (error) {
                    return setHostError(session, HOST_ERR_IO, error instanceof Error ? error.message : String(error));
                }
            },

            evb_host_sink_write(offset: number, pointer: number, len: number): number {
                const session = activeSession;
                if (!session || !session.memory || session.stagedFd === null) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                recordMemoryHighWater(session);
                if (isSessionCancelled(session)) {
                    return setHostError(session, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                    return setHostError(session, HOST_ERR_TOO_LARGE, `Invalid host sink write range: offset=${offset}, len=${len}`);
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const injected = session.injectSinkWriteError?.(offset, len);
                    if (injected) {
                        throw injected;
                    }
                    const view = getCheckedWasmMemoryView(session.memory, pointer, len, 'evb_host_sink_write');
                    writeExactSync(session.stagedFd, view, offset);
                    return 0;
                } catch (error) {
                    return setHostError(session, HOST_ERR_IO, formatWriteErrnoMessage(error, 'writing staged PDF output'));
                }
            },

            evb_host_sink_zero_fill(offset: number, len: number): number {
                const session = activeSession;
                if (!session || session.stagedFd === null) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                recordMemoryHighWater(session);
                if (isSessionCancelled(session)) {
                    return setHostError(session, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                const targetLen = offset + len;
                if (
                    !Number.isSafeInteger(offset) ||
                    !Number.isSafeInteger(len) ||
                    offset < 0 ||
                    len < 0 ||
                    !Number.isSafeInteger(targetLen) ||
                    targetLen > MAX_SAFE_OFFSET
                ) {
                    return setHostError(
                        session,
                        HOST_ERR_TOO_LARGE,
                        `Host sink sparse zero-fill exceeds safe 64-bit integer range: offset=${offset}, len=${len}`,
                    );
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const injected = session.injectSinkWriteError?.(offset, len);
                    if (injected) {
                        throw injected;
                    }
                    // Extend the staged file via sparse hole without allocating physical blocks.
                    // `ftruncateSync` in Node wraps `uv_fs_ftruncate` (int64_t), and writing a single
                    // zero byte at the end if needed ensures the logical length advances cleanly.
                    try {
                        ftruncateSync(session.stagedFd, targetLen);
                    } catch {
                        writeExactSync(session.stagedFd, new Uint8Array(1), targetLen - 1);
                    }
                    return 0;
                } catch (error) {
                    return setHostError(session, HOST_ERR_IO, formatWriteErrnoMessage(error, 'extending staged PDF output'));
                }
            },

            evb_host_progress(processed: number, total: number): number {
                const session = activeSession;
                if (!session) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                recordMemoryHighWater(session);
                if (isSessionCancelled(session)) {
                    return setHostError(session, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                if (processed !== PROGRESS_CANCEL_POLL_SENTINEL && session.onProgress && total > 0) {
                    const elapsedMs = Math.max(0, Date.now() - session.startedAtMs);
                    const boundedProcessed = Math.min(processed, total);
                    const percent = Math.min(100, Math.max(0, (boundedProcessed / total) * 100));
                    const estimatedRemainingMs =
                        boundedProcessed > 0 && boundedProcessed < total
                            ? Math.round((elapsedMs / boundedProcessed) * (total - boundedProcessed))
                            : boundedProcessed >= total
                              ? 0
                              : null;
                    session.onProgress({
                        processed: boundedProcessed,
                        total,
                        percent,
                        elapsedMs,
                        estimatedRemainingMs,
                    });
                }
                return 0;
            },

            evb_host_last_error(pointer: number, maxLen: number): number {
                const session = activeSession;
                if (!session || !session.memory || maxLen <= 0 || session.lastError.length === 0) {
                    return 0;
                }
                const encoded = textEncoder.encode(session.lastError);
                const slice = encoded.byteLength > maxLen ? encoded.subarray(0, maxLen) : encoded;
                const view = getCheckedWasmMemoryView(session.memory, pointer, slice.byteLength, 'evb_host_last_error');
                view.set(slice);
                return slice.byteLength;
            },
        },
    };

    function getTool(): IPdfImageCombineHostWasmExports {
        if (!tool) {
            tool = readHostExports(new WebAssembly.Instance(wasmModule, hostImports).exports);
            recordMemoryHighWater(activeSession);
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

    function closeAllOpenHandles(session: IActiveHostSession) {
        for (const entry of session.openHandles.values()) {
            try {
                closeSync(entry.fd);
            } catch {
                // Best-effort FD release on teardown.
            }
        }
        session.openHandles.clear();
    }

    function runHostCall(requestPayload: unknown, session: IActiveHostSession): Uint8Array {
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
        session.memory = active.memory;
        activeSession = session;
        recordMemoryHighWater(session);

        let resultCode: number;
        try {
            getCheckedWasmMemoryView(active.memory, pointer, request.byteLength, 'evb-pdf-image-combine-host request').set(request);
            resultCode = active.buildPdfHost(pointer, request.byteLength);
            recordMemoryHighWater(session);
        } catch (error) {
            dispose();
            throw new PdfImageCombineHostNativeError(
                error instanceof WebAssembly.RuntimeError ? 'panic' : 'native-failure',
                error instanceof Error ? error.message : String(error),
                session.cancelled,
            );
        } finally {
            closeAllOpenHandles(session);
            activeSession = null;
        }

        try {
            if (resultCode !== 0) {
                const envelope = readErrorEnvelope(active, resultCode);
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
        plan: Pick<IPreparedHostBuildPlan, 'sourcePaths' | 'maxOpenInputFds' | 'preflightMaxInputBytes'> & {requestPayload: unknown},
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

            const session: IActiveHostSession = {
                sourcePaths: plan.sourcePaths,
                outputPath,
                stagedPath,
                stagedFd,
                stagedIdentity: {
                    dev: stagedStat.dev,
                    ino: stagedStat.ino,
                    canonicalPath: canonicalPathBestEffort(stagedPath),
                },
                openHandles: new Map(),
                nextHandle: 1,
                maxOpenInputFds: plan.maxOpenInputFds,
                preflightMaxInputBytes: plan.preflightMaxInputBytes,
                lastError: '',
                cancelled: false,
                startedAtMs,
                memory: null,
                wasmMemoryHighWaterBytes: 0,
                onProgress: buildOptions.onProgress,
                isCancelled: buildOptions.isCancelled,
                cancelFlag: buildOptions.cancelFlag,
                injectSinkWriteError: buildOptions.injectSinkWriteError,
            };

            const rawResponse = runHostCall(plan.requestPayload, session);
            const wireResponse = JSON.parse(textDecoder.decode(rawResponse)) as IHostBuildPdfWireResponse;

            // Final cancellation check before fsync + atomic publication.
            if (isSessionCancelled(session)) {
                throw new PdfImageCombineHostNativeError('io', 'PDF image combine was cancelled', true);
            }

            try {
                fsyncSync(stagedFd);
            } catch (error) {
                throw new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'flushing staged output'));
            }
            const finalStagedStat = fstatSync(stagedFd);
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

    function executeStagedConvertImage(
        plan: IPreparedStagedGenericPlan,
        convertOptions: IHostConvertImageOptions,
    ): IHostConvertImageResult {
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

            const session: IActiveHostSession = {
                sourcePaths: plan.sourcePaths,
                outputPath,
                stagedPath,
                stagedFd,
                stagedIdentity: {
                    dev: stagedStat.dev,
                    ino: stagedStat.ino,
                    canonicalPath: canonicalPathBestEffort(stagedPath),
                },
                openHandles: new Map(),
                nextHandle: 1,
                maxOpenInputFds: plan.maxOpenInputFds,
                preflightMaxInputBytes: plan.preflightMaxInputBytes,
                lastError: '',
                cancelled: false,
                startedAtMs,
                memory: null,
                wasmMemoryHighWaterBytes: 0,
                onProgress: undefined,
                isCancelled: convertOptions.isCancelled,
                cancelFlag: convertOptions.cancelFlag,
                injectSinkWriteError: convertOptions.injectSinkWriteError,
            };

            const rawResponse = runHostCall(plan.requestPayload, session);
            const wireResponse = JSON.parse(textDecoder.decode(rawResponse)) as IHostConvertImageWireResponse;

            if (isSessionCancelled(session)) {
                throw new PdfImageCombineHostNativeError('io', 'Image conversion was cancelled', true);
            }

            try {
                fsyncSync(stagedFd);
            } catch (error) {
                throw new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'flushing staged image output'));
            }
            const finalStagedStat = fstatSync(stagedFd);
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
        const session: IActiveHostSession = {
            sourcePaths: [probeOptions.inputPath],
            outputPath: null,
            stagedPath: null,
            stagedFd: null,
            stagedIdentity: null,
            openHandles: new Map(),
            nextHandle: 1,
            maxOpenInputFds: 2,
            preflightMaxInputBytes:
                probeOptions.maxInputBytes === undefined ? DEFAULT_HOST_COMBINE_MAX_INPUT_BYTES : probeOptions.maxInputBytes,
            lastError: '',
            cancelled: false,
            startedAtMs: Date.now(),
            memory: null,
            wasmMemoryHighWaterBytes: 0,
            onProgress: undefined,
            isCancelled: probeOptions.isCancelled,
            cancelFlag: undefined,
            injectSinkWriteError: undefined,
        };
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
        return JSON.parse(textDecoder.decode(raw)) as IHostNetpbmProbeResult;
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
        const session: IActiveHostSession = {
            sourcePaths: [rangeOptions.path],
            outputPath: null,
            stagedPath: null,
            stagedFd: null,
            stagedIdentity: null,
            openHandles: new Map(),
            nextHandle: 1,
            maxOpenInputFds: 2,
            preflightMaxInputBytes: null,
            lastError: '',
            cancelled: false,
            startedAtMs: Date.now(),
            memory: null,
            wasmMemoryHighWaterBytes: 0,
            onProgress: undefined,
            isCancelled: rangeOptions.isCancelled,
            cancelFlag: undefined,
            injectSinkWriteError: undefined,
        };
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
    createWorker?: ((script: string, options: WorkerOptions) => Worker) | undefined;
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

const WORKER_STAGED_HOST_SCRIPT = `
const {parentPort, workerData} = require('node:worker_threads');
const fs = require('node:fs');

const {
    wasmModule,
    responseKind,
    outputPath,
    stagedOutputPath,
    stagedIdentity: initialStagedIdentity,
    sourcePaths,
    maxOpenInputFds,
    preflightMaxInputBytes,
    requestPayload,
    allocAbiVersion,
    hostAbiVersion,
    cancelBuffer,
    debugDelayPerPageMs,
} = workerData;

const cancelFlag = new Int32Array(cancelBuffer);
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();
const openHandles = new Map();
let nextHandle = 1;
let lastError = '';
let stagedFd = null;
let stagedIdentity = initialStagedIdentity || null;
let memory = null;
let wasmMemoryHighWaterBytes = 0;
const startedAtMs = Date.now();

function checkMemory() {
    if (memory && memory.buffer.byteLength > wasmMemoryHighWaterBytes) {
        wasmMemoryHighWaterBytes = memory.buffer.byteLength;
    }
}
function isCancelled() {
    return Atomics.load(cancelFlag, 0) !== 0;
}
function nonBlockFlags() {
    return fs.constants.O_RDONLY | (typeof fs.constants.O_NONBLOCK === 'number' ? fs.constants.O_NONBLOCK : 0);
}
function canonicalPath(filePath) {
    try {
        return fs.realpathSync(filePath);
    } catch {
        return null;
    }
}
function sameCanonicalPath(left, right) {
    if (!left || !right) {
        return false;
    }
    return process.platform === 'win32' ? left.toLowerCase() === right.toLowerCase() : left === right;
}
function inspectOutput() {
    if (!outputPath) {
        return null;
    }
    let fd = null;
    try {
        fd = fs.openSync(outputPath, nonBlockFlags());
        const st = fs.fstatSync(fd, {bigint: true});
        if (!st.isFile()) {
            const err = new Error('Output is not a regular file: ' + outputPath);
            err.nativeCode = 'native-failure';
            throw err;
        }
        return {dev: st.dev, ino: st.ino, canon: canonicalPath(outputPath)};
    } catch (e) {
        if (e && e.nativeCode) {
            throw e;
        }
        if (e && e.code === 'ENOENT') {
            return null;
        }
        if (e && (e.code === 'EACCES' || e.code === 'EPERM')) {
            const st = fs.statSync(outputPath, {bigint: true});
            if (!st.isFile()) {
                const err = new Error('Output is not a regular file: ' + outputPath);
                err.nativeCode = 'native-failure';
                throw err;
            }
            return {dev: st.dev, ino: st.ino, canon: canonicalPath(outputPath)};
        }
        throw e;
    } finally {
        if (fd !== null) {
            try { fs.closeSync(fd); } catch {}
        }
    }
}
function formatWriteError(err, phase) {
    if (err && (err.code === 'ENOSPC' || err.code === 'EDQUOT')) {
        return 'No space left on device (' + err.code + ') while ' + phase;
    }
    return err instanceof Error ? err.message : String(err);
}

let terminalMessage = null;

try {
    if (stagedOutputPath) {
        inspectOutput();
        stagedFd = fs.openSync(stagedOutputPath, fs.constants.O_RDWR);
        const stStaged = fs.fstatSync(stagedFd, {bigint: true});
        if (!stStaged.isFile()) {
            const err = new Error('Staged output is not a regular file: ' + stagedOutputPath);
            err.nativeCode = 'native-failure';
            throw err;
        }
        const actualCanon = canonicalPath(stagedOutputPath);
        const hasDeviceInode = Boolean(stagedIdentity && stStaged.ino !== 0n && stagedIdentity.ino !== 0n);
        const matchesParent = Boolean(
            stagedIdentity &&
                (hasDeviceInode
                    ? stStaged.dev === stagedIdentity.dev && stStaged.ino === stagedIdentity.ino
                    : sameCanonicalPath(actualCanon, stagedIdentity.canon)),
        );
        if (!matchesParent) {
            const err = new Error('Staged output identity changed before write: ' + stagedOutputPath);
            err.nativeCode = 'native-failure';
            throw err;
        }
        stagedIdentity = {dev: stStaged.dev, ino: stStaged.ino, canon: actualCanon};
    }

    const instance = new WebAssembly.Instance(wasmModule, {
        evb_host: {
            evb_host_input_open(sourceIndex) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                if (sourceIndex < 0 || sourceIndex >= sourcePaths.length) {
                    lastError = 'Out-of-range host source index: ' + sourceIndex;
                    return -4;
                }
                if (openHandles.size >= maxOpenInputFds) {
                    lastError = 'Open input file descriptors reached the ' + maxOpenInputFds + '-FD host ceiling';
                    return -2;
                }
                const p = sourcePaths[sourceIndex];
                let outId = null;
                try {
                    outId = inspectOutput();
                } catch (e) {
                    lastError = e instanceof Error ? e.message : String(e);
                    return e && e.nativeCode === 'native-failure' ? -3 : -1;
                }
                let fd = null;
                try {
                    fd = fs.openSync(p, nonBlockFlags());
                    const st = fs.fstatSync(fd, {bigint: true});
                    if (!st.isFile()) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input is not a regular file: ' + p;
                        return -3;
                    }
                    const inCanon = canonicalPath(p);
                    const aliases = (id) =>
                        Boolean(
                            id &&
                                ((st.ino !== 0n && id.ino !== 0n && st.dev === id.dev && st.ino === id.ino) ||
                                    sameCanonicalPath(inCanon, id.canon)),
                        );
                    if (aliases(outId) || aliases(stagedIdentity)) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Output aliases an input file: ' + p;
                        return -3;
                    }
                    if (preflightMaxInputBytes !== null && st.size > BigInt(preflightMaxInputBytes)) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input file is too large to combine safely: ' + p;
                        return -2;
                    }
                    const lenNumber = Number(st.size);
                    if (!Number.isSafeInteger(lenNumber) || lenNumber < 0) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input file length exceeds safe 64-bit integer ceiling: ' + p;
                        return -2;
                    }
                    const h = nextHandle++;
                    openHandles.set(h, {fd, len: lenNumber});
                    fd = null;
                    return h;
                } catch (e) {
                    if (fd !== null) {
                        try { fs.closeSync(fd); } catch {}
                    }
                    lastError = e instanceof Error ? e.message : String(e);
                    return -1;
                }
            },
            evb_host_input_len(h) {
                const e = openHandles.get(h);
                if (!e) {
                    lastError = 'Invalid host input handle: ' + h;
                    return -1;
                }
                return e.len;
            },
            evb_host_input_read(h, offset, ptr, len) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                const e = openHandles.get(h);
                if (!e) {
                    lastError = 'Invalid host input handle: ' + h;
                    return -4;
                }
                if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                    lastError = 'Invalid host input read range: offset=' + offset + ', len=' + len;
                    return -4;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const view = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
                    return fs.readSync(e.fd, view, 0, len >>> 0, BigInt(offset));
                } catch (err) {
                    lastError = err instanceof Error ? err.message : String(err);
                    return -1;
                }
            },
            evb_host_input_close(h) {
                const e = openHandles.get(h);
                if (!e) {
                    return 0;
                }
                openHandles.delete(h);
                try {
                    fs.closeSync(e.fd);
                    return 0;
                } catch (err) {
                    lastError = err instanceof Error ? err.message : String(err);
                    return -1;
                }
            },
            evb_host_sink_write(offset, ptr, len) {
                checkMemory();
                if (stagedFd === null) {
                    lastError = 'Host sink is not open';
                    return -4;
                }
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                    lastError = 'Invalid host sink write range: offset=' + offset + ', len=' + len;
                    return -2;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const view = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
                    let written = 0;
                    while (written < view.byteLength) {
                        const n = fs.writeSync(stagedFd, view, written, view.byteLength - written, offset + written);
                        if (n <= 0) {
                            lastError = 'Short write while writing staged output';
                            return -1;
                        }
                        written += n;
                    }
                    return 0;
                } catch (err) {
                    lastError = formatWriteError(err, 'writing staged output');
                    return -1;
                }
            },
            evb_host_sink_zero_fill(offset, len) {
                checkMemory();
                if (stagedFd === null) {
                    lastError = 'Host sink is not open';
                    return -4;
                }
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                const targetLen = offset + len;
                if (
                    !Number.isSafeInteger(offset) ||
                    !Number.isSafeInteger(len) ||
                    offset < 0 ||
                    len < 0 ||
                    !Number.isSafeInteger(targetLen)
                ) {
                    lastError = 'Host sink sparse zero-fill exceeds safe 64-bit integer range';
                    return -2;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    try {
                        fs.ftruncateSync(stagedFd, targetLen);
                    } catch {
                        fs.writeSync(stagedFd, new Uint8Array(1), 0, 1, targetLen - 1);
                    }
                    return 0;
                } catch (err) {
                    lastError = formatWriteError(err, 'extending staged output');
                    return -1;
                }
            },
            evb_host_progress(processed, total) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                if (processed !== 0xffffffff && total > 0) {
                    const elapsedMs = Math.max(0, Date.now() - startedAtMs);
                    const boundedProcessed = Math.min(processed, total);
                    const percent = Math.min(100, Math.max(0, (boundedProcessed / total) * 100));
                    parentPort.postMessage({
                        type: 'progress',
                        progress: {
                            processed: boundedProcessed,
                            total,
                            percent,
                            elapsedMs,
                            estimatedRemainingMs:
                                boundedProcessed > 0 && boundedProcessed < total
                                    ? Math.round((elapsedMs / boundedProcessed) * (total - boundedProcessed))
                                    : boundedProcessed >= total
                                      ? 0
                                      : null,
                        },
                    });
                    if (debugDelayPerPageMs > 0 && boundedProcessed < total) {
                        Atomics.wait(cancelFlag, 0, 0, debugDelayPerPageMs);
                        if (isCancelled()) {
                            lastError = 'PDF image combine was cancelled';
                            return -5;
                        }
                    }
                }
                return 0;
            },
            evb_host_last_error(ptr, maxLen) {
                if (!lastError || maxLen <= 0) {
                    return 0;
                }
                const enc = textEncoder.encode(lastError);
                const slice = enc.byteLength > maxLen ? enc.subarray(0, maxLen) : enc;
                new Uint8Array(memory.buffer, ptr >>> 0, slice.byteLength).set(slice);
                return slice.byteLength;
            },
        },
    });
    const ex = instance.exports;
    if (
        !(ex.memory instanceof WebAssembly.Memory) ||
        typeof ex.evb_wasm_request_allocation_abi_version !== 'function' ||
        ex.evb_wasm_request_allocation_abi_version() !== allocAbiVersion ||
        typeof ex.evb_pdf_image_combine_host_abi_version !== 'function' ||
        ex.evb_pdf_image_combine_host_abi_version() !== hostAbiVersion ||
        typeof ex.evb_pdf_image_combine_alloc !== 'function' ||
        typeof ex.evb_pdf_image_combine_free !== 'function' ||
        typeof ex.evb_pdf_image_combine_build_pdf_host !== 'function'
    ) {
        throw Object.assign(new Error('evb-pdf-image-combine-host.wasm does not match this version of the app'), {
            nativeCode: 'native-failure',
        });
    }
    memory = ex.memory;
    checkMemory();

    const reqBytes = textEncoder.encode(JSON.stringify(requestPayload));
    const ptr = ex.evb_pdf_image_combine_alloc(reqBytes.byteLength);
    if (ptr === 0) {
        throw Object.assign(new Error('Image-combine host WASM could not allocate request memory'), {
            nativeCode: 'too-large',
        });
    }
    let rc;
    try {
        new Uint8Array(memory.buffer, ptr >>> 0, reqBytes.byteLength).set(reqBytes);
        rc = ex.evb_pdf_image_combine_build_pdf_host(ptr, reqBytes.byteLength);
        checkMemory();
        if (rc !== 0) {
            const errLen = ex.evb_pdf_image_combine_error_len();
            const errText =
                errLen > 0
                    ? textDecoder.decode(new Uint8Array(memory.buffer, ex.evb_pdf_image_combine_error_ptr() >>> 0, errLen))
                    : '{"code":"native-failure","message":"host wasm failed"}';
            terminalMessage = {type: 'error', envelope: JSON.parse(errText), cancelled: isCancelled()};
        } else {
            const outLen = ex.evb_pdf_image_combine_output_len();
            const outText = textDecoder.decode(new Uint8Array(memory.buffer, ex.evb_pdf_image_combine_output_ptr() >>> 0, outLen));
            const wire = JSON.parse(outText);
            if (isCancelled()) {
                terminalMessage = {
                    type: 'error',
                    envelope: {code: 'io', message: 'PDF image combine was cancelled'},
                    cancelled: true,
                };
            } else if (responseKind === 'probe') {
                terminalMessage = {
                    type: 'staged',
                    result: wire,
                };
            } else {
                fs.fsyncSync(stagedFd);
                const finalStat = fs.fstatSync(stagedFd);
                fs.closeSync(stagedFd);
                stagedFd = null;
                if (responseKind === 'convert') {
                    terminalMessage = {
                        type: 'staged',
                        result: {
                            outputPath,
                            width: wire.width,
                            height: wire.height,
                            channels: wire.channels,
                            bytesWritten: wire.bytesWritten,
                            logicalOutputBytes: finalStat.size,
                            allocatedOutputDiskBytes: finalStat.blocks * 512,
                            wasmLinearMemoryHighWaterBytes: wasmMemoryHighWaterBytes,
                            wasmLinearMemoryEndBytes: memory.buffer.byteLength,
                            elapsedMs: Math.max(0, Date.now() - startedAtMs),
                        },
                    };
                } else {
                    // S2: worker NEVER renames or unlinks staging; parent owns publication/cleanup after exit.
                    terminalMessage = {
                        type: 'staged',
                        result: {
                            outputPath,
                            pageCount: wire.pageCount,
                            processedSpecs: wire.processedSpecs,
                            bytesWritten: wire.bytesWritten,
                            logicalOutputBytes: finalStat.size,
                            allocatedOutputDiskBytes: finalStat.blocks * 512,
                            peakOpenFds: wire.peakOpenFds,
                            peakInFlightBytes: wire.peakInFlightBytes,
                            exclusiveAdmissions: wire.exclusiveAdmissions,
                            wasmLinearMemoryHighWaterBytes: wasmMemoryHighWaterBytes,
                            wasmLinearMemoryEndBytes: memory.buffer.byteLength,
                            elapsedMs: Math.max(0, Date.now() - startedAtMs),
                            workerCount: 1,
                        },
                    };
                }
            }
        }
    } finally {
        try {
            ex.evb_pdf_image_combine_free(ptr, reqBytes.byteLength);
        } catch {}
    }
} catch (err) {
    terminalMessage = {
        type: 'error',
        envelope: {
            code: err && typeof err.nativeCode === 'string' ? err.nativeCode : 'io',
            message: err instanceof Error ? err.message : String(err),
        },
        cancelled: isCancelled(),
    };
} finally {
    for (const entry of openHandles.values()) {
        try { fs.closeSync(entry.fd); } catch {}
    }
    openHandles.clear();
    if (stagedFd !== null) {
        try { fs.closeSync(stagedFd); } catch {}
        stagedFd = null;
    }
}

if (terminalMessage) {
    parentPort.postMessage(terminalMessage);
    // Stay alive until the parent terminates or closes us so the terminal message
    // is always delivered before the parent observes the worker 'exit' event.
    parentPort.once('message', () => {
        parentPort.close();
    });
}
`;

const WORKER_PREPARE_PAGE_SCRIPT = `
const {parentPort, workerData} = require('node:worker_threads');
const fs = require('node:fs');

const {
    wasmModule,
    outputPath,
    stagedIdentity,
    sourcePaths,
    maxOpenInputFds,
    preflightMaxInputBytes,
    prepareCommon,
    allocAbiVersion,
    hostAbiVersion,
    cancelBuffer,
    debugDelayPerPageMs,
} = workerData;

const cancelFlag = new Int32Array(cancelBuffer);
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();
const openHandles = new Map();
let nextHandle = 1;
let lastError = '';
let memory = null;
let wasmMemoryHighWaterBytes = 0;

function checkMemory() {
    if (memory && memory.buffer.byteLength > wasmMemoryHighWaterBytes) {
        wasmMemoryHighWaterBytes = memory.buffer.byteLength;
    }
}
function isCancelled() {
    return Atomics.load(cancelFlag, 0) !== 0;
}
function nonBlockFlags() {
    return fs.constants.O_RDONLY | (typeof fs.constants.O_NONBLOCK === 'number' ? fs.constants.O_NONBLOCK : 0);
}
function canonicalPath(filePath) {
    try {
        return fs.realpathSync(filePath);
    } catch {
        return null;
    }
}
function sameCanonicalPath(left, right) {
    if (!left || !right) {
        return false;
    }
    return process.platform === 'win32' ? left.toLowerCase() === right.toLowerCase() : left === right;
}
function inspectOutput() {
    let fd = null;
    try {
        fd = fs.openSync(outputPath, nonBlockFlags());
        const st = fs.fstatSync(fd, {bigint: true});
        if (!st.isFile()) {
            const err = new Error('Output is not a regular file: ' + outputPath);
            err.nativeCode = 'native-failure';
            throw err;
        }
        return {dev: st.dev, ino: st.ino, canon: canonicalPath(outputPath)};
    } catch (e) {
        if (e && e.nativeCode) {
            throw e;
        }
        if (e && e.code === 'ENOENT') {
            return null;
        }
        if (e && (e.code === 'EACCES' || e.code === 'EPERM')) {
            const st = fs.statSync(outputPath, {bigint: true});
            if (!st.isFile()) {
                const err = new Error('Output is not a regular file: ' + outputPath);
                err.nativeCode = 'native-failure';
                throw err;
            }
            return {dev: st.dev, ino: st.ino, canon: canonicalPath(outputPath)};
        }
        throw e;
    } finally {
        if (fd !== null) {
            try { fs.closeSync(fd); } catch {}
        }
    }
}
function closeAllHandles() {
    for (const entry of openHandles.values()) {
        try { fs.closeSync(entry.fd); } catch {}
    }
    openHandles.clear();
}

let ex = null;
try {
    const instance = new WebAssembly.Instance(wasmModule, {
        evb_host: {
            evb_host_input_open(sourceIndex) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                if (sourceIndex < 0 || sourceIndex >= sourcePaths.length) {
                    lastError = 'Out-of-range host source index: ' + sourceIndex;
                    return -4;
                }
                if (openHandles.size >= maxOpenInputFds) {
                    lastError = 'Open input file descriptors reached the ' + maxOpenInputFds + '-FD host ceiling';
                    return -2;
                }
                const p = sourcePaths[sourceIndex];
                let outId = null;
                try {
                    outId = inspectOutput();
                } catch (e) {
                    lastError = e instanceof Error ? e.message : String(e);
                    return e && e.nativeCode === 'native-failure' ? -3 : -1;
                }
                let fd = null;
                try {
                    fd = fs.openSync(p, nonBlockFlags());
                    const st = fs.fstatSync(fd, {bigint: true});
                    if (!st.isFile()) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input is not a regular file: ' + p;
                        return -3;
                    }
                    const inCanon = canonicalPath(p);
                    const aliases = (id) =>
                        Boolean(
                            id &&
                                ((st.ino !== 0n && id.ino !== 0n && st.dev === id.dev && st.ino === id.ino) ||
                                    sameCanonicalPath(inCanon, id.canon)),
                        );
                    if (aliases(outId) || aliases(stagedIdentity)) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Output aliases an input file: ' + p;
                        return -3;
                    }
                    if (preflightMaxInputBytes !== null && st.size > BigInt(preflightMaxInputBytes)) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input file is too large to combine safely: ' + p;
                        return -2;
                    }
                    const lenNumber = Number(st.size);
                    if (!Number.isSafeInteger(lenNumber) || lenNumber < 0) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input file length exceeds safe 64-bit integer ceiling: ' + p;
                        return -2;
                    }
                    const h = nextHandle++;
                    openHandles.set(h, {fd, len: lenNumber});
                    fd = null;
                    return h;
                } catch (e) {
                    if (fd !== null) {
                        try { fs.closeSync(fd); } catch {}
                    }
                    lastError = e instanceof Error ? e.message : String(e);
                    return -1;
                }
            },
            evb_host_input_len(h) {
                const e = openHandles.get(h);
                if (!e) {
                    lastError = 'Invalid host input handle: ' + h;
                    return -1;
                }
                return e.len;
            },
            evb_host_input_read(h, offset, ptr, len) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                const e = openHandles.get(h);
                if (!e) {
                    lastError = 'Invalid host input handle: ' + h;
                    return -4;
                }
                if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                    lastError = 'Invalid host input read range: offset=' + offset + ', len=' + len;
                    return -4;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const view = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
                    return fs.readSync(e.fd, view, 0, len >>> 0, BigInt(offset));
                } catch (err) {
                    lastError = err instanceof Error ? err.message : String(err);
                    return -1;
                }
            },
            evb_host_input_close(h) {
                const e = openHandles.get(h);
                if (!e) {
                    return 0;
                }
                openHandles.delete(h);
                try {
                    fs.closeSync(e.fd);
                    return 0;
                } catch (err) {
                    lastError = err instanceof Error ? err.message : String(err);
                    return -1;
                }
            },
            evb_host_sink_write() {
                lastError = 'Prepare worker does not own a sink';
                return -4;
            },
            evb_host_sink_zero_fill() {
                lastError = 'Prepare worker does not own a sink';
                return -4;
            },
            evb_host_progress() {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                return 0;
            },
            evb_host_last_error(ptr, maxLen) {
                if (!lastError || maxLen <= 0) {
                    return 0;
                }
                const enc = textEncoder.encode(lastError);
                const slice = enc.byteLength > maxLen ? enc.subarray(0, maxLen) : enc;
                new Uint8Array(memory.buffer, ptr >>> 0, slice.byteLength).set(slice);
                return slice.byteLength;
            },
        },
    });
    ex = instance.exports;
    if (
        !(ex.memory instanceof WebAssembly.Memory) ||
        typeof ex.evb_wasm_request_allocation_abi_version !== 'function' ||
        ex.evb_wasm_request_allocation_abi_version() !== allocAbiVersion ||
        typeof ex.evb_pdf_image_combine_host_abi_version !== 'function' ||
        ex.evb_pdf_image_combine_host_abi_version() !== hostAbiVersion ||
        typeof ex.evb_pdf_image_combine_alloc !== 'function' ||
        typeof ex.evb_pdf_image_combine_free !== 'function' ||
        typeof ex.evb_pdf_image_combine_build_pdf_host !== 'function'
    ) {
        throw Object.assign(new Error('evb-pdf-image-combine-host.wasm does not match this version of the app'), {
            nativeCode: 'native-failure',
        });
    }
    memory = ex.memory;
    checkMemory();
} catch (err) {
    parentPort.postMessage({
        type: 'error',
        seq: -1,
        envelope: {
            code: err && typeof err.nativeCode === 'string' ? err.nativeCode : 'native-failure',
            message: err instanceof Error ? err.message : String(err),
        },
        cancelled: isCancelled(),
    });
    parentPort.close();
}

if (ex) {
    parentPort.on('message', (msg) => {
        if (!msg || typeof msg !== 'object') {
            return;
        }
        if (msg.type === 'shutdown') {
            closeAllHandles();
            parentPort.close();
            return;
        }
        if (msg.type !== 'prepare') {
            return;
        }
        const seq = msg.seq;
        lastError = '';
        try {
            if (isCancelled()) {
                parentPort.postMessage({
                    type: 'error',
                    seq,
                    envelope: {code: 'io', message: 'PDF image combine was cancelled'},
                    cancelled: true,
                });
                return;
            }
            const reqBytes = textEncoder.encode(
                JSON.stringify({
                    operation: {
                        kind: 'prepare-page',
                        ...prepareCommon,
                        ...(typeof msg.maxInFlightBytes === 'number' ? {maxInFlightBytes: msg.maxInFlightBytes} : {}),
                        ...(typeof msg.maxExclusivePageBytes === 'number' ? {maxExclusivePageBytes: msg.maxExclusivePageBytes} : {}),
                        spec: msg.spec,
                    },
                }),
            );
            const ptr = ex.evb_pdf_image_combine_alloc(reqBytes.byteLength);
            if (ptr === 0) {
                parentPort.postMessage({
                    type: 'error',
                    seq,
                    envelope: {code: 'too-large', message: 'Image-combine host WASM could not allocate request memory'},
                    cancelled: false,
                });
                return;
            }
            try {
                new Uint8Array(memory.buffer, ptr >>> 0, reqBytes.byteLength).set(reqBytes);
                const rc = ex.evb_pdf_image_combine_build_pdf_host(ptr, reqBytes.byteLength);
                checkMemory();
                if (rc !== 0) {
                    const errLen = ex.evb_pdf_image_combine_error_len();
                    const errText =
                        errLen > 0
                            ? textDecoder.decode(new Uint8Array(memory.buffer, ex.evb_pdf_image_combine_error_ptr() >>> 0, errLen))
                            : '{"code":"native-failure","message":"host wasm prepare failed"}';
                    parentPort.postMessage({
                        type: 'error',
                        seq,
                        envelope: JSON.parse(errText),
                        cancelled: isCancelled(),
                    });
                    return;
                }
                if (debugDelayPerPageMs > 0) {
                    Atomics.wait(cancelFlag, 0, 0, debugDelayPerPageMs);
                    if (isCancelled()) {
                        parentPort.postMessage({
                            type: 'error',
                            seq,
                            envelope: {code: 'io', message: 'PDF image combine was cancelled'},
                            cancelled: true,
                        });
                        return;
                    }
                }
                const outLen = ex.evb_pdf_image_combine_output_len();
                const outCopy = new Uint8Array(outLen);
                outCopy.set(new Uint8Array(memory.buffer, ex.evb_pdf_image_combine_output_ptr() >>> 0, outLen));
                parentPort.postMessage(
                    {
                        type: 'prepared',
                        seq,
                        payload: outCopy,
                        wasmMemoryHighWaterBytes,
                        wasmMemoryEndBytes: memory.buffer.byteLength,
                    },
                    [outCopy.buffer],
                );
            } finally {
                closeAllHandles();
                try {
                    ex.evb_pdf_image_combine_free(ptr, reqBytes.byteLength);
                } catch {}
            }
        } catch (err) {
            closeAllHandles();
            parentPort.postMessage({
                type: 'error',
                seq,
                envelope: {
                    code: err && typeof err.nativeCode === 'string' ? err.nativeCode : 'io',
                    message: err instanceof Error ? err.message : String(err),
                },
                cancelled: isCancelled(),
            });
        }
    });
}
`;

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

function parseNetpbmHeaderFromBuffer(
    buf: Uint8Array,
    len: number,
): {width: number; height: number; channels: number; rawBytes: number} | null {
    if (len < 6 || buf[0] !== 0x50) {
        return null;
    }
    const kind = buf[1];
    if (kind !== 0x34 && kind !== 0x35 && kind !== 0x36) {
        return null;
    }
    const isP4 = kind === 0x34;
    const channels = kind === 0x36 ? 3 : 1;
    let offset = 2;
    const tokens: number[] = [];
    const expectedTokens = isP4 ? 2 : 3;
    while (offset < len && tokens.length < expectedTokens) {
        while (offset < len) {
            const b = buf[offset]!;
            if (b === 0x20 || b === 0x09 || b === 0x0a || b === 0x0d) {
                offset += 1;
                continue;
            }
            if (b === 0x23) {
                while (offset < len && buf[offset] !== 0x0a) {
                    offset += 1;
                }
                continue;
            }
            break;
        }
        if (offset >= len) {
            break;
        }
        let val = 0;
        let digits = 0;
        while (offset < len) {
            const b = buf[offset]!;
            if (b >= 0x30 && b <= 0x39) {
                val = val * 10 + (b - 0x30);
                digits += 1;
                offset += 1;
            } else {
                break;
            }
        }
        if (digits === 0) {
            return null;
        }
        tokens.push(val);
    }
    if (tokens.length < expectedTokens) {
        return null;
    }
    const width = tokens[0]!;
    const height = tokens[1]!;
    if (width <= 0 || height <= 0) {
        return null;
    }
    const rawBytes = isP4 ? Math.ceil(width / 8) * height : width * height * channels;
    return {width, height, channels, rawBytes};
}

function parseJpegSofDimensions(buf: Uint8Array, len: number): {width: number; height: number; channels: number} | null {
    if (len < 4 || buf[0] !== 0xff || buf[1] !== 0xd8) {
        return null;
    }
    let pos = 2;
    while (pos + 3 < len) {
        while (pos < len && buf[pos] !== 0xff) {
            pos += 1;
        }
        while (pos < len && buf[pos] === 0xff) {
            pos += 1;
        }
        if (pos >= len) {
            break;
        }
        const marker = buf[pos]!;
        pos += 1;
        if (marker === 0xd8 || marker === 0xd9 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
            continue;
        }
        if (pos + 2 > len) {
            break;
        }
        const segmentLen = (buf[pos]! << 8) | buf[pos + 1]!;
        if (segmentLen < 2) {
            break;
        }
        const isSof =
            (marker >= 0xc0 && marker <= 0xc3) ||
            (marker >= 0xc5 && marker <= 0xc7) ||
            (marker >= 0xc9 && marker <= 0xcb) ||
            (marker >= 0xcd && marker <= 0xcf);
        if (isSof && pos + 8 <= len) {
            const height = (buf[pos + 3]! << 8) | buf[pos + 4]!;
            const width = (buf[pos + 5]! << 8) | buf[pos + 6]!;
            const channels = buf[pos + 7]!;
            if (width > 0 && height > 0) {
                return {width, height, channels: channels > 0 ? channels : 3};
            }
            return null;
        }
        pos += segmentLen;
    }
    return null;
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
        const probeLen = Math.min(4096, fileSize);
        const header = Buffer.allocUnsafe(probeLen);
        const bytesRead = probeLen > 0 ? readSync(fd, header, 0, probeLen, 0) : 0;

        if (isTiffHeaderMagic(header, bytesRead) || extIsTiff) {
            return {fileSize, isTiff: true, format: 'tiff', width: 0, height: 0, channels: 0, rawDecodedBytes: fileSize};
        }
        const netpbm = parseNetpbmHeaderFromBuffer(header, bytesRead);
        if (netpbm) {
            return {
                fileSize,
                isTiff: false,
                format: 'netpbm',
                width: netpbm.width,
                height: netpbm.height,
                channels: netpbm.channels,
                rawDecodedBytes: netpbm.rawBytes,
            };
        }
        if (
            bytesRead >= 26 &&
            header[0] === 0x89 &&
            header[1] === 0x50 &&
            header[2] === 0x4e &&
            header[3] === 0x47 &&
            header[4] === 0x0d &&
            header[5] === 0x0a &&
            header[6] === 0x1a &&
            header[7] === 0x0a
        ) {
            const width = header.readUInt32BE(16);
            const height = header.readUInt32BE(20);
            const colorType = header[25]!;
            const channels = colorType === 0 ? 1 : colorType === 2 ? 3 : colorType === 4 ? 2 : colorType === 6 ? 4 : 3;
            return {
                fileSize,
                isTiff: false,
                format: 'png',
                width,
                height,
                channels,
                rawDecodedBytes: width * height * channels,
            };
        }
        if (bytesRead >= 26 && header[0] === 0x42 && header[1] === 0x4d) {
            const width = Math.abs(header.readInt32LE(18));
            const height = Math.abs(header.readInt32LE(22));
            return {
                fileSize,
                isTiff: false,
                format: 'bmp',
                width,
                height,
                channels: 3,
                rawDecodedBytes: width * height * 3,
            };
        }
        if (bytesRead >= 4 && header[0] === 0xff && header[1] === 0xd8) {
            const sof = parseJpegSofDimensions(header, bytesRead);
            return {
                fileSize,
                isTiff: false,
                format: 'jpeg',
                width: sof?.width ?? 0,
                height: sof?.height ?? 0,
                channels: sof?.channels ?? 3,
                rawDecodedBytes: sof ? sof.width * sof.height * sof.channels : fileSize,
            };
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

function createStagingFileExclusively(stagedOutputPath: string): {
    dev: bigint;
    ino: bigint;
    canon: string | null;
} {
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

async function runSingleStagedHostWorker<TResult>(params: {
    wasmModule: WebAssembly.Module;
    responseKind: 'combine' | 'convert' | 'probe';
    outputPath: string | null;
    stagedOutputPath: string | null;
    sourcePaths: readonly string[];
    maxOpenInputFds: number;
    preflightMaxInputBytes: number | null;
    requestPayload: unknown;
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
    debugDelayPerPageMs?: number | undefined;
}): Promise<TResult> {
    if (params.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }

    if (params.outputPath !== null) {
        inspectOutputIdentityNonBlocking(params.outputPath);
    }

    const stagedOutputPath = params.outputPath === null ? null : (params.stagedOutputPath ?? createStagedSiblingPath(params.outputPath));
    // S4: Create the staged output file exclusively in the parent BEFORE starting the worker so
    // EEXIST fails immediately without ever unlinking a pre-existing file at stagedOutputPath.
    let createdStagedFile = false;
    let stagedIdentity: {dev: bigint; ino: bigint; canon: string | null} | null = null;
    if (stagedOutputPath !== null) {
        stagedIdentity = createStagingFileExclusively(stagedOutputPath);
        createdStagedFile = true;
    }

    const cancelBuffer = new SharedArrayBuffer(4);
    const cancelFlag = new Int32Array(cancelBuffer);

    return new Promise<TResult>((resolvePromise, rejectPromise) => {
        type TWorkerOutcome = {kind: 'staged'; result: TResult} | {kind: 'error'; error: Error};

        let settled = false;
        let abortRequested = false;
        let workerExited = false;
        let outcome: TWorkerOutcome | null = null;
        let terminatingPromise: Promise<number> | null = null;
        const exitProof = Promise.withResolvers<boolean>();

        let worker: Worker;
        try {
            worker = new Worker(WORKER_STAGED_HOST_SCRIPT, {
                eval: true,
                workerData: {
                    wasmModule: params.wasmModule,
                    responseKind: params.responseKind,
                    outputPath: params.outputPath,
                    stagedOutputPath,
                    stagedIdentity,
                    sourcePaths: params.sourcePaths,
                    maxOpenInputFds: params.maxOpenInputFds,
                    preflightMaxInputBytes: params.preflightMaxInputBytes,
                    requestPayload: params.requestPayload,
                    allocAbiVersion: WASM_REQUEST_ALLOCATION_ABI_VERSION,
                    hostAbiVersion: PDF_IMAGE_COMBINE_HOST_ABI_VERSION,
                    cancelBuffer,
                    debugDelayPerPageMs: params.debugDelayPerPageMs ?? 0,
                },
            });
        } catch (error) {
            if (createdStagedFile && stagedOutputPath) {
                unlinkOwnedStagedFileSync(stagedOutputPath, stagedIdentity);
            }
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
            exitProof.resolve(true);
            if (settled) {
                return;
            }
            settled = true;
            cleanupListener();

            // Single terminal decision AFTER confirmed worker exit (K1 + S4):
            if (abortRequested || params.signal?.aborted) {
                if (createdStagedFile && stagedOutputPath) {
                    unlinkOwnedStagedFileSync(stagedOutputPath, stagedIdentity);
                }
                rejectPromise(createAbortError('PDF image combine was cancelled'));
                return;
            }

            if (outcome?.kind === 'staged') {
                if (stagedOutputPath && params.outputPath) {
                    try {
                        publishStagedOutputSync(stagedOutputPath, params.outputPath);
                    } catch (error) {
                        if (createdStagedFile) {
                            unlinkOwnedStagedFileSync(stagedOutputPath, stagedIdentity);
                        }
                        rejectPromise(
                            error instanceof PdfImageCombineHostNativeError
                                ? error
                                : new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'publishing staged output')),
                        );
                        return;
                    }
                }
                resolvePromise(outcome.result);
                return;
            }

            if (createdStagedFile && stagedOutputPath) {
                unlinkOwnedStagedFileSync(stagedOutputPath, stagedIdentity);
            }
            if (outcome?.kind === 'error') {
                rejectPromise(outcome.error);
                return;
            }
            rejectPromise(
                new PdfImageCombineHostNativeError(
                    'native-failure',
                    `PDF image combine host worker exited unexpectedly with code ${exitCode}`,
                ),
            );
        };

        worker.on('message', (message: unknown) => {
            if (settled || !message || typeof message !== 'object') {
                return;
            }
            const record = message as Record<string, unknown>;
            if (record.type === 'progress') {
                if (params.onProgress) {
                    try {
                        params.onProgress(record.progress as TPdfImageCombineProgress);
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
            if (record.type === 'staged') {
                outcome ??= {kind: 'staged', result: record.result as TResult};
                terminateWorkerOnce();
                return;
            }
            if (record.type === 'error') {
                const envelope = record.envelope as INativeErrorEnvelope;
                const cancelled = record.cancelled === true;
                const err = new PdfImageCombineHostNativeError(envelope.code, envelope.message, cancelled);
                if (cancelled) {
                    err.name = 'AbortError';
                }
                outcome ??= {kind: 'error', error: err};
                terminateWorkerOnce();
            }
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
    createWorker?: ((script: string, options: WorkerOptions) => Worker) | undefined;
}): Promise<IHostCombineResult> {
    const startedAtMs = Date.now();
    const {wasmModule, plan, sourceMetas, outputPath, stagedOutputPath, workerCount} = params;
    const totalSpecs = plan.pageSpecCount;
    const op = plan.requestPayload.operation;
    const spawnWorker = params.createWorker ?? ((script: string, workerOptions: WorkerOptions) => new Worker(script, workerOptions));

    if (params.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }

    inspectOutputIdentityNonBlocking(outputPath);

    let stagedFd: number | null = null;
    let stagedIdentity: {dev: bigint; ino: bigint; canon: string | null} | null = null;
    let createdStagedFile = false;
    let published = false;
    let coordinatorMemory: WebAssembly.Memory | null = null;
    let coordinatorLastError = '';
    let coordinatorHighWaterBytes = 0;
    let workerPeakMemoryBytes = 0;

    const recordCoordinatorMem = () => {
        if (coordinatorMemory && coordinatorMemory.buffer.byteLength > coordinatorHighWaterBytes) {
            coordinatorHighWaterBytes = coordinatorMemory.buffer.byteLength;
        }
    };

    try {
        try {
            stagedFd = openSync(stagedOutputPath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR, 0o600);
            createdStagedFile = true;
        } catch (error) {
            const errnoCode = (error as NodeJS.ErrnoException | null)?.code;
            throw new PdfImageCombineHostNativeError(
                'io',
                formatWriteErrnoMessage(error, 'creating staged PDF output'),
                false,
                typeof errnoCode === 'string' ? errnoCode : undefined,
            );
        }
        const stagedStat = fstatSync(stagedFd, {bigint: true});
        stagedIdentity = {
            dev: stagedStat.dev,
            ino: stagedStat.ino,
            canon: canonicalPathBestEffort(stagedOutputPath),
        };

        const coordinatorInstance = new WebAssembly.Instance(wasmModule, {
            evb_host: {
                evb_host_input_open() {
                    coordinatorLastError = 'Coordinator does not open input files directly';
                    return HOST_ERR_INVALID_REQUEST;
                },
                evb_host_input_len() {
                    return -1;
                },
                evb_host_input_read() {
                    return HOST_ERR_INVALID_REQUEST;
                },
                evb_host_input_close() {
                    return 0;
                },
                evb_host_sink_write(offset: number, pointer: number, len: number): number {
                    recordCoordinatorMem();
                    if (stagedFd === null || !coordinatorMemory) {
                        return HOST_ERR_INVALID_REQUEST;
                    }
                    if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                        coordinatorLastError = `Invalid host sink write range: offset=${offset}, len=${len}`;
                        return HOST_ERR_TOO_LARGE;
                    }
                    if (len === 0) {
                        return 0;
                    }
                    try {
                        const view = getCheckedWasmMemoryView(coordinatorMemory, pointer, len, 'evb_host_sink_write');
                        writeExactSync(stagedFd, view, offset);
                        return 0;
                    } catch (error) {
                        coordinatorLastError = formatWriteErrnoMessage(error, 'writing staged PDF output');
                        return HOST_ERR_IO;
                    }
                },
                evb_host_sink_zero_fill(offset: number, len: number): number {
                    recordCoordinatorMem();
                    if (stagedFd === null) {
                        return HOST_ERR_INVALID_REQUEST;
                    }
                    const targetLen = offset + len;
                    if (
                        !Number.isSafeInteger(offset) ||
                        !Number.isSafeInteger(len) ||
                        offset < 0 ||
                        len < 0 ||
                        !Number.isSafeInteger(targetLen) ||
                        targetLen > MAX_SAFE_OFFSET
                    ) {
                        coordinatorLastError = 'Host sink sparse zero-fill exceeds safe 64-bit integer range';
                        return HOST_ERR_TOO_LARGE;
                    }
                    if (len === 0) {
                        return 0;
                    }
                    try {
                        try {
                            ftruncateSync(stagedFd, targetLen);
                        } catch {
                            writeExactSync(stagedFd, new Uint8Array(1), targetLen - 1);
                        }
                        return 0;
                    } catch (error) {
                        coordinatorLastError = formatWriteErrnoMessage(error, 'extending staged PDF output');
                        return HOST_ERR_IO;
                    }
                },
                evb_host_progress() {
                    return 0;
                },
                evb_host_last_error(pointer: number, maxLen: number): number {
                    if (!coordinatorMemory || !coordinatorLastError || maxLen <= 0) {
                        return 0;
                    }
                    const encoded = textEncoder.encode(coordinatorLastError);
                    const slice = encoded.byteLength > maxLen ? encoded.subarray(0, maxLen) : encoded;
                    const view = getCheckedWasmMemoryView(coordinatorMemory, pointer, slice.byteLength, 'evb_host_last_error');
                    view.set(slice);
                    return slice.byteLength;
                },
            },
        });
        const coordinator = readHostExports(coordinatorInstance.exports);
        coordinatorMemory = coordinator.memory;
        recordCoordinatorMem();

        const invokeCoordinatorBytes = (requestBytes: Uint8Array): Uint8Array => {
            coordinatorLastError = '';
            if (requestBytes.byteLength === 0 || requestBytes.byteLength > MAX_REQUEST_BYTES) {
                throw new PdfImageCombineHostNativeError('too-large', 'Coordinator host WASM request exceeds admission ceiling');
            }
            const pointer = coordinator.alloc(requestBytes.byteLength);
            if (pointer === 0) {
                throw new PdfImageCombineHostNativeError('too-large', 'Coordinator host WASM could not allocate request memory');
            }
            try {
                getCheckedWasmMemoryView(coordinator.memory, pointer, requestBytes.byteLength, 'coordinator request').set(requestBytes);
                const rc = coordinator.buildPdfHost(pointer, requestBytes.byteLength);
                recordCoordinatorMem();
                if (rc !== 0) {
                    const envelope = readErrorEnvelope(coordinator, rc);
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

        const invokeCoordinatorJson = (payload: unknown): Uint8Array => invokeCoordinatorBytes(textEncoder.encode(JSON.stringify(payload)));

        // Begin streaming PDF session on coordinator.
        invokeCoordinatorJson({
            operation: {
                kind: 'pdf-session-begin',
                totalSpecs,
                maxPages: op.maxPages,
                maxOutputBytes: op.maxOutputBytes,
                allowLargeOutput: op.allowLargeOutput,
                ...(op.provenanceStampHex === undefined ? {} : {provenanceStampHex: op.provenanceStampHex}),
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
        const callerExclusiveCapBytes = op.maxExclusivePageBytes;
        const effectiveMaxExclusivePageBytes = callerExclusiveCapBytes ?? Number.POSITIVE_INFINITY;
        const ordinaryDispatchCapBytes =
            callerExclusiveCapBytes === undefined
                ? ordinaryPerPageCapBytes
                : Math.max(1, Math.min(ordinaryPerPageCapBytes, callerExclusiveCapBytes));
        const prepareCommon = {
            ...(op.defaultDpi === undefined ? {} : {defaultDpi: op.defaultDpi}),
            maxPixels: op.maxPixels,
            maxBilevelPixels: op.maxBilevelPixels,
            maxInputBytes: op.maxInputBytes,
            maxTiffFrames: op.maxTiffFrames,
            maxOpenInputFds: perWorkerOpenFds,
            maxInFlightBytes: ordinaryDispatchCapBytes,
            ...(callerExclusiveCapBytes === undefined ? {} : {maxExclusivePageBytes: callerExclusiveCapBytes}),
        };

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
            });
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
                    const elapsedMs = Math.max(0, Date.now() - startedAtMs);
                    const percent = Math.min(100, Math.max(0, (nextEmitSeq / totalSpecs) * 100));
                    params.onProgress({
                        processed: nextEmitSeq,
                        total: totalSpecs,
                        percent,
                        elapsedMs,
                        estimatedRemainingMs:
                            nextEmitSeq > 0 && nextEmitSeq < totalSpecs
                                ? Math.round((elapsedMs / nextEmitSeq) * (totalSpecs - nextEmitSeq))
                                : nextEmitSeq >= totalSpecs
                                  ? 0
                                  : null,
                    });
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
            for (let workerIndex = 0; workerIndex < workerCount; workerIndex += 1) {
                const worker = spawnWorker(WORKER_PREPARE_PAGE_SCRIPT, {
                    eval: true,
                    workerData: {
                        wasmModule,
                        outputPath,
                        stagedIdentity,
                        sourcePaths: plan.sourcePaths,
                        maxOpenInputFds: perWorkerOpenFds,
                        preflightMaxInputBytes: plan.preflightMaxInputBytes,
                        prepareCommon,
                        allocAbiVersion: WASM_REQUEST_ALLOCATION_ABI_VERSION,
                        hostAbiVersion: PDF_IMAGE_COMBINE_HOST_ABI_VERSION,
                        cancelBuffer,
                        debugDelayPerPageMs: params.debugDelayPerPageMs ?? 0,
                    },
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
                    const record = message as Record<string, unknown>;
                    if (record.type === 'prepared') {
                        const seq = record.seq as number;
                        const payload = record.payload as Uint8Array;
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
                        const envelope = record.envelope as INativeErrorEnvelope;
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
        const wireResponse = JSON.parse(textDecoder.decode(finishRaw)) as IHostBuildPdfWireResponse;

        if (params.signal?.aborted) {
            throw createAbortError('PDF image combine was cancelled');
        }

        try {
            fsyncSync(stagedFd);
        } catch (error) {
            throw new PdfImageCombineHostNativeError('io', formatWriteErrnoMessage(error, 'flushing staged PDF output'));
        }
        const finalStagedStat = fstatSync(stagedFd);
        closeSync(stagedFd);
        stagedFd = null;

        publishStagedOutputSync(stagedOutputPath, outputPath);
        published = true;

        return {
            outputPath,
            pageCount: wireResponse.pageCount,
            processedSpecs: wireResponse.processedSpecs,
            bytesWritten: wireResponse.bytesWritten,
            logicalOutputBytes: finalStagedStat.size,
            allocatedOutputDiskBytes: finalStagedStat.blocks * 512,
            peakOpenFds: Math.max(wireResponse.peakOpenFds, aggregatePeakOpenFds),
            peakInFlightBytes: Math.max(wireResponse.peakInFlightBytes, aggregatePeakInFlightBytes),
            exclusiveAdmissions: Math.max(wireResponse.exclusiveAdmissions, aggregateExclusiveAdmissions),
            wasmLinearMemoryHighWaterBytes: Math.max(coordinatorHighWaterBytes, workerPeakMemoryBytes),
            wasmLinearMemoryEndBytes: coordinator.memory.buffer.byteLength,
            elapsedMs: Math.max(0, Date.now() - startedAtMs),
            workerCount,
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
            unlinkOwnedStagedFileSync(stagedOutputPath, stagedIdentity);
        }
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

    const {module: wasmModule} = await getCachedPdfImageCombineHostWasmModule(options.wasmPath);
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

    return runSingleStagedHostWorker<IHostCombineResult>({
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
    return runSingleStagedHostWorker<IHostCombineResult>({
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
    return runSingleStagedHostWorker<IHostConvertImageResult>({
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
    return runSingleStagedHostWorker<IHostNetpbmProbeResult>({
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
