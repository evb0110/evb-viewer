import { readFile } from 'node:fs/promises';
import { PDFDocument } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES } from '@contracts/browserPageOpsLimits';
import { OPERATION_CODES } from '@contracts/browserPageOpsWasm.generated';
import { createBoundedMemorySink, runScanCleanupPageOpsFile } from '@app/platform/browser/pdfPageEngine';
import { SparseBlob, SparseSyncAccessHandle, stubFileReaderSync } from '@tests/helpers/browserStoreFakes';
import { SCAN_CLEANUP_LOAD_BUDGET, SCAN_CLEANUP_OVERLAY, scanCleanupLosslessFixture } from '@tests/helpers/scanCleanupLosslessFixture';

function sourceFixture(options?: Parameters<typeof scanCleanupLosslessFixture>[0]) {
    const { size, segments } = scanCleanupLosslessFixture(options);
    const source = new SparseBlob(size, segments);
    const readWhole = vi.spyOn(source, 'arrayBuffer').mockRejectedValue(new Error('Source must be read by range'));
    return { source, readWhole };
}

function sparseSink() {
    const handle = new SparseSyncAccessHandle();
    return {
        handle,
        write: (bytes: Uint8Array, at: number) => handle.write(bytes, { at }),
        read: (bytes: Uint8Array, at: number) => handle.read(bytes, { at }),
        finish: () => undefined,
        close: () => handle.close(),
    };
}

describe('Lossless Scan Cleanup page operations in real WASM', () => {
    beforeAll(async () => {
        const wasm = await readFile('public/wasm/evb-pdf-page-ops.wasm');
        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('fetch', async () => new Response(new Uint8Array(wasm), { headers: { 'content-type': 'application/wasm' } }));
        stubFileReaderSync();
    });

    afterAll(() => vi.unstubAllGlobals());

    it.each([true, false])('appends over a small target with a >512 MiB source (copy text: %s)', async (withText) => {
        const { source, readWhole } = sourceFixture({ padding: SCAN_CLEANUP_LOAD_BUDGET, withText });
        const { source: target, readWhole: readTarget } = sourceFixture({ withText: false });
        const sink = sparseSink();
        const instructions = withText
            ? SCAN_CLEANUP_OVERLAY
            : {
                  pages: SCAN_CLEANUP_OVERLAY.pages.map((page) => ({ ...page, linkOnly: true })),
              };
        const result = await runScanCleanupPageOpsFile(OPERATION_CODES.overlayTextFile, [target, source], instructions, sink);

        expect(result).toMatchObject({ appendedTo: target.size, pageCount: 1, length: target.size + sink.handle.size });
        expect(sink.handle.size === 0).toBe(!withText);
        expect(sink.handle.size).toBeLessThan(16 * 1024);
        const output = await PDFDocument.load(Buffer.concat([target.read(), sink.handle.content()]));
        expect(output.getPageCount()).toBe(1);
        expect(readWhole).not.toHaveBeenCalled();
        expect(readTarget).not.toHaveBeenCalled();
    });

    it('refuses a memory-sink write past the real worker ceiling before growing its buffer', () => {
        const sink = createBoundedMemorySink(BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, 'The scan cleanup output');
        try {
            sink.write(new Uint8Array([37, 80, 68, 70]), 0);
            expect(() => sink.write(new Uint8Array([1]), BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES)).toThrow(
                `The scan cleanup output exceeds the in-memory output ceiling of ${BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES} bytes`,
            );
            expect(sink.finish(4)).toEqual(new Uint8Array([37, 80, 68, 70]));
        } finally {
            sink.close();
        }
    });
});
