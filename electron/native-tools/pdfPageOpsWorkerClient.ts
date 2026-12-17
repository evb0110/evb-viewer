import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import { lstat, open, rm, truncate, unlink } from 'node:fs/promises';
import { userInfo } from 'node:os';
import { join } from 'node:path';
import * as v from 'valibot';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    getDesktopPageOpsSessionAffinity,
    PDF_CATALOG_MAX_JSON_BYTES,
    PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES,
    RENDER_PDF_PAGE_TILE_PPM_INSTRUCTIONS_SCHEMA,
    type IDesktopPageOpsReplyMap,
    type TDesktopPageOpsKind,
    type TDesktopPageOpsReply,
    type TDesktopPageOpsRequest,
} from '@contracts/desktopPdfPageOps';
import { PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS } from '@contracts/nativePdfTextBoxAppearance';
import { PDF_OCR_TEXT_VISIBILITY_REPORT_MAX_BYTES, PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA } from '@contracts/pdfOcrTextVisibility';
import { PDF_PAGE_DISPLAY_LIST_SCHEMA } from '@contracts/pdfPageDisplayList';
import {
    PDF_PAGE_IMAGE_MAX_PIXELS,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    resolvePdfPageImageEffectiveDimensions,
    type TPdfPageImageRequest,
} from '@contracts/pdfPageImage';
import {
    PDF_VIEWER_DATA_MAX_JSON_BYTES,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_QUERY_SCHEMA,
    type TPdfViewerQuery,
} from '@contracts/pdfViewerData';
import { readWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import { NATIVE_ERROR_CODES } from '@contracts/nativeErrors';
import { isErrnoException } from '@contracts/runtimeGuards';
import {
    assertPdfViewerDataMatchesQuery,
    createTempSiblingPath,
    getCloneStagingDirPath,
    getDesktopPageOpsWriteTarget,
    PdfPageOpsNativeError,
    resolvePdfTileWasmPath,
    type IDesktopPageOpsAppendExtents,
    type IDesktopPageOpsHostOptions,
} from '@node-runtime/pdfPageOpsHost';
import { readExtentWitness, sameExtentWitness, type IExtentSegment } from '@node-runtime/pdfAppendExtents';
import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { registerCommandCancelHandler } from '@electron/native-tools/commandCancellationScope';
import type { IJobResourceVector } from '@electron/resources/jobBroker';
import {
    createDesktopWasmWorkerPool,
    DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
    getDesktopWasmAbortReason,
    openDesktopWasmLane,
    runWasmJob,
    type IDesktopWasmExchange,
    type IDesktopWasmLane,
    type IDesktopWasmRunOptions,
    type IDesktopWasmTask,
} from '@electron/native-tools/desktopWasmWorkerPool';
import { createAbortError } from '@electron/utils/abort';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { isBoundedDesktopEnginePlainData, isDesktopEngineHostError } from '@electron/utils/desktopEngineHostProtocol';
import { getErrorMessage } from '@electron/utils/error';
import { attachUnprovenTerminationMarker, getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { createWorkerTaskErrorFrame, runResultWorkerTask, WorkerTaskError } from '@electron/utils/workerTask';
import type { WasmJob } from '@wasm-runtime/wasmJobTelemetry';

const MIB = 1024 * 1024;
const PAGE_OPS_RASTER_BASE_RESIDENT_BYTES = 64 * MIB;
// Measured 8,000 x 6,000 grayscale scan at 72 DPI: 324 MiB Wasm linear memory, 394 MiB RSS peak (~8.5 B/px).
// Split into output staging (6 B/px) and decoded source image (3 B/px) so
// downscaling a high-DPI scan/MRC stencil onto a smaller analysis grid accounts
// for source pixels accurately while keeping output==source identical at 9 B/px.
const PAGE_OPS_OP47_OUTPUT_BYTES_PER_PIXEL = 6;
const PAGE_OPS_OP47_SOURCE_BYTES_PER_PIXEL = 3;
const PAGE_OPS_OP47_FALLBACK_MAX_PIXELS = 48_000_000;
const PAGE_OPS_OP47_MAX_BOUND_PIXELS = 1_000_000_000;
const PAGE_OPS_OP48_BYTES_PER_PIXEL = 9;
const PAGE_OPS_OP48_DEFAULT_MAX_PIXELS = 160_000_000;
const PAGE_OPS_OP48_DEFAULT_MAX_MEMORY_BYTES = 512 * MIB;
const PAGE_OPS_OP48_HARD_MAX_MEMORY_BYTES = 1024 * MIB;
// Base WASM decode buffer (~4 B/px) plus main-process RGBA8 readback (4 B/px).
const PAGE_OPS_DECODE_PAGE_IMAGE_BYTES_PER_PIXEL = 8;
const PAGE_OPS_TILE_PPM_MAX_TILE_PIXELS = 4_000_000;
// Matches DEFAULT_NATIVE_COMMAND_TIMEOUT_MS in runNativeCommand.ts (15 minutes).
const DEFAULT_PAGE_OPS_TIMEOUT_MS = 15 * 60 * 1_000;
const MAX_PASSWORD_CARRIER_BYTES = 64 * 1024;
const PAGE_OPS_INLINE_REQUEST_MAX_BYTES = 64 * 1024;
const PAGE_OPS_MAX_REQUEST_JSON_BYTES = 64 * 1024 * 1024;
const BOUNDED_JSON_CHUNK_MAX_CHARS = 256 * 1024;
const DISPLAY_LIST_JSON_MAX_CHARS = PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES * 2;
const VIEWER_DATA_JSON_MAX_CHARS = PDF_VIEWER_DATA_MAX_JSON_BYTES * 2;
const OCR_TEXT_VISIBILITY_JSON_MAX_CHARS = PDF_OCR_TEXT_VISIBILITY_REPORT_MAX_BYTES * 2;
const CATALOG_JSON_MAX_CHARS = PDF_CATALOG_MAX_JSON_BYTES * 2;
// Callers read and validate the catalog's own parts; the transport admits a plain object.
const PDF_CATALOG_RESPONSE_SCHEMA = v.record(v.string(), v.unknown());
const PDF_PAGE_DISPLAY_LIST_RESPONSE_SCHEMA = v.nullable(PDF_PAGE_DISPLAY_LIST_SCHEMA);
const MANAGED_SCRATCH_MARKER_FILE = '.evb-managed-scratch.json';

function readFsConstants(): typeof fs.constants {
    const constants = (fs as { constants?: typeof fs.constants }).constants;
    if (!constants) {
        throw new Error('node:fs constants are unavailable');
    }
    return constants;
}

function getNoFollowFlag(constants: typeof fs.constants): number {
    return typeof constants.O_NOFOLLOW === 'number' ? constants.O_NOFOLLOW : 0;
}

export const PAGE_OPS_WASM_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: 128 * MIB,
    nativeProcesses: 0,
    ioWeight: 1,
};

interface IAbortedWriteRollback {
    stagedOutputPath?: string;
    stagedOutputPaths?: readonly [string, string, string];
    deferredCommit?: {
        stagedPath: string;
        finalPath: string;
    };
    inPlaceTarget?: {
        path: string;
        originalLen: number;
    };
    privateTaskDir?: string;
    passwordFilePath?: string;
    requestJsonPath?: string;
    requestJsonByteLength?: number;
    textBoxAppearanceOutputPath?: string;
    pageImageOutputPath?: string;
}

interface IPageOpsWorkerHostWireOptions extends IDesktopPageOpsHostOptions {
    passwordFilePath?: string;
    passwordByteLength?: number;
    passwordEmpty?: boolean;
    textBoxAppearanceOutputPath?: string;
    pageImageOutputPath?: string;
}

type TWorkerReply = TDesktopPageOpsReply & { telemetry?: unknown; appendExtent?: unknown; appendReplayReady?: boolean };

function getViewerCacheAffinityKey(request: TDesktopPageOpsRequest): string | undefined {
    if (request.kind === 'readViewerData' || request.kind === 'readPageDisplayList' || request.kind === 'decodePageImage') {
        return `viewer:${request.inputPath}`;
    }
    return undefined;
}

const MAX_LANE_AFFINITY_KEYS = 8;

function recordLaneAffinity(lane: IDesktopWasmLane, key: string) {
    lane.affinityKeys.delete(key);
    if (lane.affinityKeys.size >= MAX_LANE_AFFINITY_KEYS) {
        const oldest = lane.affinityKeys.values().next().value;
        if (oldest !== undefined) {
            lane.affinityKeys.delete(oldest);
        }
    }
    lane.affinityKeys.add(key);
}

function getWorkerSessionKeys(request: TDesktopPageOpsRequest): {
    sessionKey: string | undefined;
    closeSessionKey: string | undefined;
} {
    const affinity = getDesktopPageOpsSessionAffinity(request);
    if (affinity === null || !Number.isSafeInteger(affinity.sessionId) || affinity.sessionId <= 0) {
        return { sessionKey: undefined, closeSessionKey: undefined };
    }
    const key = `${affinity.namespace}:${String(affinity.sessionId)}`;
    return affinity.closes ? { sessionKey: undefined, closeSessionKey: key } : { sessionKey: key, closeSessionKey: undefined };
}

function createPrivatePageOpsTaskDir(): string {
    const rootDir = getAppTempDir();
    const taskDir = fs.mkdtempSync(join(rootDir, 'pdf-page-ops-'));
    try {
        if (process.platform === 'win32') {
            const username = userInfo().username || process.env.USERNAME || '';
            if (username.trim().length === 0) {
                throw new PdfPageOpsNativeError('io', 'Cannot enforce user-only ACL on private PageOps scratch directory');
            }
            execFileSync('icacls', [taskDir, '/inheritance:r', '/grant:r', `${username}:(OI)(CI)F`, '/Q'], {
                windowsHide: true,
                stdio: 'ignore',
            });
        } else {
            fs.chmodSync(taskDir, 0o700);
            const st = fs.lstatSync(taskDir);
            if (!st.isDirectory() || st.isSymbolicLink() || (st.mode & 0o077) !== 0) {
                throw new PdfPageOpsNativeError('io', 'Failed to enforce restrictive permissions on private PageOps scratch directory');
            }
        }
        const fsConstants = readFsConstants();
        const markerPath = join(taskDir, MANAGED_SCRATCH_MARKER_FILE);
        const markerFd = fs.openSync(
            markerPath,
            fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | getNoFollowFlag(fsConstants),
            0o600,
        );
        try {
            const marker = `${JSON.stringify({ pid: process.pid, startTime: null, prefix: 'pdf-page-ops-' })}\n`;
            fs.writeSync(markerFd, marker, undefined, 'utf8');
        } finally {
            fs.closeSync(markerFd);
        }
        return taskDir;
    } catch (error) {
        void rm(taskDir, { recursive: true, force: true }).catch(() => undefined);
        throw error;
    }
}

function writePrivatePasswordCarrier(
    taskDir: string,
    passwordSnapshot: Uint8Array,
): { passwordFilePath: string; passwordByteLength: number } {
    if (passwordSnapshot.byteLength <= 0 || passwordSnapshot.byteLength > MAX_PASSWORD_CARRIER_BYTES) {
        passwordSnapshot.fill(0);
        throw new PdfPageOpsNativeError('invalid-request', 'Decrypt password length exceeds safe carrier limits');
    }
    const fsConstants = readFsConstants();
    const passwordFilePath = join(taskDir, `pw-${randomUUID()}.bin`);
    let fd: number | null = null;
    try {
        fd = fs.openSync(
            passwordFilePath,
            fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | getNoFollowFlag(fsConstants),
            0o600,
        );
        let offset = 0;
        while (offset < passwordSnapshot.byteLength) {
            const written = fs.writeSync(fd, passwordSnapshot, offset, passwordSnapshot.byteLength - offset);
            if (written <= 0) {
                throw new PdfPageOpsNativeError('io', 'Short write while preparing private decrypt password carrier');
            }
            offset += written;
        }
        fs.closeSync(fd);
        fd = null;
        if (process.platform !== 'win32') {
            const st = fs.lstatSync(passwordFilePath);
            if (!st.isFile() || st.isSymbolicLink() || (st.mode & 0o077) !== 0) {
                throw new PdfPageOpsNativeError('io', 'Failed to enforce 0o600 permissions on private decrypt password carrier');
            }
        }
        return { passwordFilePath, passwordByteLength: passwordSnapshot.byteLength };
    } catch (error) {
        if (fd !== null) {
            try {
                fs.closeSync(fd);
            } catch {
                // Best-effort close on unwind.
            }
        }
        try {
            fs.unlinkSync(passwordFilePath);
        } catch {
            // Best-effort removal on failure.
        }
        throw error;
    } finally {
        passwordSnapshot.fill(0);
    }
}

function maybeSerializeSpilledPageOpsRequest(request: TDesktopPageOpsRequest): Buffer | null {
    if (request.kind === 'decrypt') {
        return null;
    }
    const serialized = JSON.stringify(request);
    const byteLength = Buffer.byteLength(serialized, 'utf8');
    if (byteLength <= PAGE_OPS_INLINE_REQUEST_MAX_BYTES && isBoundedDesktopEnginePlainData(request)) {
        return null;
    }
    if (byteLength > PAGE_OPS_MAX_REQUEST_JSON_BYTES) {
        throw new PdfPageOpsNativeError(
            'too-large',
            `evb-pdf-page-ops request JSON (${byteLength} bytes) exceeds the ${PAGE_OPS_MAX_REQUEST_JSON_BYTES}-byte limit`,
        );
    }
    return Buffer.from(serialized, 'utf8');
}

function writePrivateRequestJsonCarrier(
    taskDir: string,
    serializedBytes: Buffer,
): { requestJsonPath: string; requestJsonByteLength: number } {
    const fsConstants = readFsConstants();
    const requestJsonPath = join(taskDir, `req-${randomUUID()}.json`);
    let fd: number | null = null;
    try {
        fd = fs.openSync(
            requestJsonPath,
            fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | getNoFollowFlag(fsConstants),
            0o600,
        );
        let offset = 0;
        while (offset < serializedBytes.byteLength) {
            const written = fs.writeSync(fd, serializedBytes, offset, serializedBytes.byteLength - offset);
            if (written <= 0) {
                throw new PdfPageOpsNativeError('io', 'Short write while staging private PageOps request payload');
            }
            offset += written;
        }
        fs.closeSync(fd);
        fd = null;
        if (process.platform !== 'win32') {
            const st = fs.lstatSync(requestJsonPath);
            if (!st.isFile() || st.isSymbolicLink() || (st.mode & 0o077) !== 0) {
                throw new PdfPageOpsNativeError('io', 'Failed to enforce 0o600 permissions on private PageOps request payload');
            }
        }
        return { requestJsonPath, requestJsonByteLength: serializedBytes.byteLength };
    } catch (error) {
        if (fd !== null) {
            try {
                fs.closeSync(fd);
            } catch {
                // Best-effort close on unwind.
            }
        }
        try {
            fs.unlinkSync(requestJsonPath);
        } catch {
            // Best-effort removal on failure.
        }
        throw error;
    }
}

async function readStagedTextBoxAppearanceResult(
    rawData: unknown,
    expectedPath: string,
): Promise<IDesktopPageOpsReplyMap['textBoxAppearance']> {
    if (typeof rawData !== 'object' || rawData === null) {
        throw new PdfPageOpsNativeError('native-failure', 'evb-pdf-page-ops worker returned an invalid textBoxAppearance reply');
    }
    const candidate = rawData as {
        pdfBytesPath?: unknown;
        pdfBytesLength?: unknown;
        metadata?: unknown;
    };
    if (
        candidate.pdfBytesPath !== expectedPath ||
        typeof candidate.pdfBytesLength !== 'number' ||
        !Number.isSafeInteger(candidate.pdfBytesLength) ||
        candidate.pdfBytesLength <= 0 ||
        candidate.pdfBytesLength > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes ||
        typeof candidate.metadata !== 'object' ||
        candidate.metadata === null
    ) {
        throw new PdfPageOpsNativeError('native-failure', 'evb-pdf-page-ops worker returned an out-of-bounds textBoxAppearance receipt');
    }
    const fsConstants = readFsConstants();
    const handle = await open(expectedPath, fsConstants.O_RDONLY | getNoFollowFlag(fsConstants));
    try {
        const st = await handle.stat();
        if (!st.isFile() || st.size !== candidate.pdfBytesLength || st.size > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes) {
            throw new PdfPageOpsNativeError('io', 'Staged textBoxAppearance PDF size did not match worker receipt');
        }
        const pdfBytes = new Uint8Array(st.size);
        let offset = 0;
        while (offset < pdfBytes.byteLength) {
            const { bytesRead } = await handle.read(pdfBytes, offset, pdfBytes.byteLength - offset, offset);
            if (bytesRead <= 0) {
                throw new PdfPageOpsNativeError('io', 'Short read while reading staged textBoxAppearance PDF');
            }
            offset += bytesRead;
        }
        return {
            pdfBytes,
            metadata: candidate.metadata as IDesktopPageOpsReplyMap['textBoxAppearance']['metadata'],
        };
    } finally {
        await handle.close();
    }
}

function decodeInMemoryPageImageResult(rawData: unknown, request: TPdfPageImageRequest): IDesktopPageOpsReplyMap['decodePageImage'] {
    if (typeof rawData !== 'object' || rawData === null || Array.isArray(rawData)) {
        throw new PdfPageOpsNativeError('native-failure', 'evb-pdf-page-ops worker returned an invalid decodePageImage reply');
    }
    const candidate = rawData as { pixels?: unknown };
    const { width: effectiveWidth, height: effectiveHeight } = resolvePdfPageImageEffectiveDimensions(request);
    const expectedByteLength = effectiveWidth * effectiveHeight * 4;
    if (!Number.isSafeInteger(expectedByteLength) || expectedByteLength < 4 || expectedByteLength > PDF_PAGE_IMAGE_MAX_PIXELS * 4) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops decodePageImage request dimensions are out of bounds');
    }
    if (candidate.pixels === null) {
        if (!('resource' in request)) {
            throw new PdfPageOpsNativeError('native-failure', 'evb-pdf-page-ops worker returned unsupported for a page tile request');
        }
        return { pixels: null };
    }
    if (!(candidate.pixels instanceof Uint8Array) || candidate.pixels.byteLength !== expectedByteLength) {
        throw new PdfPageOpsNativeError('native-failure', 'evb-pdf-page-ops worker returned an out-of-bounds decodePageImage pixel buffer');
    }
    return { pixels: candidate.pixels };
}

