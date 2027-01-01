import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import type { ISearchMatchOptions } from '@contracts/search';
import { decodePdfSearchJsonOutput, encodePdfSearchWasmRequest, PDF_SEARCH_MATCH_PAGE_RESPONSE_SCHEMA } from '@contracts/searchIndexWire';
import * as v from 'valibot';

const pdfSearchWasmModule = new WebAssembly.Module(readFileSync(resolve(process.cwd(), 'public/wasm/evb-pdf-search.wasm')));
const testTextEncoder = new TextEncoder();
const testTextDecoder = new TextDecoder();

export function createPdfSearchWasmRunner() {
    const instance = new WebAssembly.Instance(pdfSearchWasmModule, {});
    const exports = instance.exports as {
        memory: WebAssembly.Memory;
        evb_pdf_search_alloc: (len: number) => number;
        evb_pdf_search_free: (ptr: number, len: number) => void;
        evb_pdf_search_run: (ptr: number, len: number) => number;
        evb_pdf_search_output_ptr: () => number;
        evb_pdf_search_output_len: () => number;
        evb_pdf_search_error_ptr: () => number;
        evb_pdf_search_error_len: () => number;
    };
    return (request: Uint8Array): Uint8Array => {
        const ptr = exports.evb_pdf_search_alloc(request.byteLength);
        try {
            new Uint8Array(exports.memory.buffer, ptr, request.byteLength).set(request);
            const status = exports.evb_pdf_search_run(ptr, request.byteLength);
            if (status !== 0) {
                const errPtr = exports.evb_pdf_search_error_ptr();
                const errLen = exports.evb_pdf_search_error_len();
                const msg = testTextDecoder.decode(new Uint8Array(exports.memory.buffer, errPtr, errLen));
                throw new Error(msg);
            }
            const outPtr = exports.evb_pdf_search_output_ptr();
            const outLen = exports.evb_pdf_search_output_len();
            return new Uint8Array(exports.memory.buffer, outPtr, outLen).slice();
        } finally {
            exports.evb_pdf_search_free(ptr, request.byteLength);
        }
    };
}

const runPdfSearchWasm = createPdfSearchWasmRunner();

/** One page's match window from the engine itself, without its worker. */
export function matchPdfSearchPageWindow(
    text: string,
    query: string,
    options: ISearchMatchOptions,
    maxMatches: number,
    resultOffset: number | 'last' = 0,
) {
    return v.parse(
        PDF_SEARCH_MATCH_PAGE_RESPONSE_SCHEMA,
        decodePdfSearchJsonOutput(
            runPdfSearchWasm(
                encodePdfSearchWasmRequest(
                    {
                        op: 'matchPage',
                        query,
                        matchCase: options.matchCase ?? false,
                        wholeWord: options.wholeWord ?? false,
                        useRegex: options.useRegex ?? false,
                        maxMatches,
                        resultOffset,
                    },
                    testTextEncoder.encode(text),
                ),
            ),
        ),
    );
}
