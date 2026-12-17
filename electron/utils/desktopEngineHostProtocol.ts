import * as v from 'valibot';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@contracts/nativeErrors';
import { PDF_PAGE_IMAGE_MAX_PIXELS } from '@contracts/pdfPageImage';
import type { TWorkerBundleId } from '@electron-worker-bundles/electronWorkerBundles.js';
import type { TDesktopWasmRole } from '@node-runtime/verifiedWasmLoader';

/**
 * Closed table mapping each generic desktop utility-process family to its
 * Chromium/Electron `serviceName`. OCR stays on its own host and service name.
 */
export const DESKTOP_ENGINE_HOST_SERVICE_NAMES = Object.freeze({
    'scan-cleanup': 'EVB Scan Cleanup engine',
    djvu: 'EVB DjVu engine',
    search: 'EVB Search engine',
    'page-ops': 'EVB PageOps engine',
    qpdf: 'EVB QPDF engine',
    'pdf-combine': 'EVB PDF Combine engine',
    'image-encode': 'EVB Image Encode engine',
} as const);

export type TDesktopEngineFamily = keyof typeof DESKTOP_ENGINE_HOST_SERVICE_NAMES;
export type TDesktopEngineServiceName = (typeof DESKTOP_ENGINE_HOST_SERVICE_NAMES)[TDesktopEngineFamily];

const DESKTOP_ENGINE_FAMILIES: readonly TDesktopEngineFamily[] = Object.freeze(
    Object.keys(DESKTOP_ENGINE_HOST_SERVICE_NAMES) as TDesktopEngineFamily[],
);

export const DESKTOP_ENGINE_HOST_SERVICE_NAME_LIST: readonly TDesktopEngineServiceName[] = Object.freeze(
    Object.values(DESKTOP_ENGINE_HOST_SERVICE_NAMES),
);

const DESKTOP_ENGINE_FAMILY_SET: ReadonlySet<string> = new Set(DESKTOP_ENGINE_FAMILIES);

export function isDesktopEngineFamily(value: unknown): value is TDesktopEngineFamily {
    return typeof value === 'string' && DESKTOP_ENGINE_FAMILY_SET.has(value);
}

/**
 * Closed mapping from each lane kind to its owning utility-process family.
 */
const DESKTOP_ENGINE_LANE_FAMILY = Object.freeze({
    'scan-cleanup-serial': 'scan-cleanup',
    'scan-cleanup-threaded': 'scan-cleanup',
    djvu: 'djvu',
    'pdf-search': 'search',
    'pdf-text': 'page-ops',
    'pdf-page-ops': 'page-ops',
    'pdf-qpdf': 'qpdf',
    'pdf-combine': 'pdf-combine',
    'image-encode': 'image-encode',
} as const satisfies Record<string, TDesktopEngineFamily>);

export type TDesktopEngineLaneKind = keyof typeof DESKTOP_ENGINE_LANE_FAMILY;

export type TDesktopEngineSingleWorkerLaneKind = 'djvu' | 'pdf-search' | 'pdf-text' | 'pdf-page-ops' | 'pdf-qpdf';
export type TDesktopEngineGroupLaneKind = 'scan-cleanup-serial' | 'scan-cleanup-threaded' | 'pdf-combine' | 'image-encode';

export function isDesktopEngineLaneKindForFamily(family: TDesktopEngineFamily, kind: TDesktopEngineLaneKind): boolean {
    return DESKTOP_ENGINE_LANE_FAMILY[kind] === family;
}