interface IBoundedJsonChunkDecodeOptions<TSchema extends v.GenericSchema> {
    readonly requestKind: TDesktopPageOpsKind;
    readonly field: string;
    readonly label: string;
    readonly maxChars: number;
    readonly schema: TSchema;
}

function decodeBoundedJsonChunks<TSchema extends v.GenericSchema>(
    rawData: unknown,
    options: IBoundedJsonChunkDecodeOptions<TSchema>,
): v.InferOutput<TSchema> {
    const { requestKind, field, label, maxChars, schema } = options;
    const maxChunks = Math.ceil(maxChars / BOUNDED_JSON_CHUNK_MAX_CHARS);
    if (typeof rawData !== 'object' || rawData === null || Array.isArray(rawData)) {
        throw new PdfPageOpsNativeError('native-failure', `evb-pdf-page-ops worker returned an invalid ${requestKind} reply`);
    }
    const chunks = Object.hasOwn(rawData, field) ? (rawData as Record<string, unknown>)[field] : undefined;
    if (!Array.isArray(chunks) || chunks.length === 0) {
        throw new PdfPageOpsNativeError('native-failure', `evb-pdf-page-ops worker returned an invalid ${requestKind} reply`);
    }
    if (chunks.length > maxChunks) {
        throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops ${label} reply exceeded ${maxChunks} chunks`);
    }
    let totalLength = 0;
    for (const chunk of chunks) {
        if (typeof chunk !== 'string' || chunk.length === 0) {
            throw new PdfPageOpsNativeError('native-failure', `evb-pdf-page-ops worker returned a malformed ${requestKind} chunk`);
        }
        if (chunk.length > BOUNDED_JSON_CHUNK_MAX_CHARS) {
            throw new PdfPageOpsNativeError(
                'too-large',
                `evb-pdf-page-ops ${label} chunk exceeded ${BOUNDED_JSON_CHUNK_MAX_CHARS} characters`,
            );
        }
        totalLength += chunk.length;
        if (totalLength > maxChars) {
            throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops ${label} reply exceeded ${maxChars} characters`);
        }
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(chunks.length === 1 ? chunks[0]! : chunks.join('')) as unknown;
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `evb-pdf-page-ops ${label} JSON could not be decoded: ${getErrorMessage(error)}`,
        );
    }
    const validated = v.safeParse(schema, parsed, { abortEarly: true });
    if (!validated.success) {
        throw new PdfPageOpsNativeError('invalid-request', `evb-pdf-page-ops ${label} JSON failed schema validation`);
    }
    return validated.output;
}

