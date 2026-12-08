export type TWorkerBundleId =
    | 'desktop-engine-host'
    | 'pdf-search'
    | 'pdf-text'
    | 'pdf-page-ops'
    | 'pdf-image-combine-staged-host'
    | 'pdf-image-combine-prepare'
    | 'djvu-engine'
    | 'ocr-engine-host'
    | 'ocr-engine'
    | 'scan-cleanup-engine'
    | 'scan-cleanup-engine-threads-controller'
    | 'scan-cleanup-engine-thread';

export interface IWorkerBundleEntry {
    id: TWorkerBundleId;
    entryPoint: string;
    fileName: string;
    format: 'esm';
    unpacked: boolean;
}

export const WORKER_BUNDLES: readonly IWorkerBundleEntry[];
export const WORKER_BUNDLES_BY_ID: Readonly<Record<TWorkerBundleId, IWorkerBundleEntry>>;