const DESKTOP_ENGINE_MAX_ID = Number.MAX_SAFE_INTEGER;
const DESKTOP_ENGINE_MAX_PATH_LENGTH = 4_096;
const DESKTOP_ENGINE_MAX_IDENTITY_LENGTH = 512;
const DESKTOP_ENGINE_MAX_REASON_LENGTH = 4_096;
const DESKTOP_ENGINE_MAX_ERROR_NAME_LENGTH = 128;
const DESKTOP_ENGINE_MAX_ERROR_CODE_LENGTH = 128;
const DESKTOP_ENGINE_MAX_ERROR_MESSAGE_LENGTH = 64 * 1024;
const DESKTOP_ENGINE_MAX_ERROR_STACK_LENGTH = 16 * 1024;
const DESKTOP_ENGINE_MAX_STRING_LENGTH = 256 * 1024;
const DESKTOP_ENGINE_MAX_NESTING_DEPTH = 32;
const DESKTOP_ENGINE_MAX_PLAIN_DATA_NODES = 20_000;
const DESKTOP_ENGINE_MAX_NUMERIC_ARRAY_LENGTH = 120_000;
const DESKTOP_ENGINE_MAX_TOTAL_NUMERIC_ELEMENTS = 240_000;
const DESKTOP_ENGINE_MAX_RESOURCE_LIMIT_MB = 65_536;
const DESKTOP_ENGINE_MAX_PAGE_IMAGE_BYTES = PDF_PAGE_IMAGE_MAX_PIXELS * 4;

const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/u;

const DESKTOP_WASM_ROLES = [
    'page-ops',
    'pdf-tile',
    'qpdf',
    'search',
    'djvu',
    'ocr',
    'ocr-threads',
    'scan-cleanup',
    'scan-cleanup-threads',
    'raster-io',
    'pdf-image-combine-host',
] as const satisfies readonly TDesktopWasmRole[];

const DESKTOP_ENGINE_LANE_KINDS = Object.keys(DESKTOP_ENGINE_LANE_FAMILY) as [TDesktopEngineLaneKind, ...TDesktopEngineLaneKind[]];

/**
 * Validates that a payload crossing the utility-process IPC boundary contains
 * only bounded plain data (no modules, shared memory, typed arrays, ArrayBuffers,
 * functions, symbols, file descriptors, or signals).
 */
export function isBoundedDesktopEnginePlainData(value: unknown): boolean {
    let remainingNodes = DESKTOP_ENGINE_MAX_PLAIN_DATA_NODES;
    let remainingNumericElements = DESKTOP_ENGINE_MAX_TOTAL_NUMERIC_ELEMENTS;
    const ancestors = new Set<object>();

    function isFlatFiniteNumberArray(items: readonly unknown[]): boolean {
        if (items.length === 0 || items.length > DESKTOP_ENGINE_MAX_NUMERIC_ARRAY_LENGTH) {
            return false;
        }
        for (let index = 0; index < items.length; index += 1) {
            const entry = items[index];
            if (typeof entry !== 'number' || !Number.isFinite(entry)) {
                return false;
            }
        }
        return true;
    }

    function visit(node: unknown, depth: number): boolean {
        if (depth > DESKTOP_ENGINE_MAX_NESTING_DEPTH) {
            return false;
        }
        remainingNodes -= 1;
        if (remainingNodes < 0) {
            return false;
        }
        if (node === null || node === undefined || typeof node === 'boolean') {
            return true;
        }
        if (typeof node === 'number') {
            return true;
        }
        if (typeof node === 'string') {
            return node.length <= DESKTOP_ENGINE_MAX_STRING_LENGTH;
        }
        if (typeof node !== 'object') {
            return false;
        }
        if (
            node instanceof ArrayBuffer ||
            ArrayBuffer.isView(node) ||
            (typeof SharedArrayBuffer !== 'undefined' && node instanceof SharedArrayBuffer) ||
            node instanceof WebAssembly.Module ||
            node instanceof WebAssembly.Memory ||
            node instanceof WebAssembly.Instance
        ) {
            return false;
        }
        if (ancestors.has(node)) {
            return false;
        }
        if (Array.isArray(node)) {
            if (node.length > 0 && typeof node[0] === 'number' && isFlatFiniteNumberArray(node)) {
                if (depth + 1 > DESKTOP_ENGINE_MAX_NESTING_DEPTH) {
                    return false;
                }
                remainingNumericElements -= node.length;
                return remainingNumericElements >= 0;
            }
            ancestors.add(node);
            for (const item of node) {
                if (!visit(item, depth + 1)) {
                    ancestors.delete(node);
                    return false;
                }
            }
            ancestors.delete(node);
            return true;
        }
        const proto: unknown = Object.getPrototypeOf(node);
        if (proto !== Object.prototype && proto !== null) {
            return false;
        }
        ancestors.add(node);
        for (const [key, entry] of Object.entries(node)) {
            if (key.length > DESKTOP_ENGINE_MAX_STRING_LENGTH || !visit(entry, depth + 1)) {
                ancestors.delete(node);
                return false;
            }
        }
        ancestors.delete(node);
        return true;
    }

    return visit(value, 0);
}

