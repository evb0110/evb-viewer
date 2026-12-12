import { readFileSync } from 'node:fs';
import { join } from 'node:path';

/** @typedef {{buildId: string, sha256: string}} IWasmStageRecord */

/** @param {string} root */
export const wasmStageRecordsPath = (root) => join(root, '.tmp', 'wasm-build-ids.json');

/** @param {string} root @returns {Record<string, IWasmStageRecord | undefined>} */
export function readWasmStageRecords(root) {
    try {
        return JSON.parse(readFileSync(wasmStageRecordsPath(root), 'utf8')) ?? {};
    } catch {
        return {};
    }
}