function decodeDisplayListJsonChunks(rawData: unknown): IDesktopPageOpsReplyMap['readPageDisplayList'] {
    return {
        commands: decodeBoundedJsonChunks(rawData, {
            requestKind: 'readPageDisplayList',
            field: 'displayListJsonChunks',
            label: 'read-page-display-list',
            maxChars: DISPLAY_LIST_JSON_MAX_CHARS,
            schema: PDF_PAGE_DISPLAY_LIST_RESPONSE_SCHEMA,
        }),
    };
}

function decodeViewerDataJsonChunks(rawData: unknown, query: TPdfViewerQuery): IDesktopPageOpsReplyMap['readViewerData'] {
    const validated = decodeBoundedJsonChunks(rawData, {
        requestKind: 'readViewerData',
        field: 'viewerDataJsonChunks',
        label: 'read-viewer-data',
        maxChars: VIEWER_DATA_JSON_MAX_CHARS,
        schema: PDF_VIEWER_DATA_SCHEMA,
    });
    return assertPdfViewerDataMatchesQuery(query, validated);
}

export interface IRunDesktopPageOpsWasmOptions extends IDesktopWasmRunOptions {
    /** Largest guest JSON or report accepted before decoding; over it the request fails `too-large`. */
    maxResponseBytes?: number;
    /** Desktop Optimize's private append-extent pilot, for `replacePageImages` and `recompressImages` only. */
    appendExtents?: IDesktopPageOpsAppendExtentsOption;
}

