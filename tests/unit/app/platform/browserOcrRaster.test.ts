import { tryRenderBrowserOcrRustRaster } from '@app/platform/browser-api/browserOcrRustRaster';
import * as worker from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {
    BROWSER_OCR_ANNOTATIONS,
    BrowserOcrRasterTooLargeError,
    readBrowserOcrPageSourceDpi,
} from '@app/platform/browser-api/browserOcrRaster';
import { cast } from '@tests/helpers/cast';
import { describe, expect, it, vi } from 'vitest';

describe('browserOcrRaster source DPI queries', () => {
    it('exports include annotation policy without loading the PDF.js runtime', () => {
        expect(BROWSER_OCR_ANNOTATIONS).toBe('include');
    });

    it('delegates source DPI lookup to page.getSourceDpi without calling getOperatorList', async () => {
        const getSourceDpi = vi.fn<() => Promise<number | undefined>>().mockResolvedValueOnce(144).mockResolvedValueOnce(undefined);
        const getOperatorList = vi.fn(() => {
            throw new Error('getOperatorList must not be called');
        });
        const page = cast<Parameters<typeof readBrowserOcrPageSourceDpi>[0]>({
            getSourceDpi,
            getOperatorList,
        });

        await expect(readBrowserOcrPageSourceDpi(page)).resolves.toBe(144);
        await expect(readBrowserOcrPageSourceDpi(page)).resolves.toBeUndefined();
        expect(getSourceDpi).toHaveBeenCalledTimes(2);
        expect(getOperatorList).not.toHaveBeenCalled();
    });

    it('preserves already-physical UserUnit DPI and propagates source DPI failures', async () => {
        const physicalPage = cast<Parameters<typeof readBrowserOcrPageSourceDpi>[0]>({
            getSourceDpi: vi.fn(async () => 108),
        });
        await expect(readBrowserOcrPageSourceDpi(physicalPage)).resolves.toBe(108);

        const failingPage = cast<Parameters<typeof readBrowserOcrPageSourceDpi>[0]>({
            getSourceDpi: vi.fn(async () => {
                throw new Error('source DPI unavailable');
            }),
        });
        await expect(readBrowserOcrPageSourceDpi(failingPage)).rejects.toThrow('source DPI unavailable');
    });
});

describe('lossless browser OCR rasters', () => {
    it('checks viewport limits before dispatch, and never substitutes a worker size error for a viewport error', async () => {
        const request = vi.spyOn(worker, 'runBrowserPageOpsWorkerRequest').mockRejectedValue(new Error('source image too large'));
        const render = (width: number, height: number) =>
            tryRenderBrowserOcrRustRaster(cast({ getBlob: () => new Blob() }), 1, 150, { width, height }, new AbortController().signal);
        try {
            await expect(render(40001, 1)).rejects.toThrow(BrowserOcrRasterTooLargeError);
            await expect(render(8000, 8000)).rejects.toThrow(BrowserOcrRasterTooLargeError);
            expect(request).not.toHaveBeenCalled();
            await expect(render(1275, 1650.0000000000002)).resolves.toBeNull();
            expect(request).toHaveBeenCalledOnce();
        } finally {
            request.mockRestore();
        }
    });

    it('does not fall back to a different revision when a stale File cannot be refreshed', async () => {
        const request = vi.spyOn(worker, 'runBrowserPageOpsWorkerRequest').mockRejectedValue(new DOMException('stale', 'NotReadableError'));
        const source = { getBlob: () => new Blob(), refreshBlob: vi.fn().mockRejectedValue(new Error('revision changed')) };
        try {
            await expect(
                tryRenderBrowserOcrRustRaster(cast(source), 1, 72, { width: 2, height: 3 }, new AbortController().signal),
            ).rejects.toThrow('revision changed');
            expect(request).toHaveBeenCalledOnce();
        } finally {
            request.mockRestore();
        }
    });
});
