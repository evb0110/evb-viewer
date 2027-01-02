import { afterEach, expect, it, vi } from 'vitest';
import {
    BrowserOcrModelError,
    ensureBrowserOcrModel,
    hasInstalledOcrModel,
    readCachedOcrModel,
    repairAndroidOcrModel,
} from '@app/platform/browser-api/browserOcrModels';
import { getOcrModelDownloadUrl, OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';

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

it('completes migration when Cache Storage cleanup fails after native install succeeds', async () => {
    const bytes = new Uint8Array(OCR_LANGUAGE_MODEL_BYTES.eng);
    const cache = {
        match: async () => new Response(bytes),
        delete: vi.fn().mockRejectedValue(new Error('Cache Storage locked')),
    };
    vi.stubGlobal('caches', { has: async () => true, open: async () => cache });
    vi.stubGlobal('fetch', async () => new Response(null, { status: 404 }));
    transfer.mockResolvedValueOnce(undefined);

    await expect(ensureBrowserOcrModel('eng')).resolves.toBeUndefined();
    expect(transfer).toHaveBeenCalledOnce();
    expect(cache.delete).toHaveBeenCalledOnce();
});

it('rejects a truncated native OCR model read as a retryable model error', async () => {
    vi.stubGlobal('fetch', async () => new Response(new Uint8Array(128), { status: 200 }));
    await expect(readCachedOcrModel('eng')).rejects.toMatchObject({
        name: BrowserOcrModelError.name,
        retryable: true,
    });
});

it('uses HEAD without Range for OCR panel presence checks while keeping Range GET for verified checks', async () => {
    const calls: Array<{ url: string; method: string | undefined; range: string | null }> = [];
    vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
        calls.push({ url, method: init?.method, range: new Headers(init?.headers).get('Range') });
        return new Response(null, { status: init?.method === 'HEAD' ? 200 : 206 });
    });

    await expect(hasInstalledOcrModel('eng')).resolves.toBe(true);
    await ensureBrowserOcrModel('eng');
    expect(calls).toEqual([
        { url: '/_evb/models/eng.traineddata', method: 'HEAD', range: null },
        { url: '/_evb/models/eng.traineddata', method: undefined, range: 'bytes=0-0' },
    ]);
});

it('repairs a damaged native OCR model once, skips download if already valid, and rejects if still damaged after install', async () => {
    const pinned = new Uint8Array(OCR_LANGUAGE_MODEL_BYTES.eng);
    const downloadUrl = getOcrModelDownloadUrl('eng');
    let valid = false;
    let downloads = 0;

    vi.stubGlobal('caches', { has: async () => false });
    vi.stubGlobal('fetch', async (url: string) => {
        if (url === '/_evb/models/eng.traineddata') {
            return new Response(null, { status: valid ? 206 : 404 });
        }
        expect(url).toBe(downloadUrl);
        downloads += 1;
        return new Response(pinned.slice());
    });
    transfer.mockImplementationOnce(async () => {
        valid = true;
    });

    await repairAndroidOcrModel('eng');
    expect(downloads).toBe(1);
    expect(transfer).toHaveBeenCalledTimes(1);

    // Already verified native copy needs no second download.
    await repairAndroidOcrModel('eng');
    expect(downloads).toBe(1);
    expect(transfer).toHaveBeenCalledTimes(1);

    // If the installed copy still fails verification after repair, reject once without looping.
    valid = false;
    transfer.mockResolvedValueOnce(undefined);
    await expect(repairAndroidOcrModel('eng')).rejects.toMatchObject({
        name: BrowserOcrModelError.name,
        retryable: true,
    });
    expect(downloads).toBe(2);
    expect(transfer).toHaveBeenCalledTimes(2);
});