function isBoundedPlainRecord(value: unknown): value is Record<string, unknown> {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) {
        return false;
    }
    const proto: unknown = Object.getPrototypeOf(value);
    if (proto !== Object.prototype && proto !== null) {
        return false;
    }
    return isBoundedDesktopEnginePlainData(value);
}

function isBoundedDecodePageImageReply(value: unknown): boolean {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) {
        return false;
    }
    const proto: unknown = Object.getPrototypeOf(value);
    if (proto !== Object.prototype && proto !== null) {
        return false;
    }
    const record = value as Record<string, unknown>;
    if (record.kind !== 'decodePageImage' || record.ok !== true) {
        return false;
    }
    const data = record.data;
    if (typeof data !== 'object' || data === null || Array.isArray(data)) {
        return false;
    }
    const dataProto: unknown = Object.getPrototypeOf(data);
    if (dataProto !== Object.prototype && dataProto !== null) {
        return false;
    }
    const dataKeys = Object.keys(data);
    if (dataKeys.length !== 1 || dataKeys[0] !== 'pixels') {
        return false;
    }
    const pixels = (data as { pixels?: unknown }).pixels;
    if (
        pixels !== null &&
        (!(pixels instanceof Uint8Array) ||
            pixels.byteLength <= 0 ||
            pixels.byteLength > DESKTOP_ENGINE_MAX_PAGE_IMAGE_BYTES ||
            pixels.byteLength % 4 !== 0)
    ) {
        return false;
    }
    for (const [key, entry] of Object.entries(record)) {
        if (key === 'data') {
            continue;
        }
        if (key.length > DESKTOP_ENGINE_MAX_STRING_LENGTH || !isBoundedDesktopEnginePlainData(entry)) {
            return false;
        }
    }
    return true;
}

const safeIdSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(DESKTOP_ENGINE_MAX_ID));
const exitCodeSchema = v.pipe(v.number(), v.safeInteger());
const positiveResourceLimitSchema = v.pipe(v.number(), v.finite(), v.minValue(1), v.maxValue(DESKTOP_ENGINE_MAX_RESOURCE_LIMIT_MB));
const boundedPlainDataSchema = v.custom<unknown>(isBoundedDesktopEnginePlainData, 'Expected bounded plain data');
const boundedReplyMessageSchema = v.custom<unknown>(
    (value) => isBoundedDesktopEnginePlainData(value) || isBoundedDecodePageImageReply(value),
    'Expected bounded plain data or bounded decodePageImage reply',
);
const boundedPlainRecordSchema = v.custom<Record<string, unknown>>(isBoundedPlainRecord, 'Expected bounded plain record');

const wasmDescriptorSchema = v.object({
    role: v.picklist(DESKTOP_WASM_ROLES),
    filePath: v.pipe(v.string(), v.minLength(1), v.maxLength(DESKTOP_ENGINE_MAX_PATH_LENGTH)),
    expectedSha256: v.optional(v.pipe(v.string(), v.regex(SHA256_HEX_PATTERN))),
    expectedFileIdentity: v.optional(v.pipe(v.string(), v.minLength(1), v.maxLength(DESKTOP_ENGINE_MAX_IDENTITY_LENGTH))),
    cache: v.optional(v.boolean()),
});

const resourceLimitsSchema = v.object({
    maxYoungGenerationSizeMb: v.optional(positiveResourceLimitSchema),
    maxOldGenerationSizeMb: v.optional(positiveResourceLimitSchema),
    codeRangeSizeMb: v.optional(positiveResourceLimitSchema),
    stackSizeMb: v.optional(positiveResourceLimitSchema),
});

const laneStartDescriptorSchema = v.object({
    kind: v.picklist(DESKTOP_ENGINE_LANE_KINDS),
    wasm: v.optional(wasmDescriptorSchema),
    resourceLimits: v.optional(resourceLimitsSchema),
    workerData: v.optional(boundedPlainRecordSchema),
});

