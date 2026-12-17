import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createCombinedPdfFromPaths } from '@app/platform/browser-api/createCombinedPdfFromPaths';
import { PdfCombineCapabilityError } from '@contracts/pdfCombineErrors';

const browserDocumentStoreMock = vi.hoisted(() => ({
    readableBlob: vi.fn(async () => new Blob()),
    getDocumentRevision: vi.fn(async () => ({ token: 'revision' })),
    rewrite: vi.fn(),
    createStoredDocument: vi.fn(),
    remove: vi.fn(async () => {}),
}));
vi.mock('@app/platform/browserDocumentStore', () => ({
    BROWSER_DOCUMENT_CHUNK_SIZE: 4 * 1024 * 1024,
    getBrowserDocumentFileName: (ref: string) => ref.split('/').at(-1) ?? 'document.pdf',
    browserDocumentStore: browserDocumentStoreMock,
}));
describe('browser combine DjVu abort window', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('refuses absolute native paths before consulting the browser document store', async () => {
        await expect(createCombinedPdfFromPaths(['/tmp/native.pdf'])).rejects.toBeInstanceOf(PdfCombineCapabilityError);
        await expect(createCombinedPdfFromPaths(['/tmp/native.pdf'])).rejects.toMatchObject({
            name: 'PdfCombineCapabilityError',
            code: 'native-unavailable',
            operation: 'pdf-combine',
        });

        expect(browserDocumentStoreMock.readableBlob).not.toHaveBeenCalled();
    });

    // Creating the output document is the one await between the combine's
    // abort check and the conversion it hands the signal to, so a cancellation
    // that lands there must not still pay for a full DjVu conversion.
    it('does not start a DjVu conversion for a combine canceled while its output was created', async () => {
        const controller = new AbortController();
        browserDocumentStoreMock.createStoredDocument.mockImplementation(async () => {
            controller.abort(new DOMException('PDF combine was canceled.', 'AbortError'));
            return 'browser://documents/converted.pdf';
        });

        await expect(
            createCombinedPdfFromPaths(['browser://documents/library/scan.djvu'], { signal: controller.signal }),
        ).rejects.toMatchObject({ name: 'AbortError' });

        expect(browserDocumentStoreMock.rewrite).not.toHaveBeenCalled();
        expect(browserDocumentStoreMock.remove).toHaveBeenCalledWith('browser://documents/converted.pdf');
    });
});
