import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
} from '@contracts/browserPageOpsWasm.generated';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    isBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWorkerRequestMap,
    type IBrowserPageOpsWorkerResultMap,
} from '@contracts/browserPageOpsWorker';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {
    blobSource,
    callPdfPageOpsWasm,
    createWasmFailure,
    withOpenFiles,
    writeMagic,
    writeU32,
    type IPageStructureFiles,
    type IPdfPageOpsWasmExports,
} from '@app/platform/browser/pdfPageEngine';
import * as v from 'valibot';

function readJsonResponse(output: Uint8Array): unknown {
    if (output.byteLength < BYTES_HEADER.bytes) {
        return null;
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    if (view.getUint32(BYTES_HEADER.kind, true) !== RESPONSE_JSON) {
        return null;
    }
    const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
    if (dataLength !== output.byteLength - BYTES_HEADER.bytes) {
        return null;
    }
    try {
        return JSON.parse(new TextDecoder().decode(output.subarray(BYTES_HEADER.bytes))) as unknown;
    } catch {
        return null;
    }
}

/**
 * Runs Blob-backed `OP_DECRYPT_FILE`: performs an indexed trailer-only `/Encrypt`
 * check before allocating any document bytes, returning `outcome: 'opened'` with
 * zero sink allocations for plaintext inputs, or `outcome: 'rewritten'` with the
 * decrypted bytes when encrypted. Scrubs password bytes in both JS and WASM
 * memory before releasing the request allocation.
 */
export async function runBrowserDecryptFileWasm(
    tool: IPdfPageOpsWasmExports,
    payload: IBrowserPageOpsWorkerRequestMap['decrypt'],
    skipHighWaterRelease: boolean,
    onFinish: (tool: IPdfPageOpsWasmExports) => void,
): Promise<IBrowserPageOpsWorkerResultMap['decrypt'] | IBrowserPageOpsWasmFailure> {
    let sink = new Uint8Array(0);
    let sinkLength = 0;
    const files: IPageStructureFiles = {
        sources: [await blobSource(payload.source)],
        sink: {
            write(bytes, at) {
                const end = at + bytes.byteLength;
                if (end > sink.byteLength) {
                    const grown = new Uint8Array(Math.max(end, Math.max(4096, sink.byteLength * 2)));
                    grown.set(sink.subarray(0, sinkLength), 0);
                    sink = grown;
                }
                sink.set(bytes, at);
                sinkLength = Math.max(sinkLength, end);
            },
            read(into, offset) {
                if (offset < 0 || offset + into.byteLength > sinkLength) {
                    throw new Error('Decrypt read outside written output');
                }
                into.set(sink.subarray(offset, offset + into.byteLength));
            },
        },
        copy: () => Promise.reject(new Error('Decrypt copies nothing')),
    };
    const passwordBytes = payload.password.length > 0 ? new TextEncoder().encode(payload.password) : new Uint8Array();
    const request = new Uint8Array(FILE_REQUEST_HEADER.bytes + passwordBytes.byteLength);
    const view = new DataView(request.buffer);
    writeMagic(request, FILE_REQUEST_HEADER.magic);
    writeU32(view, FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES);
    writeU32(view, FILE_REQUEST_HEADER.operation, OPERATION_CODES.decryptFile);
    writeU32(view, FILE_REQUEST_HEADER.sourceCount, 1);
    writeU32(view, FILE_REQUEST_HEADER.afterPage, 0);
    writeU32(view, FILE_REQUEST_HEADER.pageCount, 0);
    request.set(passwordBytes, FILE_REQUEST_HEADER.bytes);
    const passwordLength = passwordBytes.byteLength;
    passwordBytes.fill(0);
    try {
        const called = await withOpenFiles(files, async (open) =>
            callPdfPageOpsWasm(tool, request, {
                afterRun: () => {
                    if (open.error !== undefined) {
                        throw open.error;
                    }
                },
                ...(passwordLength > 0
                    ? {
                          scrubRange: {
                              offset: FILE_REQUEST_HEADER.bytes,
                              length: passwordLength,
                          },
                      }
                    : {}),
                ...(skipHighWaterRelease ? {skipHighWaterRelease: true} : {}),
            }),
        );
        if (called.status === 'failed') {
            return called;
        }
        const raw = readJsonResponse(called.output);
        if (typeof raw !== 'object' || raw === null) {
            return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
        }
        const candidate =
            'outcome' in raw && raw.outcome === 'rewritten'
                ? {
                      ...raw,
                      data: toTransferableUint8Array(sink.slice(0, sinkLength)),
                  }
                : raw;
        const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.decrypt, candidate, {abortEarly: true});
        return parsed.success && !isBrowserPageOpsWasmFailure(parsed.output)
            ? parsed.output
            : createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    } finally {
        request.fill(0, FILE_REQUEST_HEADER.bytes);
        onFinish(tool);
    }
}
