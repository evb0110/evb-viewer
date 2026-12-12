import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PdfPageOpsNativeError } from '@node-runtime/pdfPageOpsHost';
import { createAbortError } from '@electron/utils/abort';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    resolvePdfPageOpsWasmPath: vi.fn<() => string | null>(() => '/fake/evb-pdf-page-ops.wasm'),
    runDesktopPageOpsWasm: vi.fn(),
    runDesktopQpdfWasm: vi.fn(),
}));

vi.mock('@node-runtime/pdfPageOpsHost', async (importOriginal) => {
    const original = await importOriginal<typeof import('@node-runtime/pdfPageOpsHost')>();
    return {
        ...original,
        resolvePdfPageOpsWasmPath: mocks.resolvePdfPageOpsWasmPath,
    };
});
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: mocks.runDesktopPageOpsWasm,
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: mocks.runDesktopQpdfWasm,
}));

describe('getPdfPageCount', () => {
    let tempDir = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        mocks.resolvePdfPageOpsWasmPath.mockReturnValue('/fake/evb-pdf-page-ops.wasm');
        tempDir = await mkdtemp(join(tmpdir(), 'pdf-page-count-unit-'));
    });

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, { recursive: true, force: true });
            tempDir = '';
        }
    });

    it.each([
        ['encrypted PDF', new PdfPageOpsNativeError('encrypted', 'PDF is encrypted')],
        ['corrupt xref PDF', new PdfPageOpsNativeError('corrupt-xref', 'Damaged cross-reference table')],
    ])('falls back to qpdf on %s and preserves exact page count', async (_label, pageOpsError) => {
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(pageOpsError);
        mocks.runDesktopQpdfWasm.mockResolvedValueOnce({
            stdout: '7\n',
            stderr: 'WARNING: repaired xref',
            exitCode: 3,
        });

        const { getPdfPageCount } = await import('@electron/pdf/pdfPageCount');
        await expect(getPdfPageCount(join(tempDir, 'fallback.pdf'))).resolves.toBe(7);

        expect(mocks.runDesktopPageOpsWasm).toHaveBeenCalledOnce();
        expect(mocks.runDesktopQpdfWasm).toHaveBeenCalledOnce();
    });

    it('reads the page count from the in-memory page-ops document query without qpdf or a scratch sidecar', async () => {
        mocks.runDesktopPageOpsWasm.mockResolvedValueOnce({ kind: 'document', pageCount: 9_515, hasLabels: false, hasDestinations: false });

        const { getPdfPageCount } = await import('@electron/pdf/pdfPageCount');
        await expect(getPdfPageCount(join(tempDir, 'book.pdf'))).resolves.toBe(9_515);

        expect(mocks.runDesktopPageOpsWasm).toHaveBeenCalledExactlyOnceWith(
            '/fake/evb-pdf-page-ops.wasm',
            { kind: 'readViewerData', inputPath: join(tempDir, 'book.pdf'), query: { kind: 'document' } },
            expect.objectContaining({ commandLabel: 'evb-pdf-page-ops(page-count)' }),
        );
        expect(mocks.runDesktopQpdfWasm).not.toHaveBeenCalled();
    });

    it('falls back to qpdf when the document query is unsupported', async () => {
        mocks.runDesktopPageOpsWasm.mockResolvedValueOnce({ kind: 'unsupported' });
        mocks.runDesktopQpdfWasm.mockResolvedValueOnce({ stdout: '4\n', stderr: '', exitCode: 0 });

        const { getPdfPageCount } = await import('@electron/pdf/pdfPageCount');
        await expect(getPdfPageCount(join(tempDir, 'unsupported.pdf'))).resolves.toBe(4);
        expect(mocks.runDesktopQpdfWasm).toHaveBeenCalledOnce();
    });

    it('never falls back to qpdf on abort, timeout, or unproven termination', async () => {
        const { getPdfPageCount } = await import('@electron/pdf/pdfPageCount');

        // Pre-aborted signal short-circuits immediately.
        const preAborted = new AbortController();
        preAborted.abort(createAbortError('canceled before start'));
        await expect(getPdfPageCount(join(tempDir, 'a.pdf'), { signal: preAborted.signal })).rejects.toThrow('canceled before start');
        expect(mocks.runDesktopPageOpsWasm).not.toHaveBeenCalled();
        expect(mocks.runDesktopQpdfWasm).not.toHaveBeenCalled();

        // Abort during page-ops rethrows without falling back to qpdf.
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(createAbortError('canceled mid-run'));
        await expect(getPdfPageCount(join(tempDir, 'b.pdf'))).rejects.toThrow('canceled mid-run');
        expect(mocks.runDesktopQpdfWasm).not.toHaveBeenCalled();

        // Timeout during page-ops rethrows without falling back to qpdf.
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(new Error('evb-pdf-page-ops(page-count) timed out after 120000ms'));
        await expect(getPdfPageCount(join(tempDir, 'c.pdf'))).rejects.toThrow('timed out after 120000ms');
        expect(mocks.runDesktopQpdfWasm).not.toHaveBeenCalled();

        // Unproven termination rethrows without falling back to qpdf.
        const unproven = markUnprovenNativeTermination(new Error('unproven'), 'worker did not exit');
        mocks.runDesktopPageOpsWasm.mockRejectedValueOnce(unproven);
        await expect(getPdfPageCount(join(tempDir, 'd.pdf'))).rejects.toBe(unproven);
        expect(mocks.runDesktopQpdfWasm).not.toHaveBeenCalled();
    });
});