/** The pilot request plus where the accepted tail goes, before the reply resolves. */
export interface IDesktopPageOpsAppendExtentsOption extends IDesktopPageOpsAppendExtents {
    onSealed: (segment: IExtentSegment) => void;
}

/** The tail a worker sealed must be the staged file this owner chose, with the identity the worker reported. */
function bindSealedAppendExtent(reply: unknown, stagedOutputPath: string | undefined): IExtentSegment {
    const segment = reply as Partial<IExtentSegment> | null;
    if (stagedOutputPath === undefined || segment?.path !== stagedOutputPath || typeof segment.witness !== 'object') {
        throw new PdfPageOpsNativeError('io', 'evb-pdf-page-ops returned an append extent this request did not stage');
    }
    const witness = readExtentWitness(stagedOutputPath);
    if (segment.witness === null || !sameExtentWitness(witness, segment.witness)) {
        throw new PdfPageOpsNativeError('io', `Append extent changed after the worker sealed it: ${stagedOutputPath}`);
    }
    return { path: stagedOutputPath, witness };
}

/** A typed PageOps runner: `runDesktopPageOpsWasm`, or a test or E2E stand-in with the same contract. */
export type TRunDesktopPageOps = <K extends TDesktopPageOpsKind>(
    wasmPath: string,
    request: TDesktopPageOpsRequest<K>,
    options?: IRunDesktopPageOpsWasmOptions,
) => Promise<IDesktopPageOpsReplyMap[K]>;

function readPositiveFiniteNumber(value: unknown): number | undefined {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : undefined;
}

function withResidentBytes(estimatedResidentBytes: number): Readonly<IJobResourceVector> {
    return {
        ...PAGE_OPS_WASM_RESOURCES,
        estimatedResidentBytes: Math.max(PAGE_OPS_WASM_RESOURCES.estimatedResidentBytes, Math.ceil(estimatedResidentBytes)),
    };
}

function resolveDecodedMrcResources(bounds: { maxPixels?: number; maxMemoryBytes?: number } | undefined) {
    const boundedPixels = Math.min(
        readPositiveFiniteNumber(bounds?.maxPixels) ?? PAGE_OPS_OP48_DEFAULT_MAX_PIXELS,
        PAGE_OPS_OP48_DEFAULT_MAX_PIXELS,
    );
    const boundedMemory = Math.min(
        readPositiveFiniteNumber(bounds?.maxMemoryBytes) ?? PAGE_OPS_OP48_DEFAULT_MAX_MEMORY_BYTES,
        PAGE_OPS_OP48_HARD_MAX_MEMORY_BYTES,
    );
    return withResidentBytes(PAGE_OPS_RASTER_BASE_RESIDENT_BYTES + Math.min(boundedMemory, boundedPixels * PAGE_OPS_OP48_BYTES_PER_PIXEL));
}

/** The resources a request leases: raster renders and decoded MRC extraction are sized by their pixel and memory bounds. */
export function resolvePageOpsWasmResources(request: TDesktopPageOpsRequest): Readonly<IJobResourceVector> {
    switch (request.kind) {
        case 'renderScanCleanupRaster': {
            const requestedMaxPixels = readPositiveFiniteNumber(request.instructions.maxPixels) ?? PAGE_OPS_OP47_FALLBACK_MAX_PIXELS;
            const boundedOutputPixels = Math.min(requestedMaxPixels, PAGE_OPS_OP47_MAX_BOUND_PIXELS);
            const requestedSourcePixels = readPositiveFiniteNumber(request.instructions.maxSourceImagePixels);
            const boundedSourcePixels =
                requestedSourcePixels === undefined
                    ? boundedOutputPixels
                    : Math.max(boundedOutputPixels, Math.min(requestedSourcePixels, PAGE_OPS_OP47_MAX_BOUND_PIXELS));
            return withResidentBytes(
                PAGE_OPS_RASTER_BASE_RESIDENT_BYTES +
                    boundedOutputPixels * PAGE_OPS_OP47_OUTPUT_BYTES_PER_PIXEL +
                    boundedSourcePixels * PAGE_OPS_OP47_SOURCE_BYTES_PER_PIXEL,
            );
        }
        case 'extractMrcDecoded':
            // Single-layer foreground copy streams unaltered JP2 bytes without pixel decode.
            return request.instructions.layer === 'foreground' ? PAGE_OPS_WASM_RESOURCES : resolveDecodedMrcResources(request.instructions);
        case 'extractMrcDecodedTuple':
            return resolveDecodedMrcResources(request.instructions);
        case 'decodePageImage': {
            const width = readPositiveFiniteNumber(request.request?.width);
            const height = readPositiveFiniteNumber(request.request?.height);
            const targetWidth =
                request.request && 'resource' in request.request ? readPositiveFiniteNumber(request.request.targetWidth) : undefined;
            const targetHeight =
                request.request && 'resource' in request.request ? readPositiveFiniteNumber(request.request.targetHeight) : undefined;
            const effectiveWidth = width !== undefined && targetWidth !== undefined ? Math.min(targetWidth, width) : width;
            const effectiveHeight = height !== undefined && targetHeight !== undefined ? Math.min(targetHeight, height) : height;
            const boundedPixels =
                effectiveWidth !== undefined && effectiveHeight !== undefined
                    ? Math.min(effectiveWidth * effectiveHeight, PDF_PAGE_IMAGE_MAX_PIXELS)
                    : PDF_PAGE_IMAGE_MAX_PIXELS;
            return withResidentBytes(PAGE_OPS_RASTER_BASE_RESIDENT_BYTES + boundedPixels * PAGE_OPS_DECODE_PAGE_IMAGE_BYTES_PER_PIXEL);
        }
        case 'renderPdfPageTilePpm': {
            const width = readPositiveFiniteNumber(request.instructions?.widthPx);
            const height = readPositiveFiniteNumber(request.instructions?.heightPx);
            const boundedTilePixels =
                width !== undefined && height !== undefined
                    ? Math.min(width * height, PAGE_OPS_TILE_PPM_MAX_TILE_PIXELS)
                    : PAGE_OPS_TILE_PPM_MAX_TILE_PIXELS;
            return withResidentBytes(PAGE_OPS_RASTER_BASE_RESIDENT_BYTES + boundedTilePixels * PAGE_OPS_DECODE_PAGE_IMAGE_BYTES_PER_PIXEL);
        }
        default:
            return PAGE_OPS_WASM_RESOURCES;
    }
}

function isPixelSizedRequest(request: TDesktopPageOpsRequest) {
    return (
        request.kind === 'renderScanCleanupRaster' ||
        request.kind === 'renderPdfPageTilePpm' ||
        request.kind === 'extractMrcDecoded' ||
        request.kind === 'extractMrcDecodedTuple' ||
        request.kind === 'decodePageImage'
    );
}

