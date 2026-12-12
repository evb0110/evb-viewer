import type { ITransferProducer } from './wasm-transfer.mjs';

export function promoteCiBrowserWasm(root: string, destination: string): Promise<{ producer: ITransferProducer }>;
