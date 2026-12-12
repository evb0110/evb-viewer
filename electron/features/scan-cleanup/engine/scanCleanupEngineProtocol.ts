import * as v from 'valibot';
import { NATIVE_ERROR_CODES, type TNativeErrorCode } from '@contracts/nativeErrors';
import {
    SCAN_CLEANUP_WASM_PLANE_ENCODINGS,
    SCAN_CLEANUP_WASM_PLANE_KINDS,
    SCAN_CLEANUP_WASM_PLANE_ROLES,
    type TScanCleanupWasmPlaneEncoding,
    type TScanCleanupWasmPlaneKind,
    type TScanCleanupWasmPlaneRole,
    type TScanCleanupWasmRequestedPlanes,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import { SCAN_CLEANUP_SUB_PAGE_STAGES } from '@contracts/scan-cleanup/nativeProtocolV3';
import {
    SCAN_CLEANUP_WASM_ATTACHMENT_ANALYSIS,
    SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_CLEANED,
    SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_METADATA,
    SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_SOURCE,
    SCAN_CLEANUP_WASM_ATTACHMENT_INPUT,
    SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
    SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_MRC_BACKGROUND,
    SCAN_CLEANUP_WASM_OP_ANALYZE_OCR_LAYOUT,
    SCAN_CLEANUP_WASM_OP_ANALYZE_PAGE,
    SCAN_CLEANUP_WASM_OP_ANALYZE_TABLE_GRID,
    SCAN_CLEANUP_WASM_OP_DETECT_ORIENTATION,
    SCAN_CLEANUP_WASM_OP_PLAN_ANALYSIS,
    SCAN_CLEANUP_WASM_OP_REDUCE_INK_PRIOR,
    SCAN_CLEANUP_WASM_OP_RENDER_PAGE,
    SCAN_CLEANUP_WASM_OP_SAMPLE_INK,
    SCAN_CLEANUP_WASM_PLANES_ENCODED,
    SCAN_CLEANUP_WASM_PLANES_RAW,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import type { SubPageStage } from '@contracts/scan-cleanup/nativeWire.generated';

export type TScanCleanupEngineOperation =
    | 'render-page'
    | 'analyze-page'
    | 'plan-analysis'
    | 'sample-ink'
    | 'reduce-ink-prior'
    | 'analyze-ocr-layout'
    | 'analyze-table-grid'
    | 'detect-orientation';

export type TScanCleanupEngineAttachmentRole =
    | 'input'
    | 'analysis'
    | 'trusted-foreground-selection'
    | 'trusted-mrc-background'
    | 'detail-base-metadata'
    | 'detail-base-source'
    | 'detail-base-cleaned';

export type TScanCleanupEngineOutputEncoding = TScanCleanupWasmPlaneEncoding | 'pnm';

export type TScanCleanupEngineVariant = 'single' | 'threads';

export const SCAN_CLEANUP_ENGINE_ERROR_CODES = [
    'ENGINE_UNAVAILABLE',
    'ENGINE_MEMORY_BOUND',
    'ENGINE_FAILED',
    'ENGINE_TIMEOUT',
    'ENGINE_INVALID_REQUEST',
    'ENGINE_INVALID_RESULT',
] as const;

export type TScanCleanupEngineErrorCode = (typeof SCAN_CLEANUP_ENGINE_ERROR_CODES)[number];

export const SCAN_CLEANUP_ENGINE_OPERATION_CODES: Readonly<Record<TScanCleanupEngineOperation, number>> = {
    'render-page': SCAN_CLEANUP_WASM_OP_RENDER_PAGE,
    'analyze-page': SCAN_CLEANUP_WASM_OP_ANALYZE_PAGE,
    'plan-analysis': SCAN_CLEANUP_WASM_OP_PLAN_ANALYSIS,
    'sample-ink': SCAN_CLEANUP_WASM_OP_SAMPLE_INK,
    'reduce-ink-prior': SCAN_CLEANUP_WASM_OP_REDUCE_INK_PRIOR,
    'analyze-ocr-layout': SCAN_CLEANUP_WASM_OP_ANALYZE_OCR_LAYOUT,
    'analyze-table-grid': SCAN_CLEANUP_WASM_OP_ANALYZE_TABLE_GRID,
    'detect-orientation': SCAN_CLEANUP_WASM_OP_DETECT_ORIENTATION,
};

export const SCAN_CLEANUP_ENGINE_PLANES_MODE_CODES: Readonly<Record<TScanCleanupWasmRequestedPlanes, number>> = {
    raw: SCAN_CLEANUP_WASM_PLANES_RAW,
    encoded: SCAN_CLEANUP_WASM_PLANES_ENCODED,
};

export const SCAN_CLEANUP_ENGINE_ATTACHMENT_ROLE_CODES: Readonly<Record<TScanCleanupEngineAttachmentRole, number>> = {
    input: SCAN_CLEANUP_WASM_ATTACHMENT_INPUT,
    analysis: SCAN_CLEANUP_WASM_ATTACHMENT_ANALYSIS,
    'trusted-foreground-selection': SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
    'trusted-mrc-background': SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_MRC_BACKGROUND,
    'detail-base-metadata': SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_METADATA,
    'detail-base-source': SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_SOURCE,
    'detail-base-cleaned': SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_CLEANED,
};

export interface IScanCleanupEngineAttachment {
    role: TScanCleanupEngineAttachmentRole;
    path: string;
}

export interface IScanCleanupEngineOutputDestination {
    /** Zero-based output index (defaults to 0 when omitted). */
    outputIndex?: number;
    role: TScanCleanupWasmPlaneRole;
    path: string;
    encoding: TScanCleanupEngineOutputEncoding;
}

export interface IScanCleanupEngineMemoryHint {
    pixelCount: number;
    layeredFinalOutput?: boolean;
}

export interface IScanCleanupEngineRequest {
    operation: TScanCleanupEngineOperation;
    planesMode?: TScanCleanupWasmRequestedPlanes;
    requestJson: string;
    attachments?: readonly IScanCleanupEngineAttachment[];
    outputs?: readonly IScanCleanupEngineOutputDestination[];
    memoryHint?: IScanCleanupEngineMemoryHint;
}

export interface IScanCleanupEngineProgress {
    stage: SubPageStage;
    completed: number;
    total: number;
}

export interface IScanCleanupEngineWrittenPlane {
    role: TScanCleanupWasmPlaneRole;
    kind: TScanCleanupWasmPlaneKind;
    encoding: TScanCleanupEngineOutputEncoding;
    width: number;
    height: number;
    path: string;
    bytesWritten: number;
}

export interface IScanCleanupEngineOutputResult {
    outputIndex: number;
    metadataJson: string;
    planes: IScanCleanupEngineWrittenPlane[];
}

export interface IScanCleanupEngineTimings {
    totalMs: number;
    ioReadMs: number;
    wasmRunMs: number;
    ioWriteMs: number;
}

export interface IScanCleanupEngineResult {
    variant: TScanCleanupEngineVariant;
    moduleSha256: string;
    pageMetadataJson: string;
    detailsJson: string;
    outputs: IScanCleanupEngineOutputResult[];
    linearMemoryBytes: number;
    timings: IScanCleanupEngineTimings;
}

export interface IScanCleanupEngineIdentity {
    engine: 'wasm';
    modules: {
        single: string;
        threads: string | null;
    };
    runner: string;
}

export class ScanCleanupEngineError extends Error {
    readonly code: TScanCleanupEngineErrorCode;
    readonly nativeErrorCode: TNativeErrorCode | undefined;

    constructor(
        code: TScanCleanupEngineErrorCode,
        message: string,
        options?: {
            cause?: unknown;
            nativeErrorCode?: TNativeErrorCode;
        },
    ) {
        super(message, options?.cause === undefined ? undefined : { cause: options.cause });
        this.name = 'ScanCleanupEngineError';
        this.code = code;
        this.nativeErrorCode = options?.nativeErrorCode;
    }
}

export function isScanCleanupEngineError(error: unknown): error is ScanCleanupEngineError {
    return error instanceof ScanCleanupEngineError;
}

export const SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS = 128 * 1024;
export const SCAN_CLEANUP_ENGINE_MAX_REPORT_BYTES = 160 * 1024 * 1024;

export function createScanCleanupEnginePartialPath(destinationPath: string, callId: number): string {
    return `${destinationPath}.partial-${callId}`;
}

// --- Host-IPC plain frames (main <-> utility process, no WebAssembly.Module/Memory/SAB) ---

export interface IScanCleanupEngineThreadedLaneWorkerData {
    threads: number;
    maximumMemoryPages?: number;
}

export interface IScanCleanupEngineLaneReadyDetails {
    variant: TScanCleanupEngineVariant;
    moduleSha256: string;
    linearMemoryBytes: number;
    threads: number;
}

export interface IScanCleanupEngineReportFileRef {
    path: string;
    bytesWritten: number;
}

export interface IScanCleanupEngineSpilledReportPayload {
    pageMetadataJson: string;
    detailsJson: string;
    outputMetadataJsons: string[];
}

export interface IScanCleanupEngineWireResult extends IScanCleanupEngineResult {
    reportFile?: IScanCleanupEngineReportFileRef | undefined;
}

export interface IScanCleanupEngineHostCallMessage {
    type: 'call';
    callId: number;
    request: IScanCleanupEngineRequest;
    requestJsonPath?: string;
    reportStagePath?: string;
}

export type TScanCleanupEngineHostReply =
    | {
          type: 'progress';
          callId: number;
          stage: SubPageStage;
          completed: number;
          total: number;
      }
    | {
          type: 'call-result';
          callId: number;
          ok: true;
          result: IScanCleanupEngineWireResult;
      }
    | {
          type: 'call-result';
          callId: number;
          ok: false;
          code: TScanCleanupEngineErrorCode;
          error: string;
          nativeErrorCode?: TNativeErrorCode | undefined;
          faulted?: boolean | undefined;
      }
    | {
          type: 'faulted';
          reason: string;
      };

const scanCleanupEngineOutputEncodingSchema = v.picklist([...SCAN_CLEANUP_WASM_PLANE_ENCODINGS.values(), 'pnm'] as const);
const scanCleanupEngineWrittenPlaneSchema = v.object({
    role: v.picklist([...SCAN_CLEANUP_WASM_PLANE_ROLES.values()]),
    kind: v.picklist([...SCAN_CLEANUP_WASM_PLANE_KINDS.values()]),
    encoding: scanCleanupEngineOutputEncodingSchema,
    width: v.number(),
    height: v.number(),
    path: v.string(),
    bytesWritten: v.number(),
});
const scanCleanupEngineOutputResultSchema = v.object({
    outputIndex: v.number(),
    metadataJson: v.string(),
    planes: v.array(scanCleanupEngineWrittenPlaneSchema),
});
const scanCleanupEngineTimingsSchema = v.object({
    totalMs: v.number(),
    ioReadMs: v.number(),
    wasmRunMs: v.number(),
    ioWriteMs: v.number(),
});
const scanCleanupEngineReportFileRefSchema = v.object({
    path: v.string(),
    bytesWritten: v.number(),
});
const scanCleanupEngineWireResultSchema = v.object({
    variant: v.picklist(['single', 'threads'] as const),
    moduleSha256: v.string(),
    pageMetadataJson: v.string(),
    detailsJson: v.string(),
    outputs: v.array(scanCleanupEngineOutputResultSchema),
    linearMemoryBytes: v.number(),
    timings: scanCleanupEngineTimingsSchema,
    reportFile: v.optional(scanCleanupEngineReportFileRefSchema),
});
const scanCleanupEngineHostReplySchema = v.union([
    v.object({
        type: v.literal('progress'),
        callId: v.number(),
        stage: v.picklist(SCAN_CLEANUP_SUB_PAGE_STAGES),
        completed: v.number(),
        total: v.number(),
    }),
    v.object({
        type: v.literal('call-result'),
        callId: v.number(),
        ok: v.literal(true),
        result: scanCleanupEngineWireResultSchema,
    }),
    v.object({
        type: v.literal('call-result'),
        callId: v.number(),
        ok: v.literal(false),
        code: v.picklist(SCAN_CLEANUP_ENGINE_ERROR_CODES),
        error: v.string(),
        nativeErrorCode: v.optional(v.picklist(NATIVE_ERROR_CODES)),
        faulted: v.optional(v.boolean()),
    }),
    v.object({
        type: v.literal('faulted'),
        reason: v.string(),
    }),
]);

export function decodeScanCleanupEngineHostReply(value: unknown): TScanCleanupEngineHostReply | null {
    const parsed = v.safeParse(scanCleanupEngineHostReplySchema, value);
    return parsed.success ? parsed.output : null;
}

// --- Inner worker-thread frames (utility process <-> worker_threads only) ---

/** The utility host compiles each variant once through the verified loader; workers only instantiate. */
export interface IScanCleanupEngineWorkerData {
    module: WebAssembly.Module;
    moduleSha256: string;
}

export interface IScanCleanupEngineThreadsControllerWorkerData {
    module: WebAssembly.Module;
    moduleSha256: string;
    threads: number;
    maximumMemoryPages?: number;
}

export interface IScanCleanupEngineThreadSpawnDescriptor {
    threadId: number;
    startArg: number;
}

export interface IScanCleanupEngineThreadWorkerData {
    module: WebAssembly.Module;
    memory: WebAssembly.Memory;
    threadId: number;
    startArg: number;
    faultPointer: number;
}

export type IScanCleanupEngineWorkerCallMessage = IScanCleanupEngineHostCallMessage;

export type TScanCleanupEngineWorkerReply =
    | {
          type: 'ready';
          moduleSha256: string;
          linearMemoryBytes: number;
      }
    | {
          type: 'progress';
          callId: number;
          stage: SubPageStage;
          completed: number;
          total: number;
      }
    | {
          type: 'call-result';
          callId: number;
          ok: true;
          result: IScanCleanupEngineWireResult;
      }
    | {
          type: 'call-result';
          callId: number;
          ok: false;
          code: TScanCleanupEngineErrorCode;
          error: string;
          nativeErrorCode?: TNativeErrorCode | undefined;
          faulted?: boolean | undefined;
      }
    | {
          type: 'result';
          ok: false;
          error: string;
      };

export type TScanCleanupEngineThreadsControllerReply =
    | TScanCleanupEngineWorkerReply
    | {
          type: 'spawn-threads';
          moduleSha256: string;
          module: WebAssembly.Module;
          memory: WebAssembly.Memory;
          faultPointer: number;
          spawns: IScanCleanupEngineThreadSpawnDescriptor[];
          linearMemoryBytes: number;
      };

export type TScanCleanupEngineThreadWorkerReply =
    | {
          type: 'started';
          threadId: number;
      }
    | {
          type: 'failed';
          threadId: number;
          message: string;
      }
    | {
          type: 'fault';
          threadId: number;
          message: string;
      }
    | {
          type: 'result';
          ok: false;
          error: string;
      };