function decodeWorkerError(reply: Extract<TWorkerReply, { ok: false }>) {
    const message = typeof reply.error === 'string' && reply.error.length > 0 ? reply.error : 'evb-pdf-page-ops worker failed';
    if (typeof reply.nativeErrorCode === 'string' && (NATIVE_ERROR_CODES as readonly string[]).includes(reply.nativeErrorCode)) {
        return new PdfPageOpsNativeError(reply.nativeErrorCode, message);
    }
    return new Error(message);
}

function prepareAbortedWriteRollback(request: TDesktopPageOpsRequest): IAbortedWriteRollback {
    if (request.kind === 'renderPdfPageTilePpm') {
        const stagedOutputPath = createTempSiblingPath(request.outputPath);
        return {
            stagedOutputPath,
            deferredCommit: {
                stagedPath: stagedOutputPath,
                finalPath: request.outputPath,
            },
        };
    }
    const target = getDesktopPageOpsWriteTarget(request);
    if (!target) {
        return {};
    }
    if (target.kind === 'in-place') {
        try {
            const st = fs.statSync(target.path);
            if (st.isFile()) {
                return {
                    inPlaceTarget: {
                        path: target.path,
                        originalLen: st.size,
                    },
                };
            }
        } catch {
            // File may not exist or be unreadable; worker will fail cleanly.
        }
        return {};
    }
    if (target.kind === 'staged-tuple') {
        const [bg, fg, mask] = target.outputPaths;
        return { stagedOutputPaths: [createTempSiblingPath(bg), createTempSiblingPath(fg), createTempSiblingPath(mask)] };
    }
    const stagedOutputPath = createTempSiblingPath(target.outputPath);
    return target.deferCommit
        ? {
              stagedOutputPath,
              deferredCommit: {
                  stagedPath: stagedOutputPath,
                  finalPath: target.outputPath,
              },
          }
        : { stagedOutputPath };
}

/** The request the worker runs: a deferred commit keeps the staged file so this owner renames it last. */
function toWorkerRequest(task: IPageOpsTask, rollback: IAbortedWriteRollback): TDesktopPageOpsRequest {
    if (
        rollback.deferredCommit !== undefined &&
        (task.request.kind === 'renderScanCleanupRaster' || task.request.kind === 'extractMrcDecoded')
    ) {
        return { ...task.request, keepPartials: true };
    }
    return task.request;
}

function toHostOptions(
    task: Pick<IPageOpsTask, 'wasmPath' | 'request' | 'maxResponseBytes' | 'appendExtents' | 'passwordEmpty'>,
    rollback: IAbortedWriteRollback,
): IPageOpsWorkerHostWireOptions {
    const tileWasmPath =
        task.request.kind === 'renderPdfPageTilePpm'
            ? (resolvePdfTileWasmPath({ pageOpsWasmPath: task.wasmPath }) ?? undefined)
            : undefined;
    return {
        ...(rollback.stagedOutputPath === undefined ? {} : { stagedOutputPath: rollback.stagedOutputPath }),
        ...(rollback.stagedOutputPaths === undefined ? {} : { stagedOutputPaths: rollback.stagedOutputPaths }),
        ...(task.maxResponseBytes === undefined ? {} : { maxResponseBytes: task.maxResponseBytes }),
        ...(task.appendExtents === undefined ? {} : { appendExtents: toAppendExtentsHost(task.appendExtents) }),
        ...(task.passwordEmpty ? { passwordEmpty: true } : {}),
        ...(rollback.textBoxAppearanceOutputPath === undefined
            ? {}
            : { textBoxAppearanceOutputPath: rollback.textBoxAppearanceOutputPath }),
        ...(rollback.pageImageOutputPath === undefined ? {} : { pageImageOutputPath: rollback.pageImageOutputPath }),
        ...(tileWasmPath === undefined ? {} : { tileWasmPath }),
    };
}

function toAppendExtentsHost({ onSealed: _onSealed, ...host }: IDesktopPageOpsAppendExtentsOption): IDesktopPageOpsAppendExtents {
    return host;
}

/** A deferred commit kept the staged file; the reply names it as a partial the caller never asked for. */
function withoutDeferredPartial(data: unknown, rollback: IAbortedWriteRollback): unknown {
    if (rollback.deferredCommit === undefined || typeof data !== 'object' || data === null || !('partialPath' in data)) {
        return data;
    }
    const { partialPath: _partialPath, ...rest } = data as { partialPath?: string };
    return rest;
}

async function commitDeferredStagedOutput(rollback: IAbortedWriteRollback, assertCurrent: () => void) {
    const commit = rollback.deferredCommit;
    if (!commit) {
        return;
    }
    assertCurrent();
    try {
        await lstat(commit.stagedPath);
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            assertCurrent();
            return;
        }
        await cleanupStagedPartials(rollback);
        throw error;
    }
    try {
        const destStat = await lstat(commit.finalPath);
        if (destStat.isSymbolicLink()) {
            await cleanupStagedPartials(rollback);
            throw new PdfPageOpsNativeError('invalid-request', `Refusing to write through symbolic link: ${commit.finalPath}`);
        }
    } catch (error) {
        if (!isErrnoException(error) || error.code !== 'ENOENT') {
            await cleanupStagedPartials(rollback);
            throw error;
        }
    }
    const retryable = new Set(['EPERM', 'EBUSY', 'EACCES']);
    for (let attempt = 0; attempt < 5; attempt += 1) {
        assertCurrent();
        try {
            fs.renameSync(commit.stagedPath, commit.finalPath);
            return;
        } catch (error) {
            const code = isErrnoException(error) ? error.code : undefined;
            if (typeof code !== 'string' || !retryable.has(code) || attempt === 4) {
                await cleanupStagedPartials(rollback);
                throw error;
            }
            await new Promise((resolve) => setTimeout(resolve, 25 * (attempt + 1)));
        }
    }
}

function hasPrivateTaskScratch(rollback: IAbortedWriteRollback): boolean {
    return (
        rollback.passwordFilePath !== undefined ||
        rollback.requestJsonPath !== undefined ||
        rollback.textBoxAppearanceOutputPath !== undefined ||
        rollback.pageImageOutputPath !== undefined ||
        rollback.privateTaskDir !== undefined
    );
}

async function cleanupPrivateTaskScratch(rollback: IAbortedWriteRollback) {
    if (rollback.passwordFilePath) {
        const passwordPath = rollback.passwordFilePath;
        delete rollback.passwordFilePath;
        try {
            await unlink(passwordPath);
        } catch {
            // Worker normally unlinks the carrier immediately after reading it.
        }
    }
    if (rollback.requestJsonPath) {
        const requestPath = rollback.requestJsonPath;
        delete rollback.requestJsonPath;
        delete rollback.requestJsonByteLength;
        try {
            await unlink(requestPath);
        } catch {
            // File may not have been created or already removed.
        }
    }
    if (rollback.textBoxAppearanceOutputPath) {
        const appearancePath = rollback.textBoxAppearanceOutputPath;
        delete rollback.textBoxAppearanceOutputPath;
        try {
            await unlink(appearancePath);
        } catch {
            // File may not have been created or already removed.
        }
    }
    if (rollback.pageImageOutputPath) {
        const pageImagePath = rollback.pageImageOutputPath;
        delete rollback.pageImageOutputPath;
        try {
            await unlink(pageImagePath);
        } catch {
            // File may not have been created or already removed.
        }
    }
    if (rollback.privateTaskDir) {
        const taskDir = rollback.privateTaskDir;
        delete rollback.privateTaskDir;
        try {
            await rm(taskDir, { recursive: true, force: true });
        } catch {
            // Best-effort removal; stale managed scratch sweep handles crash leftovers.
        }
    }
}

