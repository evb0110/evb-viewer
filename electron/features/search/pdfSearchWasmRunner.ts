import { resolveEffectiveHostTotalRamBytes } from '@node-runtime/resolveEffectiveHostTotalRamBytes';
import { loadVerifiedWasmModule } from '@node-runtime/verifiedWasmLoader';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import {
    PDF_SEARCH_WASM_EXPORT_PREFIX,
    PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
    PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
} from '@contracts/searchIndexWire';
import { PdfSearchNativeError } from '@electron/features/search/pdfSearchNativeError';
import { resolvePdfSearchWasmPath } from '@electron/features/search/pdfSearchWasmArtifact';
import {
    callNativeWasmToolWithRecovery,
    exceedsNativeWasmHighWater,
    instantiateNativeWasmTool,
    type INativeWasmCallRecovery,
    type INativeWasmTool,
} from '@wasm-runtime/nativeWasmTool';
import type { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';

export { PdfSearchNativeError } from '@electron/features/search/pdfSearchNativeError';

const MIB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MIB;
const PDF_SEARCH_WASM_TOOL = {
    prefix: PDF_SEARCH_WASM_EXPORT_PREFIX,
    runExport: 'run',
    label: 'evb-pdf-search',
    maxRequestBytes: PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
    maxOutputBytes: PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
};

export function defaultDesktopWasmHighWaterBytes() {
    return resolveEffectiveHostTotalRamBytes() > FOUR_GIB ? 256 * MIB : 128 * MIB;
}

/**
 * Reusable single-threaded runner over one compiled `evb-pdf-search.wasm`
 * module. Drops its instance whenever linear memory grows past the high-water
 * mark or after a trap/panic so V8 can reclaim linear memory.
 */
export function createPdfSearchWasmRunner(wasmModule: WebAssembly.Module, options: { highWaterBytes?: number } = {}) {
    const highWaterBytes = options.highWaterBytes ?? defaultDesktopWasmHighWaterBytes();
    let tool: INativeWasmTool | null = null;
    let generation = 0;
    let requestPeakLinearBytes = 0;
    let telemetry: WasmJobCollector | null = null;

    function sampleLinearMemory() {
        requestPeakLinearBytes = Math.max(requestPeakLinearBytes, tool?.memory.buffer.byteLength ?? 0);
    }

    function getTool() {
        if (tool === null) {
            telemetry?.begin('instantiateMs');
            try {
                tool = instantiateNativeWasmTool(wasmModule, PDF_SEARCH_WASM_TOOL);
            } finally {
                telemetry?.end('instantiateMs');
            }
            if (tool !== null) {
                generation += 1;
            }
        }
        if (tool === null) {
            throw new PdfSearchNativeError('native-failure', 'evb-pdf-search.wasm does not match this version of the app');
        }
        sampleLinearMemory();
        return tool;
    }

    function dispose() {
        sampleLinearMemory();
        tool = null;
    }

    const recovery: INativeWasmCallRecovery = {
        onAllocationFailure: dispose,
        onRunError(error) {
            const trapped = error instanceof WebAssembly.RuntimeError;
            if (trapped) {
                telemetry?.recordTrap(error);
            }
            dispose();
            throw new PdfSearchNativeError(trapped ? 'panic' : 'native-failure', error instanceof Error ? error.message : String(error));
        },
        onFreeError: dispose,
    };

    function run(request: Uint8Array): Uint8Array<ArrayBuffer> {
        const byteLength = request.byteLength;
        if (byteLength === 0 || byteLength > PDF_SEARCH_WASM_MAX_REQUEST_BYTES) {
            throw new PdfSearchNativeError('too-large', 'evb-pdf-search request exceeds the admission ceiling');
        }
        const active = getTool();
        let outcome: ReturnType<typeof callNativeWasmToolWithRecovery>;
        try {
            outcome = callNativeWasmToolWithRecovery(active, PDF_SEARCH_WASM_TOOL, request, recovery);
        } finally {
            requestPeakLinearBytes = Math.max(requestPeakLinearBytes, active.memory.buffer.byteLength);
        }
        if ((outcome.status === 'failed' && outcome.error.code === 'panic') || exceedsNativeWasmHighWater(active.memory, highWaterBytes)) {
            dispose();
        }
        if (outcome.status === 'failed') {
            throw new PdfSearchNativeError(outcome.error.code, outcome.error.message);
        }
        return outcome.output;
    }

    return {
        run,
        dispose,
        memoryBytes: () => tool?.memory.buffer.byteLength ?? 0,
        /** Starts one request's memory sample and local telemetry; the peak restarts at the held capacity. */
        beginRequest(collector: WasmJobCollector | null) {
            telemetry = collector;
            requestPeakLinearBytes = tool?.memory.buffer.byteLength ?? 0;
        },
        /** Ends the request: detaches its telemetry and reads its memory sample. */
        finishRequest(): IWasmLinearMemorySample {
            telemetry = null;
            const retainedLinearBytes = tool?.memory.buffer.byteLength ?? 0;
            return {
                peakLinearBytes: Math.max(requestPeakLinearBytes, retainedLinearBytes),
                retainedLinearBytes,
                generation,
                scope: 'search',
            };
        },
    };
}

export async function loadPdfSearchWasmModule(wasmPath?: string, expectedSha256?: string): Promise<WebAssembly.Module> {
    const { module } = await loadVerifiedWasmModule({
        role: 'search',
        filePath: wasmPath ?? resolvePdfSearchWasmPath(),
        expectedSha256,
        cache: wasmPath === undefined,
    });
    return module;
}
