import { afterEach, expect, it, vi } from 'vitest';
import { ensureBrowserOcrModel } from '@app/platform/browser-api/browserOcrModels';
import { OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';

const transfer = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/androidShell', () => ({ isInstalledAndroidApp: () => true }));
vi.mock('@app/platform/browser/browserStagedArtifact', () => ({ sha256Hex: async () => OCR_LANGUAGE_MODEL_SHA256.eng }));
vi.mock('@app/platform/android/androidDocumentTransport', () => ({
    sendDocument: transfer,
    blobChunks: (blob: Blob) => blob,
}));

afterEach(() => {
    vi.unstubAllGlobals();
    vi.resetAllMocks();
});

it('keeps a downloaded WebView model until its native import succeeds, then reuses that copy offline', async () => {
    const bytes = new Uint8Array(OCR_LANGUAGE_MODEL_BYTES.eng);
    const remove = vi.fn();
    const cache = { match: async () => new Response(bytes), delete: remove };
    vi.stubGlobal('caches', { has: async () => true, open: async () => cache });
    let installed = false;
    vi.stubGlobal('fetch', async (url: string) => {
        expect(url).toBe('/_evb/models/eng.traineddata');
        return new Response(null, { status: installed ? 206 : 404 });
    });
    transfer.mockRejectedValueOnce(new Error('Import failed')).mockImplementationOnce(async (purpose, code, mime, size, model: Blob) => {
        expect([purpose, code, mime, size, model.size]).toEqual([
            'ocr-model',
            'eng',
            'application/octet-stream',
            bytes.length,
            bytes.length,
        ]);
        installed = true;
    });
    await expect(ensureBrowserOcrModel('eng')).rejects.toThrow('Import failed');
    expect(remove).not.toHaveBeenCalled();
    await ensureBrowserOcrModel('eng');
    expect(remove).toHaveBeenCalledOnce();
    await ensureBrowserOcrModel('eng');
    expect(transfer).toHaveBeenCalledTimes(2);
});
