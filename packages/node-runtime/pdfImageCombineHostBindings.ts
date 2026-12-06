import {admitNativeWasmTool, type INativeWasmStandardExports} from '@contracts/admitNativeWasmTool';
import {getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope, type TNativeErrorCode} from '@contracts/nativeErrors';
import type {TPdfImageCombineProgress} from '@contracts/pdfImageCombineProgress';
import {PDF_IMAGE_COMBINE_HOST_ABI_VERSION, PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} from '@contracts/pdfImageCombineHostAbi';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';

const textDecoder = new TextDecoder();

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

export function instantiateImageCombineHost(module: WebAssembly.Module, imports: WebAssembly.Imports): INativeWasmStandardExports {
    const {exports} = new WebAssembly.Instance(module, imports);
    const admitted = admitNativeWasmTool(exports, {
        prefix: 'evb_pdf_image_combine',
        runExport: 'build_pdf_host',
        abiVersion: {export: 'evb_pdf_image_combine_host_abi_version', version: PDF_IMAGE_COMBINE_HOST_ABI_VERSION},
    });
    if (!admitted.ok) {
        throw new PdfImageCombineHostNativeError(
            'native-failure',
            `${PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} does not match this version of the app: ${admitted.reason}`,
        );
    }
    return admitted.tool;
}

export function readHostErrorEnvelope(tool: INativeWasmStandardExports, resultCode: number): INativeErrorEnvelope {
    const length = tool.errorLen();
    const encoded =
        length === 0
            ? null
            : textDecoder.decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, 'evb-pdf-image-combine-host').slice());
    return (
        decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, {allowBareJsonString: true}) ?? {
            code: 'native-failure',
            message: encoded ?? `evb-pdf-image-combine-host failed with result code ${resultCode}`,
        }
    );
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
