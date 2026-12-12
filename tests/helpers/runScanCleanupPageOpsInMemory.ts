import type { TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { OPERATION_CODES } from '@contracts/browserPageOpsWasm.generated';
import { BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES } from '@contracts/browserPageOpsLimits';
import { createBoundedMemorySink, runScanCleanupPageOpsFile } from '@app/platform/browser/pdfPageEngine';
import { SyncReadableBlob } from './browserStoreFakes';

/** Runs the file-backed writers on real WASM when a suite replaces the worker transport with direct calls. */
export async function runScanCleanupPageOpsInMemory(
    type: 'splitPagesFile' | 'overlayTextFile',
    payload: Record<string, unknown>,
    observe?: TObserveWasmIdentity,
) {
    if (payload.output !== null) {
        throw new Error('Expected the Node test document store to have no OPFS output path');
    }
    const sources = await Promise.all(
        (type === 'splitPagesFile' ? [payload.source] : [payload.target, payload.source]).map(async (blob) => {
            if (!(blob instanceof Blob)) {
                throw new TypeError('Expected a file-backed page operation source');
            }
            // Only test scratch Blobs need adapting to Node's FileReaderSync stand-in.
            return blob instanceof SyncReadableBlob ? blob : new SyncReadableBlob(new Uint8Array(await blob.arrayBuffer()));
        }),
    );
    const sink = createBoundedMemorySink(BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES);
    try {
        const result = await runScanCleanupPageOpsFile(OPERATION_CODES[type], sources, payload.instructions, sink, observe);
        if ('status' in result) {
            return result;
        }
        const data = sink.finish(result.length - result.appendedTo);
        return { status: 'written', ...result, data };
    } finally {
        sink.close();
    }
}