const serializedErrorSchema = v.object({
    name: v.pipe(v.string(), v.minLength(1), v.maxLength(DESKTOP_ENGINE_MAX_ERROR_NAME_LENGTH)),
    message: v.pipe(v.string(), v.maxLength(DESKTOP_ENGINE_MAX_ERROR_MESSAGE_LENGTH)),
    code: v.optional(v.pipe(v.string(), v.minLength(1), v.maxLength(DESKTOP_ENGINE_MAX_ERROR_CODE_LENGTH))),
    details: v.optional(boundedPlainDataSchema),
    retryable: v.optional(v.boolean()),
    canceled: v.optional(v.boolean()),
    terminationUnproven: v.optional(v.pipe(v.string(), v.minLength(1), v.maxLength(DESKTOP_ENGINE_MAX_REASON_LENGTH))),
    stack: v.optional(v.pipe(v.string(), v.maxLength(DESKTOP_ENGINE_MAX_ERROR_STACK_LENGTH))),
});

const hostRequestSchema = v.variant('type', [
    v.object({
        type: v.literal('start'),
        lane: safeIdSchema,
        start: laneStartDescriptorSchema,
    }),
    v.object({
        type: v.literal('run'),
        lane: safeIdSchema,
        requestId: v.optional(safeIdSchema),
        message: boundedPlainDataSchema,
    }),
    v.object({
        type: v.literal('cancel'),
        lane: safeIdSchema,
        requestId: v.optional(safeIdSchema),
        reason: v.optional(v.pipe(v.string(), v.maxLength(DESKTOP_ENGINE_MAX_REASON_LENGTH))),
        message: v.optional(boundedPlainDataSchema),
    }),
    v.object({
        type: v.literal('end'),
        lane: safeIdSchema,
    }),
    v.object({
        type: v.literal('shutdown'),
    }),
]);

const hostEventSchema = v.variant('type', [
    v.object({
        type: v.literal('ready'),
        lane: safeIdSchema,
        details: v.optional(boundedPlainRecordSchema),
    }),
    v.object({
        type: v.literal('reply'),
        lane: safeIdSchema,
        requestId: v.optional(safeIdSchema),
        progress: v.optional(v.boolean()),
        message: boundedReplyMessageSchema,
    }),
    v.object({
        type: v.literal('error'),
        lane: safeIdSchema,
        requestId: v.optional(safeIdSchema),
        error: serializedErrorSchema,
    }),
    v.object({
        type: v.literal('exited'),
        lane: safeIdSchema,
        code: exitCodeSchema,
    }),
]);

export interface IDesktopEngineWasmDescriptor {
    role: TDesktopWasmRole;
    filePath: string;
    expectedSha256?: string | undefined;
    expectedFileIdentity?: string | undefined;
    cache?: boolean | undefined;
}

export interface IDesktopEngineWorkerResourceLimits {
    maxYoungGenerationSizeMb?: number | undefined;
    maxOldGenerationSizeMb?: number | undefined;
    codeRangeSizeMb?: number | undefined;
    stackSizeMb?: number | undefined;
}

export interface IDesktopEngineLaneStartDescriptor {
    kind: TDesktopEngineLaneKind;
    wasm?: IDesktopEngineWasmDescriptor | undefined;
    resourceLimits?: IDesktopEngineWorkerResourceLimits | undefined;
    workerData?: Record<string, unknown> | undefined;
}

export type ISerializedDesktopEngineError = v.InferOutput<typeof serializedErrorSchema>;
export type TDesktopEngineHostRequest = v.InferOutput<typeof hostRequestSchema>;
export type TDesktopEngineHostEvent = v.InferOutput<typeof hostEventSchema>;

