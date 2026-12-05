import type {INativeErrorEnvelope} from '@contracts/nativeErrors';
import type {TPdfImageCombineProgress} from '@contracts/pdfImageCombineProgress';

export interface IWorkerFileIdentity {
    dev: bigint;
    ino: bigint;
    canon: string | null;
}

interface IImageCombineWorkerData {
    wasmModule: WebAssembly.Module;
    sourcePaths: readonly string[];
    maxOpenInputFds: number;
    preflightMaxInputBytes: number | null;
    cancelBuffer: SharedArrayBuffer;
    debugDelayPerPageMs: number;
}

export interface IStagedHostWorkerData extends IImageCombineWorkerData {
    responseKind: 'combine' | 'convert' | 'probe';
    outputPath: string | null;
    stagedOutputPath: string | null;
    stagedIdentity: IWorkerFileIdentity | null;
    requestPayload: unknown;
}

export interface IPrepareWorkerData extends IImageCombineWorkerData {
    outputPath: string;
    stagedIdentity: IWorkerFileIdentity;
    prepareCommon: Record<string, number>;
}

interface IWorkerError {
    type: 'error';
    envelope: INativeErrorEnvelope;
    cancelled: boolean;
}

export type TStagedHostWorkerMessage =
    {type: 'staged'; result: unknown} | {type: 'progress'; progress: TPdfImageCombineProgress} | IWorkerError;

export type TPrepareWorkerMessage =
    | {type: 'prepared'; seq: number; payload: Uint8Array; wasmMemoryHighWaterBytes: number; wasmMemoryEndBytes: number}
    | (IWorkerError & {seq: number});

export type TPrepareWorkerRequest =
    {type: 'shutdown'} | {type: 'prepare'; seq: number; spec: object; maxInFlightBytes?: number; maxExclusivePageBytes?: number};
