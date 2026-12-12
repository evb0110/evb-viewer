import { definePlatformFeature, type TFeatureCapability, type TFeatureEventMap, type TFeatureInvokeMap } from '@contracts/platformFeature';
import type { TRequestId } from '@contracts/shared';
import * as v from 'valibot';

const MAX_RENDERER_HEAVY_WORK_ID_LENGTH = 128;

export const RENDERER_HEAVY_WORKLOADS = ['scan-cleanup-preview', 'djvu-decode', 'renderer-heavy'] as const;
export type TRendererHeavyWorkload = (typeof RENDERER_HEAVY_WORKLOADS)[number];

const OMITTED_BROWSER_METHOD = {
    unsupported: 'omitted',
    reason: 'requires-native-backend',
} as const;

const rendererHeavyWorkIdSchema = (fieldName: string) =>
    v.pipe(
        v.string(),
        v.transform((value) => value.trim()),
        v.minLength(1, `${fieldName} must not be empty`),
        v.maxLength(MAX_RENDERER_HEAVY_WORK_ID_LENGTH, `${fieldName} exceeds maximum length (${MAX_RENDERER_HEAVY_WORK_ID_LENGTH})`),
        v.check((value) => !value.includes('\0'), `${fieldName} must not contain NUL bytes`),
    );

const rendererHeavyWorkGenerationSchema = v.pipe(v.number(), v.finite(), v.safeInteger(), v.minValue(1));

const acquireRendererHeavyWorkRequestSchema = v.strictObject({
    cycleId: rendererHeavyWorkIdSchema('cycleId'),
    workload: v.picklist(RENDERER_HEAVY_WORKLOADS),
});

const acquireRendererHeavyWorkResultSchema = v.strictObject({
    cycleId: rendererHeavyWorkIdSchema('cycleId'),
    leaseId: rendererHeavyWorkIdSchema('leaseId'),
    generation: rendererHeavyWorkGenerationSchema,
});

const releaseRendererHeavyWorkRequestSchema = v.strictObject({
    cycleId: rendererHeavyWorkIdSchema('cycleId'),
    leaseId: v.optional(rendererHeavyWorkIdSchema('leaseId')),
    retainDjvuDecoder: v.boolean(),
    workload: v.optional(v.picklist(RENDERER_HEAVY_WORKLOADS)),
});

const rendererHeavyWorkReclaimEventSchema = v.strictObject({
    cycleId: rendererHeavyWorkIdSchema('cycleId'),
    leaseId: rendererHeavyWorkIdSchema('leaseId'),
    generation: rendererHeavyWorkGenerationSchema,
    reason: v.optional(v.picklist(['memory-pressure', 'navigation-fenced'])),
});

export interface IAcquireRendererHeavyWorkRequest {
    cycleId: string;
    workload: TRendererHeavyWorkload;
}

export interface IAcquireRendererHeavyWorkOptions {
    signal?: AbortSignal;
}

export interface IAcquireRendererHeavyWorkResult {
    cycleId: string;
    leaseId: string;
    generation: number;
}

export interface IReleaseRendererHeavyWorkRequest {
    cycleId: string;
    leaseId?: string | undefined;
    retainDjvuDecoder: boolean;
    /** When present, retires only this workload classification from the cycle without releasing the window lease. */
    workload?: TRendererHeavyWorkload | undefined;
}

export interface IRendererHeavyWorkReclaimEvent {
    cycleId: string;
    leaseId: string;
    generation: number;
    reason?: 'memory-pressure' | 'navigation-fenced' | undefined;
}

const memoryInfo = v.nullable(
    v.object({
        availableBytes: v.pipe(v.number(), v.finite()),
        totalBytes: v.pipe(v.number(), v.finite()),
        freeBytes: v.pipe(v.number(), v.finite()),
    }),
);
export type ISystemMemoryInfo = Exclude<v.InferOutput<typeof memoryInfo>, null>;

export const SYSTEM_PLATFORM_FEATURE = definePlatformFeature({
    key: 'system',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        getMemoryInfo: {
            kind: 'sync',
            args: v.strictTuple([]),
            result: memoryInfo,
            browser: { method: 'getMemoryInfo' },
            lazy: 'direct',
        },
        acquireRendererHeavyWork: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([acquireRendererHeavyWorkRequestSchema]),
                result: acquireRendererHeavyWorkResultSchema,
            },
            client: {
                mapArgs: (request: IAcquireRendererHeavyWorkRequest, _options?: IAcquireRendererHeavyWorkOptions) =>
                    [request] as [IAcquireRendererHeavyWorkRequest],
            },
            main: {
                method: 'acquireRendererHeavyWork',
                context: 'sender',
            },
            optionalWhenImplemented: true,
            required: {
                browser: false,
                electron: true,
            },
            browser: OMITTED_BROWSER_METHOD,
            lazy: 'forwarded',
        },
        releaseRendererHeavyWork: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([releaseRendererHeavyWorkRequestSchema]),
                result: v.boolean(),
            },
            main: {
                method: 'releaseRendererHeavyWork',
                context: 'sender',
            },
            optionalWhenImplemented: true,
            required: {
                browser: false,
                electron: true,
            },
            browser: OMITTED_BROWSER_METHOD,
            lazy: 'forwarded',
        },
    },
    events: {
        onRendererHeavyWorkReclaim: {
            kind: 'event',
            payload: rendererHeavyWorkReclaimEventSchema,
            optionalWhenImplemented: true,
            required: {
                browser: false,
                electron: true,
            },
            browser: OMITTED_BROWSER_METHOD,
            lazy: 'forwarded',
        },
    },
});

export interface IShutdownSaveFlushResponse {
    dirtyWorkingCopyPaths?: string[];
    flushedWorkingCopyPaths?: string[];
}

export type TWindowCloseDecision = 'save' | 'discard' | 'cancel';

export type TWindowCloseUnavailableReason = 'no-handler' | 'multiple-handlers' | 'handler-error' | 'invalid-decision';

export interface IWindowCloseRequest {
    requestId: TRequestId;
}

// `acknowledged` means the renderer has taken the request to its sole
// handler. It is not a decision; a decision or `unavailable` follows.
export type IWindowCloseResponse =
    | {
          decision: TWindowCloseDecision;
          requestId: TRequestId;
      }
    | {
          requestId: TRequestId;
          status: 'acknowledged';
      }
    | {
          requestId: TRequestId;
          status: 'unavailable';
          reason: TWindowCloseUnavailableReason;
      };

export type TWindowCloseRequestHandler = (request: IWindowCloseRequest) => Promise<TWindowCloseDecision> | TWindowCloseDecision;

interface ISystemLifecycleCapability {
    onShutdownSaveFlushRequest: (callback: () => Promise<IShutdownSaveFlushResponse> | IShutdownSaveFlushResponse) => () => void;
    onWindowCloseRequest?: (callback: TWindowCloseRequestHandler) => () => void;
}

export type ISystemCapability = TFeatureCapability<typeof SYSTEM_PLATFORM_FEATURE> & ISystemLifecycleCapability;
export type ISystemInvokeMap = TFeatureInvokeMap<typeof SYSTEM_PLATFORM_FEATURE>;
export type ISystemEventMap = TFeatureEventMap<typeof SYSTEM_PLATFORM_FEATURE>;
