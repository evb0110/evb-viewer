import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PDF_PAGE_IMAGE_MAX_PIXELS } from '@contracts/pdfPageImage';

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

function decodedReport(overrides: Record<string, unknown> = {}) {
    return {
        status: 'decoded',
        format: 'rgba8',
        width: 2,
        height: 2,
        byteLength: 16,
        isMask: false,
        hasAlpha: false,
        interpolate: false,
        compatibility: 'exact',
        ...overrides,
    };
}

function imageEngineResult(data: unknown, pixels: Uint8Array | null, pageCount = pixels ? 1 : 0) {
    return {
        output: pixels ? new Blob([pixels as Uint8Array<ArrayBuffer>]) : null,
        report: { pageCount, bytes: pixels?.byteLength ?? 0, data, appended: false },
    };
}

describe('browserPageOps decodePageImage engine transport', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        engineRun.mockReset();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('dispatches decodePageImageFile with pageNumber, resource, and maxPixels and decodes RGBA pixels from output Blob', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n')]);
        const rgba = Uint8Array.from({ length: 24 }, (_, index) => (index * 11) & 0xff);
        engineRun.mockResolvedValueOnce(
            imageEngineResult(decodedReport({ width: 3, height: 2, byteLength: 24, compatibility: 'near' }), rgba),
        );

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { pageNumber: 5, resource: 'Im0', width: 3, height: 2 },
        });

        expect(result).toEqual({ pixels: rgba });
        if ('pixels' in result && result.pixels !== null) {
            expect(result.pixels.byteOffset).toBe(0);
            expect(result.pixels.byteLength).toBe(result.pixels.buffer.byteLength);
        }
        expect(engineRun).toHaveBeenCalledExactlyOnceWith(
            {
                kind: 'pdf-operation',
                options: { operation: 'decodePageImageFile', afterPage: 0, payload: { pageNumber: 5, resource: 'Im0', maxPixels: 6 } },
            },
            [source],
            undefined,
        );
    });

    it('forwards targetWidth and targetHeight and validates downsampled RGBA dimensions', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n')]);
        const downsampled = Uint8Array.from({ length: 32 * 16 * 4 }, (_, index) => (index * 7) & 0xff);
        const fullSize = new Uint8Array(128 * 64 * 4).fill(0x55);
        engineRun
            .mockResolvedValueOnce(
                imageEngineResult(decodedReport({ width: 32, height: 16, byteLength: downsampled.byteLength }), downsampled),
            )
            .mockResolvedValueOnce(imageEngineResult(decodedReport({ width: 128, height: 64, byteLength: fullSize.byteLength }), fullSize));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const request = { pageNumber: 1, resource: 'Im0', width: 128, height: 64, targetWidth: 32, targetHeight: 16 };

        await expect(tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).resolves.toEqual({
            pixels: downsampled,
        });
        expect(engineRun).toHaveBeenCalledWith(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'decodePageImageFile',
                    afterPage: 0,
                    payload: { pageNumber: 1, resource: 'Im0', maxPixels: 128 * 64, targetWidth: 32, targetHeight: 16 },
                },
            },
            [source],
            undefined,
        );

        // Full-size output when downsampled dimensions were requested must be rejected as malformed.
        await expect(tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).resolves.toEqual({
            status: 'failed',
            error: { code: 'invalid-request', message: 'Document engine returned malformed output' },
        });
    });

    it('accepts exact and near compatibility, explicit unsupported with empty output, and preserves native failures', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        const exactPixels = Uint8Array.from({ length: 16 }, (_, i) => i + 1);
        const nearPixels = Uint8Array.from({ length: 16 }, (_, i) => 255 - i);
        engineRun
            .mockResolvedValueOnce(imageEngineResult(decodedReport({ compatibility: 'exact' }), exactPixels))
            .mockResolvedValueOnce(
                imageEngineResult(decodedReport({ compatibility: 'near', isMask: true, hasAlpha: true, interpolate: true }), nearPixels),
            )
            .mockResolvedValueOnce(imageEngineResult({ status: 'unsupported', reason: 'jbig2 symbol dictionary' }, null))
            .mockRejectedValueOnce(Object.assign(new Error('viewer image exceeds the requested pixel budget'), { code: 'too-large' }));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const request = { pageNumber: 1, resource: 'Im1', width: 2, height: 2 };

        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({ pixels: exactPixels });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({ pixels: nearPixels });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({ pixels: null });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({
            status: 'failed',
            error: { code: 'too-large', message: 'viewer image exceeds the requested pixel budget' },
        });
    });

    it('rejects invalid requests, malformed reports, dimension/byte mismatches, and non-zero unsupported payloads', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        const fullPixels = new Uint8Array(32).fill(0xaa);
        const partialPixels = new Uint8Array(16).fill(0xbb);

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        // Invalid request rejected before calling the engine.
        expect(
            await tryRunBrowserPageOpsWithWasm('decodePageImage', {
                source,
                request: { pageNumber: 1, resource: 'Im0', width: 4097, height: Math.ceil(PDF_PAGE_IMAGE_MAX_PIXELS / 4096) },
            }),
        ).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });
        expect(engineRun).not.toHaveBeenCalled();

        const badResponses = [
            // Unsupported with stray non-empty output Blob
            imageEngineResult({ status: 'unsupported', reason: 'wrote stray bytes' }, new Uint8Array([1, 2, 3, 4]), 1),
            // Transposed dimensions (2x4 instead of 4x2)
            imageEngineResult(decodedReport({ width: 2, height: 4, byteLength: 32 }), fullPixels),
            // Report byteLength mismatch
            imageEngineResult(decodedReport({ width: 4, height: 2, byteLength: 28 }), fullPixels),
            // Output Blob shorter than expected
            imageEngineResult(decodedReport({ width: 4, height: 2, byteLength: 32 }), partialPixels),
            // Missing output Blob on decoded
            imageEngineResult(decodedReport({ width: 4, height: 2, byteLength: 32 }), null),
            // Non-rgba8 format
            imageEngineResult(decodedReport({ width: 4, height: 2, byteLength: 32, format: 'rgb8' }), fullPixels),
            // Unknown compatibility
            imageEngineResult(decodedReport({ width: 4, height: 2, byteLength: 32, compatibility: 'approx' }), fullPixels),
            // Null report data
            imageEngineResult(null, fullPixels),
        ];
        for (const response of badResponses) {
            engineRun.mockResolvedValueOnce(response);
            expect(
                await tryRunBrowserPageOpsWithWasm('decodePageImage', {
                    source,
                    request: { pageNumber: 1, resource: 'Im0', width: 4, height: 2 },
                }),
            ).toEqual({
                status: 'failed',
                error: { code: 'invalid-request', message: 'Document engine returned malformed output' },
            });
        }
    });
});
