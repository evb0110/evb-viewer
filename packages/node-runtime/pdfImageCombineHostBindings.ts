import {WASM_REQUEST_ALLOCATION_ABI_VERSION} from '@contracts/getCheckedWasmMemoryView';
import type {TNativeErrorCode} from '@contracts/nativeErrors';
import type {TPdfImageCombineProgress} from '@contracts/pdfImageCombineProgress';
import {PDF_IMAGE_COMBINE_HOST_ABI_VERSION, PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} from '@contracts/pdfImageCombineHostAbi';

export class PdfImageCombineHostNativeError extends Error {
    readonly code: TNativeErrorCode;
    readonly cancelled: boolean;
    readonly errnoCode?: string | undefined;

    constructor(code: TNativeErrorCode, message: string, cancelled = false, errnoCode?: string) {
        super(message);
        this.name = 'PdfImageCombineHostNativeError';
        this.code = code;
        this.cancelled = cancelled;
        if (errnoCode !== undefined) {
            this.errnoCode = errnoCode;
        }
    }
}

export interface IPdfImageCombineHostWasmExports {
    memory: WebAssembly.Memory;
    alloc(byteLength: number): number;
    free(pointer: number, byteLength: number): void;
    buildPdfHost(pointer: number, byteLength: number): number;
    outputPtr(): number;
    outputLen(): number;
    errorPtr(): number;
    errorLen(): number;
}

function isWasmFn(value: WebAssembly.ExportValue | undefined): value is (...args: number[]) => number {
    return typeof value === 'function';
}

export function readHostExports(exports: WebAssembly.Exports): IPdfImageCombineHostWasmExports {
    const memory = exports.memory;
    const allocAbiVersion = exports.evb_wasm_request_allocation_abi_version;
    const hostAbiVersion = exports.evb_pdf_image_combine_host_abi_version;
    const alloc = exports.evb_pdf_image_combine_alloc;
    const free = exports.evb_pdf_image_combine_free;
    const buildPdfHost = exports.evb_pdf_image_combine_build_pdf_host;
    const outputPtr = exports.evb_pdf_image_combine_output_ptr;
    const outputLen = exports.evb_pdf_image_combine_output_len;
    const errorPtr = exports.evb_pdf_image_combine_error_ptr;
    const errorLen = exports.evb_pdf_image_combine_error_len;
    if (
        !(memory instanceof WebAssembly.Memory) ||
        !isWasmFn(allocAbiVersion) ||
        allocAbiVersion() !== WASM_REQUEST_ALLOCATION_ABI_VERSION ||
        !isWasmFn(hostAbiVersion) ||
        hostAbiVersion() !== PDF_IMAGE_COMBINE_HOST_ABI_VERSION ||
        !isWasmFn(alloc) ||
        !isWasmFn(free) ||
        !isWasmFn(buildPdfHost) ||
        !isWasmFn(outputPtr) ||
        !isWasmFn(outputLen) ||
        !isWasmFn(errorPtr) ||
        !isWasmFn(errorLen)
    ) {
        throw new PdfImageCombineHostNativeError(
            'native-failure',
            `${PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} does not match this version of the app`,
        );
    }
    return {
        memory,
        alloc,
        free,
        buildPdfHost,
        outputPtr,
        outputLen,
        errorPtr,
        errorLen,
    };
}

export function imageCombineProgress(processed: number, total: number, startedAtMs: number): TPdfImageCombineProgress {
    const elapsedMs = Math.max(0, Date.now() - startedAtMs);
    return {
        processed,
        total,
        percent: Math.min(100, Math.max(0, (processed / total) * 100)),
        elapsedMs,
        estimatedRemainingMs: processed >= total ? 0 : processed > 0 ? Math.round((elapsedMs / processed) * (total - processed)) : null,
    };
}
