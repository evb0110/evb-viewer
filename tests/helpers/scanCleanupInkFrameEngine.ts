import {
    decodeScanCleanupWasmReduceInkPriorResult,
    decodeScanCleanupWasmSampleInkResult,
    encodeScanCleanupWasmReduceInkPriorRequest,
    encodeScanCleanupWasmSampleInkRequest,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import type {IScanCleanupInkEngine} from '@contracts/scan-cleanup/scanCleanupInkCalibration';

/** The calibration engine over raw request frames, as an in-process WASM instance runs them. */
export function createScanCleanupInkFrameEngine(
    runEngine: (requestFrame: Uint8Array<ArrayBuffer>) => Promise<Uint8Array> | Uint8Array,
): IScanCleanupInkEngine {
    return {
        sampleInk: async (request) =>
            decodeScanCleanupWasmSampleInkResult(await runEngine(encodeScanCleanupWasmSampleInkRequest(request))).sample,
        reduceInkPrior: async (request) =>
            decodeScanCleanupWasmReduceInkPriorResult(await runEngine(encodeScanCleanupWasmReduceInkPriorRequest(request)))
                .documentInkPrior,
    };
}
