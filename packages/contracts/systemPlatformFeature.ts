export const RENDERER_HEAVY_WORKLOADS = ['djvu-decode', 'renderer-heavy'] as const;
export type TRendererHeavyWorkload = (typeof RENDERER_HEAVY_WORKLOADS)[number];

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

export interface IShutdownSaveFlushResponse {
    dirtyWorkingCopyPaths?: string[];
    flushedWorkingCopyPaths?: string[];
}

export interface ISystemCapability {
    acquireRendererHeavyWork?: (
        request: IAcquireRendererHeavyWorkRequest,
        options?: IAcquireRendererHeavyWorkOptions,
    ) => Promise<IAcquireRendererHeavyWorkResult>;
    releaseRendererHeavyWork?: (request: IReleaseRendererHeavyWorkRequest) => Promise<boolean>;
    onRendererHeavyWorkReclaim?: (callback: (payload: IRendererHeavyWorkReclaimEvent) => void) => () => void;
    onShutdownSaveFlushRequest: (callback: () => Promise<IShutdownSaveFlushResponse> | IShutdownSaveFlushResponse) => () => void;
}
