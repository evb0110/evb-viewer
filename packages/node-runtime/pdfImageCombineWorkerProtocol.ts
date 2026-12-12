import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import type {
    HostBuildPdfResponse,
    HostCombineRequest,
    HostConvertImageResponse,
    HostPreparePageRequest,
    HostSinglePageSpec,
} from '@contracts/pdfImageCombineHostWire.generated';
import type { TPdfImageCombineProgress } from '@contracts/pdfImageCombineProgress';

export interface IWorkerFileIdentity {
    dev: bigint;
    ino: bigint;
    canon: string | null;
}

export interface ISerializedWorkerFileIdentity {
    dev: string;
    ino: string;
    canon: string | null;
}

export interface IHostStagedOnlyMetrics {
    wasmLinearMemoryHighWaterBytes: number;
    wasmLinearMemoryEndBytes: number;
    elapsedMs: number;
    workerCount?: number | undefined;
}

export interface IHostStagedOnlyCombineReceipt {
    stagedOutputPath: string;
    stagedIdentity: ISerializedWorkerFileIdentity;
    result: HostBuildPdfResponse;
    metrics: IHostStagedOnlyMetrics;
}

export interface IHostStagedOnlyConvertReceipt {
    stagedOutputPath: string;
    stagedIdentity: ISerializedWorkerFileIdentity;
    result: HostConvertImageResponse;
    metrics: IHostStagedOnlyMetrics;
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
    outputPath: string | null;
    stagedOutputPath: string | null;
    stagedIdentity: IWorkerFileIdentity | null;
    requestPayload: HostCombineRequest;
}

export interface IPrepareWorkerData extends IImageCombineWorkerData {
    outputPath: string;
    stagedIdentity: IWorkerFileIdentity;
    prepareCommon: Omit<HostPreparePageRequest, 'spec'>;
}

interface IWorkerError {
    type: 'error';
    envelope: INativeErrorEnvelope;
    cancelled: boolean;
}

export type TStagedHostWorkerMessage =
    | {
          type: 'staged';
          result: unknown;
          metrics: { wasmLinearMemoryHighWaterBytes: number; wasmLinearMemoryEndBytes: number; elapsedMs: number };
      }
    | { type: 'progress'; progress: TPdfImageCombineProgress }
    | IWorkerError;

export type TPrepareWorkerMessage =
    | { type: 'prepared'; seq: number; payload: Uint8Array; wasmMemoryHighWaterBytes: number; wasmMemoryEndBytes: number }
    | (IWorkerError & { seq: number });

export type TPrepareWorkerRequest =
    | { type: 'shutdown' }
    | { type: 'prepare'; seq: number; spec: HostSinglePageSpec; maxInFlightBytes?: number; maxExclusivePageBytes?: number };
