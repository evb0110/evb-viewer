import {
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    U32_BYTES,
} from '@contracts/browserPageOpsWasm.generated';
import { PdfPageOpsNativeError } from '@node-runtime/pdfPageOpsHost';
import type { IHostIoContext, IPdfPageOpsWasmRunner } from '@node-runtime/pdfPageOpsWasmRunner';

type TRasterCapabilityRunner = Pick<IPdfPageOpsWasmRunner, 'runFileRequest'>;

const textEncoder = new TextEncoder();
const requestMagicBytes = textEncoder.encode(REQUEST_MAGIC);
const SESSION_CLOSE_AFTER_PAGE = 0x7fff_fffd;

function encodeZeroSourceCapabilityProbe(operation: number, afterPage = 0, tail?: Uint8Array): Uint8Array {
    const tailBytes = tail ?? new Uint8Array(0);
    const buffer = new Uint8Array(FILE_REQUEST_HEADER.bytes + tailBytes.byteLength);
    const view = new DataView(buffer.buffer);
    buffer.set(requestMagicBytes, FILE_REQUEST_HEADER.magic);
    view.setUint32(FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES, true);
    view.setUint32(FILE_REQUEST_HEADER.operation, operation, true);
    view.setUint32(FILE_REQUEST_HEADER.sourceCount, 0, true);
    view.setUint32(FILE_REQUEST_HEADER.afterPage, afterPage, true);
    view.setUint32(FILE_REQUEST_HEADER.pageCount, 0, true);
    if (tailBytes.byteLength > 0) {
        buffer.set(tailBytes, FILE_REQUEST_HEADER.bytes);
    }
    return buffer;
}

function createEmptyIo(): IHostIoContext {
    return {
        sources: [],
        extraOpenOrder: [],
        sink: null,
        memory: null,
    };
}

async function assertArgumentCheckWitness(runner: TRasterCapabilityRunner, symbol: keyof typeof OPERATION_CODES, marker: string) {
    try {
        await runner.runFileRequest(encodeZeroSourceCapabilityProbe(OPERATION_CODES[symbol]), createEmptyIo());
    } catch (error) {
        if (error instanceof PdfPageOpsNativeError && error.code === 'invalid-request' && error.message.includes(marker)) {
            return;
        }
        throw new Error(`PageOps raster witness ${symbol} did not reach the ${marker} argument check`, { cause: error });
    }
    throw new Error(`PageOps raster witness ${symbol} accepted a zero-source request`);
}

/**
 * Proves one PageOps runner dispatches the three Scan Cleanup raster
 * operations: a zero-source `inspectScanCleanupPdfFile` session close returns a
 * response, and zero-source `extractMrcLayerFile` / `extractMrcDecodedFile`
 * calls reach their own argument checks. Throws naming the failed symbol.
 * The caller owns the runner and disposes it.
 */
export async function assertPdfPageOpsRasterCapabilities(runner: TRasterCapabilityRunner): Promise<void> {
    let inspectOutput: Uint8Array;
    try {
        inspectOutput = await runner.runFileRequest(
            encodeZeroSourceCapabilityProbe(
                OPERATION_CODES.inspectScanCleanupPdfFile,
                SESSION_CLOSE_AFTER_PAGE,
                textEncoder.encode('close'),
            ),
            createEmptyIo(),
        );
    } catch (error) {
        throw new Error('PageOps raster witness inspectScanCleanupPdfFile failed to close a zero-source session', { cause: error });
    }
    if (inspectOutput.byteLength < U32_BYTES) {
        throw new Error(`PageOps raster witness inspectScanCleanupPdfFile returned ${String(inspectOutput.byteLength)} bytes`);
    }
    await assertArgumentCheckWitness(runner, 'extractMrcLayerFile', 'extract-mrc-layer');
    await assertArgumentCheckWitness(runner, 'extractMrcDecodedFile', 'extract-mrc-decoded');
}