export function decodeDesktopEngineHostRequest(value: unknown): TDesktopEngineHostRequest | null {
    const parsed = v.safeParse(hostRequestSchema, value, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

export function decodeDesktopEngineHostEvent(value: unknown): TDesktopEngineHostEvent | null {
    const parsed = v.safeParse(hostEventSchema, value, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

export function isValidDesktopEngineSafeId(value: unknown): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 && value <= DESKTOP_ENGINE_MAX_ID;
}

/**
 * Safely extracts attributable lane and request identifiers from a raw frame
 * that failed schema validation so the receiver can fail only that lane or
 * request instead of tearing down an unrelated sibling.
 */
export function readAttributableDesktopEngineFrameIds(value: unknown): {
    lane: number | undefined;
    requestId: number | undefined;
} {
    if (typeof value !== 'object' || value === null) {
        return { lane: undefined, requestId: undefined };
    }
    const candidate = value as { lane?: unknown; requestId?: unknown; message?: { id?: unknown } | null };
    const lane = isValidDesktopEngineSafeId(candidate.lane) ? candidate.lane : undefined;
    const directRequestId = isValidDesktopEngineSafeId(candidate.requestId) ? candidate.requestId : undefined;
    const nestedRequestId =
        typeof candidate.message === 'object' && candidate.message !== null && isValidDesktopEngineSafeId(candidate.message.id)
            ? candidate.message.id
            : undefined;
    return {
        lane,
        requestId: directRequestId ?? nestedRequestId,
    };
}

/**
 * Converts a caller's start descriptor into a strict wire-safe object by
 * omitting explicit `undefined` optional fields before schema validation.
 */
export function normalizeDesktopEngineLaneStartDescriptor(
    start: IDesktopEngineLaneStartDescriptor,
): Extract<TDesktopEngineHostRequest, { type: 'start' }>['start'] {
    const wasm = start.wasm
        ? {
              role: start.wasm.role,
              filePath: start.wasm.filePath,
              ...(start.wasm.expectedSha256 !== undefined ? { expectedSha256: start.wasm.expectedSha256 } : {}),
              ...(start.wasm.expectedFileIdentity !== undefined ? { expectedFileIdentity: start.wasm.expectedFileIdentity } : {}),
              ...(start.wasm.cache !== undefined ? { cache: start.wasm.cache } : {}),
          }
        : undefined;
    const resourceLimits = start.resourceLimits
        ? {
              ...(start.resourceLimits.maxYoungGenerationSizeMb !== undefined
                  ? { maxYoungGenerationSizeMb: start.resourceLimits.maxYoungGenerationSizeMb }
                  : {}),
              ...(start.resourceLimits.maxOldGenerationSizeMb !== undefined
                  ? { maxOldGenerationSizeMb: start.resourceLimits.maxOldGenerationSizeMb }
                  : {}),
              ...(start.resourceLimits.codeRangeSizeMb !== undefined ? { codeRangeSizeMb: start.resourceLimits.codeRangeSizeMb } : {}),
              ...(start.resourceLimits.stackSizeMb !== undefined ? { stackSizeMb: start.resourceLimits.stackSizeMb } : {}),
          }
        : undefined;
    return {
        kind: start.kind,
        ...(wasm !== undefined ? { wasm } : {}),
        ...(resourceLimits !== undefined && Object.keys(resourceLimits).length > 0 ? { resourceLimits } : {}),
        ...(start.workerData !== undefined ? { workerData: start.workerData } : {}),
    };
}

export interface IDesktopEngineHostExitErrorOptions {
    family: TDesktopEngineFamily;
    generation: number;
    pid: number | undefined;
    exitCode: number;
    lanes: number;
    diagnostic?: string | undefined;
}

/** The utility process for an engine family ended while main had not asked it to. */
export class DesktopEngineHostExitError extends Error {
    readonly code = 'DESKTOP_ENGINE_HOST_EXITED';
    readonly family: TDesktopEngineFamily;
    readonly generation: number;
    readonly pid: number | undefined;
    readonly exitCode: number;
    readonly lanes: number;
    readonly diagnostic: string | undefined;

    constructor(options: IDesktopEngineHostExitErrorOptions) {
        const serviceName = DESKTOP_ENGINE_HOST_SERVICE_NAMES[options.family];
        super(
            `${serviceName} exited unexpectedly (family ${options.family}, generation ${options.generation}, exit code ${options.exitCode}, pid ${options.pid ?? 'unknown'}, ${options.lanes} active lane${options.lanes === 1 ? '' : 's'}${options.diagnostic ? `, ${options.diagnostic}` : ''})`,
        );
        this.name = 'DesktopEngineHostExitError';
        this.family = options.family;
        this.generation = options.generation;
        this.pid = options.pid;
        this.exitCode = options.exitCode;
        this.lanes = options.lanes;
        this.diagnostic = options.diagnostic;
    }
}

/**
 * Main retired and killed a family utility process because another lane on it
 * failed to end within grace or the process stopped accepting requests.
 */
export class DesktopEngineHostDisplacedError extends Error {
    readonly code = 'DESKTOP_ENGINE_HOST_DISPLACED';
    readonly family: TDesktopEngineFamily;
    readonly generation: number;
    readonly reason: string;

    constructor(family: TDesktopEngineFamily, generation: number, reason: string) {
        const serviceName = DESKTOP_ENGINE_HOST_SERVICE_NAMES[family];
        super(`${serviceName} was restarted (family ${family}, generation ${generation}): ${reason}`);
        this.name = 'DesktopEngineHostDisplacedError';
        this.family = family;
        this.generation = generation;
        this.reason = reason;
    }
}

export interface IDesktopEngineHostProtocolErrorOptions {
    generation?: number | undefined;
    lane?: number | undefined;
}

/** A message crossing the utility-process seam violated the protocol schema or bounds. */
export class DesktopEngineHostProtocolError extends Error {
    readonly code = 'DESKTOP_ENGINE_HOST_PROTOCOL';
    readonly family: TDesktopEngineFamily;
    readonly generation: number | undefined;
    readonly lane: number | undefined;
    readonly reason: string;

    constructor(family: TDesktopEngineFamily, reason: string, options: IDesktopEngineHostProtocolErrorOptions = {}) {
        const serviceName = DESKTOP_ENGINE_HOST_SERVICE_NAMES[family];
        super(`${serviceName} protocol error (family ${family}): ${reason}`);
        this.name = 'DesktopEngineHostProtocolError';
        this.family = family;
        this.generation = options.generation;
        this.lane = options.lane;
        this.reason = reason;
    }
}

export type TDesktopEngineHostError = DesktopEngineHostExitError | DesktopEngineHostDisplacedError | DesktopEngineHostProtocolError;

export function isDesktopEngineHostExitError(error: unknown): error is DesktopEngineHostExitError {
    return (
        error instanceof DesktopEngineHostExitError ||
        (error instanceof Error && Reflect.get(error, 'code') === 'DESKTOP_ENGINE_HOST_EXITED')
    );
}

export function isDesktopEngineHostDisplacedError(error: unknown): error is DesktopEngineHostDisplacedError {
    return (
        error instanceof DesktopEngineHostDisplacedError ||
        (error instanceof Error && Reflect.get(error, 'code') === 'DESKTOP_ENGINE_HOST_DISPLACED')
    );
}

export function isDesktopEngineHostProtocolError(error: unknown): error is DesktopEngineHostProtocolError {
    return (
        error instanceof DesktopEngineHostProtocolError ||
        (error instanceof Error && Reflect.get(error, 'code') === 'DESKTOP_ENGINE_HOST_PROTOCOL')
    );
}

export function isDesktopEngineHostError(error: unknown): error is TDesktopEngineHostError {
    return isDesktopEngineHostExitError(error) || isDesktopEngineHostDisplacedError(error) || isDesktopEngineHostProtocolError(error);
}

function truncateString(value: string, maxLength: number) {
    return value.length <= maxLength ? value : value.slice(0, maxLength);
}

function readOptionalNonEmptyString(record: Record<string, unknown>, key: string, maxLength: number) {
    const value = record[key];
    return typeof value === 'string' && value.length > 0 ? truncateString(value, maxLength) : undefined;
}

/** Converts an arbitrary thrown value into bounded plain data for IPC transport. */
export function serializeDesktopEngineError(error: unknown): ISerializedDesktopEngineError {
    const record = typeof error === 'object' && error !== null ? (error as Record<string, unknown>) : null;
    const name = (record ? readOptionalNonEmptyString(record, 'name', DESKTOP_ENGINE_MAX_ERROR_NAME_LENGTH) : undefined) ?? 'Error';
    const message = truncateString(getErrorMessage(error), DESKTOP_ENGINE_MAX_ERROR_MESSAGE_LENGTH);
    const code = record ? readOptionalNonEmptyString(record, 'code', DESKTOP_ENGINE_MAX_ERROR_CODE_LENGTH) : undefined;
    const retryable = record && typeof record.retryable === 'boolean' ? record.retryable : undefined;
    const canceled = record && typeof record.canceled === 'boolean' ? record.canceled : undefined;
    const rawTerminationUnproven = getUnprovenNativeTerminationDetail(error);
    const terminationUnproven =
        typeof rawTerminationUnproven === 'string' && rawTerminationUnproven.length > 0
            ? truncateString(rawTerminationUnproven, DESKTOP_ENGINE_MAX_REASON_LENGTH)
            : undefined;
    const stack = record ? readOptionalNonEmptyString(record, 'stack', DESKTOP_ENGINE_MAX_ERROR_STACK_LENGTH) : undefined;
    const rawDetails = record && 'details' in record ? record.details : undefined;
    const details = rawDetails !== undefined && isBoundedDesktopEnginePlainData(rawDetails) ? rawDetails : undefined;

    return {
        name,
        message,
        ...(code !== undefined ? { code } : {}),
        ...(details !== undefined ? { details } : {}),
        ...(retryable !== undefined ? { retryable } : {}),
        ...(canceled !== undefined ? { canceled } : {}),
        ...(terminationUnproven !== undefined ? { terminationUnproven } : {}),
        ...(stack !== undefined ? { stack } : {}),
    };
}

/** Reconstructs an Error object on the receiving side from serialized plain error data. */
export function reconstructDesktopEngineError(serialized: ISerializedDesktopEngineError): Error {
    const error = new Error(serialized.message);
    error.name = serialized.name || 'Error';
    if (serialized.code !== undefined) {
        Object.defineProperty(error, 'code', {
            value: serialized.code,
            enumerable: true,
            configurable: true,
            writable: false,
        });
    }
    if (serialized.details !== undefined) {
        Object.defineProperty(error, 'details', {
            value: serialized.details,
            enumerable: true,
            configurable: true,
            writable: false,
        });
    }
    if (serialized.retryable !== undefined) {
        Object.defineProperty(error, 'retryable', {
            value: serialized.retryable,
            enumerable: true,
            configurable: true,
            writable: false,
        });
    }
    if (serialized.canceled !== undefined) {
        Object.defineProperty(error, 'canceled', {
            value: serialized.canceled,
            enumerable: true,
            configurable: true,
            writable: false,
        });
    }
    if (serialized.terminationUnproven !== undefined) {
        markUnprovenNativeTermination(error, serialized.terminationUnproven);
    }
    if (serialized.stack !== undefined) {
        error.stack = serialized.stack;
    }
    return error;
}

/** Callbacks exposed by the utility host to a multi-thread group lane adapter. */
export interface IDesktopEngineGroupLaneCallbacks {
    emitReady(details?: Record<string, unknown>): void;
    emitReply(message: unknown, options?: { requestId?: number | undefined; progress?: boolean | undefined }): void;
    emitError(error: unknown, options?: { requestId?: number | undefined }): void;
    emitExited(code: number): void;
}

/** Context handed to a group lane adapter when a family utility host starts a group lane. */
export interface IDesktopEngineGroupLaneContext {
    readonly family: TDesktopEngineFamily;
    readonly lane: number;
    readonly start: Extract<TDesktopEngineHostRequest, { type: 'start' }>['start'];
    readonly hostDir: string;
    resolveWorkerPath(bundleId: TWorkerBundleId): string;
    readonly callbacks: IDesktopEngineGroupLaneCallbacks;
}

/** Active group lane handle owned by the utility host until every constituent thread exits. */
export interface IDesktopEngineGroupLaneInstance {
    run(message: unknown, options?: { requestId?: number | undefined }): void;
    cancel?(options?: { requestId?: number | undefined; reason?: string | undefined; message?: unknown }): void;
    terminate(): Promise<void>;
}

/** Adapter seam for multi-thread group lanes (Scan Cleanup and PDF Combine / Image Encode). */
export interface IDesktopEngineGroupAdapter {
    startLane(context: IDesktopEngineGroupLaneContext): Promise<IDesktopEngineGroupLaneInstance> | IDesktopEngineGroupLaneInstance;
}

export type TDesktopEngineGroupAdapterMap = Partial<Record<TDesktopEngineGroupLaneKind, IDesktopEngineGroupAdapter>>;
