import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { tryRunBrowserPageOpsWithWasm, isBrowserPageOpsWasmFailure } from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';

const NativeWebAssembly = WebAssembly;

const state = vi.hoisted(() => ({
    sourceBytes: new Uint8Array(),
}));

vi.mock('@app/platform/browserDocumentStore', () => ({
    browserDocumentStore: {
        readableRevision: async () => ({ blob: new Blob([state.sourceBytes as Uint8Array<ArrayBuffer>]), token: 'rev-1' }),
        assertDocumentRevisionCurrent: async () => undefined,
    },
}));

const unsignedConformance = vi.hoisted(() => ({
    isSigned: false,
    isEncrypted: false,
    isTagged: false,
    hasAcroForm: false,
    hasXfa: false,
    pdfaLevel: null,
    pdfaMetadataReason: 'absent',
}));

vi.mock('@app/platform/browser-api/browserPdfValidation', () => ({
    analyzeBrowserPdfConformance: async () => unsignedConformance,
}));

async function runWasmRead<K extends 'readPageSizes' | 'inspectPdfOptimize'>(type: K, source: Blob) {
    const result = await tryRunBrowserPageOpsWithWasm(type, { source });
    if (isBrowserPageOpsWasmFailure(result)) {
        throw new Error(result.error.message);
    }
    return result;
}

vi.mock('@app/platform/browser-api/browserPageOpsCore', () => ({
    inspectPdfOptimize: (source: Blob) => runWasmRead('inspectPdfOptimize', source),
}));

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

describe('optimizeBrowserPdfAsCopy preflight', () => {
    beforeEach(async () => {
        vi.clearAllMocks();
        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('WebAssembly', NativeWebAssembly);
        const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(toArrayBuffer(wasmBytes))),
        );
    });

    it('inspects a document by range for choosing a preset', async () => {
        state.sourceBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const { inspectBrowserPdfForOptimization } = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');

        const inspection = await inspectBrowserPdfForOptimization(requireDocumentRef('/browser/source.pdf'));

        expect(inspection.fileBytes).toBe(state.sourceBytes.byteLength);
        expect(inspection.pageCount).toBe(1);
        expect(inspection.samplePageNumber).toBe(1);
        expect(inspection.imageSummary.imageCount).toBeGreaterThan(0);
        expect(inspection.bytesBreakdown.jpegImages).toBeGreaterThan(0);
        expect('format' in inspection).toBe(false);
    });
});