async function cleanupStagedPartials(rollback: IAbortedWriteRollback) {
    if (rollback.stagedOutputPath) {
        try {
            await unlink(rollback.stagedOutputPath);
        } catch {
            // Staging file may not have been created or already renamed.
        }
        try {
            await rm(getCloneStagingDirPath(rollback.stagedOutputPath), { recursive: true, force: true });
        } catch {
            // Clone staging directory may not have been created or already removed.
        }
    }
    if (rollback.stagedOutputPaths) {
        for (const stagedPath of rollback.stagedOutputPaths) {
            try {
                await unlink(stagedPath);
            } catch {
                // Staging file may not have been created or already renamed.
            }
        }
    }
    await cleanupPrivateTaskScratch(rollback);
}

async function rollbackAbortedWrite(rollback: IAbortedWriteRollback) {
    if (rollback.inPlaceTarget) {
        try {
            await truncate(rollback.inPlaceTarget.path, rollback.inPlaceTarget.originalLen);
        } catch {
            // Best-effort rollback of interrupted in-place append.
        }
    }
    await cleanupStagedPartials(rollback);
}

interface IPageOpsTask extends IDesktopWasmTask<unknown> {
    /** Structured snapshot of the caller's request, without any raw password bytes. */
    request: TDesktopPageOpsRequest;
    /** Private client-owned copy of nonempty decrypt password bytes, zeroed immediately on write or settlement. */
    passwordSnapshot: Uint8Array | undefined;
    /** Distinguishes an explicit empty password (`new Uint8Array(0)`) from an absent password (`undefined`). */
    passwordEmpty: boolean;
    sessionKey: string | undefined;
    closeSessionKey: string | undefined;
    affinityKey: string | undefined;
    maxResponseBytes: number | undefined;
    appendExtents: IDesktopPageOpsAppendExtentsOption | undefined;
}

// A hint for idle lanes only. The runner still checks the file witness and
// every slice option before reusing a prepared page.
const lastTileByLane = new WeakMap<IDesktopWasmLane, { inputPath: string; pageNumber: number }>();

function openPageOpsExchange(lane: IDesktopWasmLane, task: IPageOpsTask): IDesktopWasmExchange<unknown> {
    if (task.sessionKey !== undefined) {
        lane.sessions.add(task.sessionKey);
    }
    if (task.affinityKey !== undefined) {
        recordLaneAffinity(lane, task.affinityKey);
    }
    const rollback = prepareAbortedWriteRollback(task.request);
    if (task.request.kind === 'textBoxAppearance') {
        const privateTaskDir = createPrivatePageOpsTaskDir();
        rollback.privateTaskDir = privateTaskDir;
        rollback.textBoxAppearanceOutputPath = join(privateTaskDir, `appearance-${randomUUID()}.pdf`);
    }
    let host = toHostOptions(task, rollback);
    return {
        post(id) {
            const workerRequest = toWorkerRequest(task, rollback);
            let wireHost = host;
            if (task.passwordSnapshot !== undefined) {
                const privateTaskDir = rollback.privateTaskDir ?? createPrivatePageOpsTaskDir();
                rollback.privateTaskDir = privateTaskDir;
                const { passwordFilePath, passwordByteLength } = writePrivatePasswordCarrier(privateTaskDir, task.passwordSnapshot);
                task.passwordSnapshot = undefined;
                rollback.passwordFilePath = passwordFilePath;
                wireHost = { ...host, passwordFilePath, passwordByteLength };
            }
            if (rollback.requestJsonPath !== undefined) {
                lane.worker.postMessage(
                    {
                        id,
                        kind: workerRequest.kind,
                        requestJsonPath: rollback.requestJsonPath,
                        requestJsonByteLength: rollback.requestJsonByteLength,
                        host: wireHost,
                    },
                    { requestId: id },
                );
                return;
            }
            const spilledBytes = maybeSerializeSpilledPageOpsRequest(workerRequest);
            if (spilledBytes !== null) {
                const privateTaskDir = rollback.privateTaskDir ?? createPrivatePageOpsTaskDir();
                rollback.privateTaskDir = privateTaskDir;
                const { requestJsonPath, requestJsonByteLength } = writePrivateRequestJsonCarrier(privateTaskDir, spilledBytes);
                rollback.requestJsonPath = requestJsonPath;
                rollback.requestJsonByteLength = requestJsonByteLength;
                lane.worker.postMessage(
                    {
                        id,
                        kind: workerRequest.kind,
                        requestJsonPath,
                        requestJsonByteLength,
                        host: wireHost,
                    },
                    { requestId: id },
                );
                return;
            }
            lane.worker.postMessage({ id, request: workerRequest, host: wireHost }, { requestId: id });
        },
        rollback: () => rollbackAbortedWrite(rollback),
        discard: () => cleanupStagedPartials(rollback),
        onReply(reply: TWorkerReply, dispatch) {
            const { job } = task;
            if (reply.kind !== task.request.kind) {
                void dispatch.fail(new Error(`evb-pdf-page-ops worker answered ${String(reply.kind)} for ${task.request.kind}`), true);
                return;
            }
            const memory = readWasmLinearMemorySample(reply, 'page-ops');
            const overBudget =
                memory !== null &&
                (task.accountMemory?.(
                    lane,
                    Math.max(
                        DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
                        memory.retainedLinearBytes,
                        reply.retireWorker ? memory.peakLinearBytes : 0,
                    ),
                ) ??
                    false);
            const limit = reply.retirementLimitBytes;
            const shouldRetire =
                overBudget ||
                reply.retireWorker === true ||
                memory === null ||
                typeof limit !== 'number' ||
                !Number.isSafeInteger(limit) ||
                limit <= 0 ||
                memory.retainedLinearBytes > limit;
            job.merge(reply.telemetry);
            if (reply.ok) {
                if (task.closeSessionKey !== undefined) {
                    lane.sessions.delete(task.closeSessionKey);
                }
                const expectedAppearancePath = rollback.textBoxAppearanceOutputPath;
                const rawReplyData = withoutDeferredPartial(reply.data, rollback);
                const { appendExtent } = reply;
                dispatch.commit(shouldRetire, async () => {
                    try {
                        if (task.request.kind !== 'textBoxAppearance' && hasPrivateTaskScratch(rollback)) {
                            await cleanupPrivateTaskScratch(rollback);
                        }
                        await commitDeferredStagedOutput(rollback, dispatch.assertCurrent);
                        // A sealed tail is accepted only while the request is still current, and handed over before the reply resolves.
                        if (appendExtent !== undefined) {
                            dispatch.assertCurrent();
                            if (task.appendExtents === undefined) {
                                throw new PdfPageOpsNativeError(
                                    'io',
                                    'evb-pdf-page-ops returned an append extent this request did not ask for',
                                );
                            }
                            task.appendExtents.onSealed(bindSealedAppendExtent(appendExtent, rollback.stagedOutputPath));
                        }
                        if (task.request.kind === 'textBoxAppearance' && expectedAppearancePath !== undefined) {
                            dispatch.assertCurrent();
                            return await readStagedTextBoxAppearanceResult(rawReplyData, expectedAppearancePath);
                        }
                        if (task.request.kind === 'decodePageImage') {
                            dispatch.assertCurrent();
                            const { inputPath, request } = task.request;
                            const pixels = decodeInMemoryPageImageResult(rawReplyData, request);
                            if ('matrix' in request) {
                                lastTileByLane.set(lane, { inputPath, pageNumber: request.pageNumber });
                            }
                            return pixels;
                        }
                        if (task.request.kind === 'readPageDisplayList') {
                            dispatch.assertCurrent();
                            return decodeDisplayListJsonChunks(rawReplyData);
                        }
                        if (task.request.kind === 'readViewerData') {
                            dispatch.assertCurrent();
                            return decodeViewerDataJsonChunks(rawReplyData, task.request.query);
                        }
                        if (task.request.kind === 'readCatalog' || task.request.kind === 'readCatalogWithMutations') {
                            dispatch.assertCurrent();
                            return decodeBoundedJsonChunks(rawReplyData, {
                                requestKind: task.request.kind,
                                field: 'catalogJsonChunks',
                                label: 'read-catalog',
                                maxChars: CATALOG_JSON_MAX_CHARS,
                                schema: PDF_CATALOG_RESPONSE_SCHEMA,
                            });
                        }
                        if (task.request.kind === 'ocrTextVisibility') {
                            dispatch.assertCurrent();
                            return decodeBoundedJsonChunks(rawReplyData, {
                                requestKind: 'ocrTextVisibility',
                                field: 'reportJsonChunks',
                                label: 'ocr-text-visibility',
                                maxChars: OCR_TEXT_VISIBILITY_JSON_MAX_CHARS,
                                schema: PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA,
                            });
                        }
                        return rawReplyData;
                    } finally {
                        if (hasPrivateTaskScratch(rollback)) {
                            await cleanupPrivateTaskScratch(rollback);
                        }
                    }
                });
            } else if (reply.appendReplayReady === true && host.appendExtents?.allowTail && !shouldRetire && !job.didTrap) {
                try {
                    dispatch.assertCurrent();
                    host = { ...host, appendExtents: { ...host.appendExtents, allowTail: false } };
                    dispatch.repost();
                } catch (error) {
                    void dispatch.fail(error, true);
                }
            } else {
                job.markFailure(job.didTrap ? 'trap' : 'native-error');
                const rollbackPrivateScratchOnly =
                    hasPrivateTaskScratch(rollback) &&
                    rollback.inPlaceTarget === undefined &&
                    rollback.stagedOutputPath === undefined &&
                    rollback.stagedOutputPaths === undefined;
                void dispatch.fail(decodeWorkerError(reply), shouldRetire, rollbackPrivateScratchOnly).then((terminated) => {
                    if (terminated && !rollbackPrivateScratchOnly && hasPrivateTaskScratch(rollback)) {
                        return cleanupPrivateTaskScratch(rollback);
                    }
                    return undefined;
                });
            }
        },
    };
}

