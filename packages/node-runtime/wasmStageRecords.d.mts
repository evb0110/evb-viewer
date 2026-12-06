interface IWasmStageRecord {
    buildId: string;
    sha256: string;
}

export function wasmStageRecordsPath(root: string): string;
export function readWasmStageRecords(root: string): Record<string, IWasmStageRecord | undefined>;