const pageOpsWorkerPool = createDesktopWasmWorkerPool<IPageOpsTask, unknown>({
    family: 'page-ops',
    kind: 'pdf-page-ops',
    label: 'evb-pdf-page-ops',
    workerName: 'evb-pdf-page-ops worker',
    shutdownMessage: 'PDF page-ops worker pool shut down',
    // A close pinned to a busy session holder must not block other requests.
    order: 'scan',
    targetGoneResult: { closed: true },
    resources: (task) => resolvePageOpsWasmResources(task.request),
    assertHeldLease(task, lease) {
        const required = resolvePageOpsWasmResources(task.request).estimatedResidentBytes;
        if (isPixelSizedRequest(task.request) && lease.resources.estimatedResidentBytes < required) {
            throw new RangeError(
                `Enclosing JobBroker lease resident budget (${lease.resources.estimatedResidentBytes} bytes) is insufficient for ${task.request.kind} (requires ${required} bytes)`,
            );
        }
    },
    preferLane(task, lanes) {
        const key = task.sessionKey ?? task.closeSessionKey;
        if (key !== undefined) {
            return lanes.find((lane) => lane.sessions.has(key));
        }
        const { affinityKey } = task;
        const warmDocument = affinityKey === undefined ? undefined : lanes.find((lane) => lane.affinityKeys.has(affinityKey));
        // A small metadata job can retire a drawing worker if its heap
        // exceeds the enclosing job's budget. Use an idle spare instead.
        const spare = warmDocument && !lastTileByLane.has(warmDocument) ? warmDocument : lanes.find((lane) => !lastTileByLane.has(lane));
        if (task.request.kind !== 'decodePageImage' || !('matrix' in task.request.request)) {
            return warmDocument ?? spare;
        }
        const { inputPath, request } = task.request;
        // A document read may have visited the worker holding another
        // drawing. Keep both preparations when a spare is available.
        return (
            lanes.find((lane) => {
                const last = lastTileByLane.get(lane);
                return last?.inputPath === inputPath && last.pageNumber === request.pageNumber;
            }) ??
            spare ??
            warmDocument
        );
    },
    isLaneBound: (task) => task.sessionKey !== undefined || task.closeSessionKey !== undefined,
    sessionKey: (task) => task.sessionKey,
    startDescriptor: (task) => ({
        kind: 'pdf-page-ops',
        wasm: {
            role: 'page-ops',
            filePath: task.wasmPath,
        },
        workerData: {
            kind: 'page-ops',
            wasmPath: task.wasmPath,
        },
    }),
    open: openPageOpsExchange,
});

function runPageOpsJob(
    wasmPath: string,
    request: TDesktopPageOpsRequest,
    options: IRunDesktopPageOpsWasmOptions,
    job: WasmJob,
): Promise<unknown> {
    // Copy nonempty password bytes into a task-owned snapshot so the caller's buffer stays untouched
    // and main zeroes its snapshot as soon as it writes the private file carrier or settles.
    const rawPasswordBytes = request.kind === 'decrypt' ? request.passwordBytes : undefined;
    const passwordEmpty = rawPasswordBytes !== undefined && rawPasswordBytes.byteLength === 0;
    const passwordSnapshot =
        rawPasswordBytes !== undefined && rawPasswordBytes.byteLength > 0 ? new Uint8Array(rawPasswordBytes) : undefined;
    let requestSnapshot: TDesktopPageOpsRequest;
    try {
        requestSnapshot = structuredClone(
            request.kind === 'decrypt' ? { kind: request.kind, inputPath: request.inputPath, outputPath: request.outputPath } : request,
        );
    } catch (error) {
        passwordSnapshot?.fill(0);
        return Promise.reject(error);
    }
    if (requestSnapshot.kind === 'decodePageImage') {
        const parsed = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, requestSnapshot.request, { abortEarly: true });
        if (!parsed.success) {
            return Promise.reject(new PdfPageOpsNativeError('invalid-request', 'Invalid decode-page-image request'));
        }
        requestSnapshot = { kind: 'decodePageImage', inputPath: requestSnapshot.inputPath, request: parsed.output };
    } else if (requestSnapshot.kind === 'readViewerData') {
        const parsed = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, requestSnapshot.query, { abortEarly: true });
        if (!parsed.success) {
            return Promise.reject(new PdfPageOpsNativeError('invalid-request', 'Invalid read-viewer-data query'));
        }
        requestSnapshot = { kind: 'readViewerData', inputPath: requestSnapshot.inputPath, query: parsed.output };
    } else if (requestSnapshot.kind === 'renderPdfPageTilePpm') {
        const parsed = v.safeParse(RENDER_PDF_PAGE_TILE_PPM_INSTRUCTIONS_SCHEMA, requestSnapshot.instructions, { abortEarly: true });
        if (!parsed.success) {
            return Promise.reject(new PdfPageOpsNativeError('invalid-request', 'Invalid render-pdf-page-tile-ppm instructions'));
        }
        requestSnapshot = {
            kind: 'renderPdfPageTilePpm',
            inputPath: requestSnapshot.inputPath,
            outputPath: requestSnapshot.outputPath,
            instructions: parsed.output,
        };
    }
    let appendExtents: IDesktopPageOpsAppendExtentsOption | undefined;
    if (options.appendExtents !== undefined) {
        if (request.kind !== 'replacePageImages' && request.kind !== 'recompressImages') {
            passwordSnapshot?.fill(0);
            return Promise.reject(new PdfPageOpsNativeError('invalid-request', `${request.kind} cannot write append extents`));
        }
        appendExtents = { ...structuredClone(toAppendExtentsHost(options.appendExtents)), onSealed: options.appendExtents.onSealed };
    }
    const { sessionKey, closeSessionKey } = getWorkerSessionKeys(requestSnapshot);
    const affinityKey = getViewerCacheAffinityKey(requestSnapshot);
    const startedAt = Date.now();
    const createTask = (targetLane?: IDesktopWasmLane): IPageOpsTask => ({
        ...pageOpsWorkerPool.createTaskLease(wasmPath, options, job, startedAt),
        ...(targetLane === undefined ? {} : { targetLane }),
        request: requestSnapshot,
        passwordSnapshot,
        passwordEmpty,
        sessionKey,
        closeSessionKey,
        affinityKey,
        maxResponseBytes: options.maxResponseBytes,
        appendExtents,
    });
    if (closeSessionKey === undefined) {
        const task = createTask();
        return pageOpsWorkerPool.run(task).finally(() => {
            task.passwordSnapshot?.fill(0);
            task.passwordSnapshot = undefined;
        });
    }
    pageOpsWorkerPool.clearDeadSession(closeSessionKey);
    const broker = pageOpsWorkerPool.resolveLaneBroker(options.brokerRun);
    const holders = [...pageOpsWorkerPool.lanes].filter(
        (lane) => lane.memory.broker === broker && !lane.closed && lane.wasmPath === wasmPath && lane.sessions.has(closeSessionKey),
    );
    return holders.length === 0 ? Promise.resolve({ closed: true }) : closeSessionHolders(holders, closeSessionKey, options, createTask);
}

/**
 * Closes holders one at a time so every holder settles, and reports its exit
 * proof, even after an earlier one fails. Stops advancing on abort, group
 * cancellation or the shared deadline.
 */
async function closeSessionHolders(
    holders: readonly IDesktopWasmLane[],
    closeSessionKey: string,
    options: IRunDesktopPageOpsWasmOptions,
    createTask: (targetLane: IDesktopWasmLane) => IPageOpsTask,
): Promise<unknown> {
    let failure: { error: unknown } | undefined;
    let groupCanceled = false;
    const unregister =
        options.cancelGroup === undefined
            ? undefined
            : registerCommandCancelHandler(options.cancelGroup, () => {
                  groupCanceled = true;
                  return Promise.resolve(true);
              });
    try {
        for (const holder of holders) {
            if (holder.closed || !pageOpsWorkerPool.lanes.has(holder) || !holder.sessions.has(closeSessionKey)) {
                continue;
            }
            if (options.signal?.aborted || groupCanceled) {
                failure ??= {
                    error: options.signal?.aborted ? getDesktopWasmAbortReason(options.signal) : createAbortError('Operation canceled'),
                };
                break;
            }
            const task = createTask(holder);
            try {
                await pageOpsWorkerPool.run(task);
            } catch (error) {
                if (failure === undefined) {
                    failure = { error };
                } else {
                    const unproven = getUnprovenNativeTerminationDetail(error);
                    if (unproven !== undefined) {
                        failure.error = attachUnprovenTerminationMarker(failure.error, unproven);
                    }
                }
                if (task.timedOut) {
                    for (const remainingHolder of holders) {
                        if (!remainingHolder.closed && remainingHolder.sessions.has(closeSessionKey)) {
                            pageOpsWorkerPool.abandonSession(remainingHolder, closeSessionKey);
                        }
                    }
                    break;
                }
            }
        }
    } finally {
        unregister?.();
    }
    if (failure !== undefined) {
        throw failure.error;
    }
    return { closed: true };
}

/**
 * Runs one typed Desktop PageOps request on a pooled hosted utility lane and
 * resolves its decoded result after every check and the deferred commit.
 */
export function runDesktopPageOpsWasm<K extends TDesktopPageOpsKind>(
    wasmPath: string,
    request: TDesktopPageOpsRequest<K>,
    options: IRunDesktopPageOpsWasmOptions = {},
): Promise<IDesktopPageOpsReplyMap[K]> {
    return runWasmJob('page-ops', (job) => runPageOpsJob(wasmPath, request as TDesktopPageOpsRequest, options, job)) as Promise<
        IDesktopPageOpsReplyMap[K]
    >;
}

/**
 * Runs the Scan Cleanup raster witnesses against the PageOps artifact at
 * `wasmPath` inside a one-shot `'page-ops'` hosted utility lane. `identity`
 * pins the bytes the caller selected; a replaced file rejects instead of
 * probing other bytes. Resolves `false` when a witness fails and rejects on
 * transport or I/O failures.
 */
export async function probeDesktopPageOpsRasterCapabilities(wasmPath: string, identity: string): Promise<boolean> {
    const workerPath = WORKER_BUNDLES_BY_ID['pdf-page-ops'].fileName;
    return runResultWorkerTask<boolean>({
        workerPath,
        endpoint: () =>
            openDesktopWasmLane('page-ops', {
                kind: 'pdf-page-ops',
                wasm: {
                    role: 'page-ops',
                    filePath: wasmPath,
                    expectedFileIdentity: identity,
                    cache: false,
                },
                workerData: {
                    kind: 'page-ops-raster-capability',
                },
            }),
        timeoutMs: DEFAULT_PAGE_OPS_TIMEOUT_MS,
        invalidPayloadMessage: 'evb-pdf-page-ops worker returned an invalid raster capability payload',
        invalidResultMessage: 'evb-pdf-page-ops worker returned an invalid raster capability result',
        createWorkerError: (error) => {
            if (isWasmIntegrityError(error)) {
                return error;
            }
            if (isDesktopEngineHostError(error)) {
                return new WorkerTaskError(createWorkerTaskErrorFrame(error), { cause: error });
            }
            return new Error(`evb-pdf-page-ops worker failed to start: ${getErrorMessage(error)}`, { cause: error });
        },
        createWorkerExitError: (code) => new Error(`evb-pdf-page-ops worker exited unexpectedly with code ${code}`),
        decodeResult: (data) => (typeof data === 'boolean' ? data : null),
    });
}

export function shutdownPdfPageOpsWorkers(): Promise<void> {
    return pageOpsWorkerPool.shutdown();
}
