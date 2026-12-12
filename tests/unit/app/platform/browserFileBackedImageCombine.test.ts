import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createCombinedPdfFromPaths } from '@app/platform/browser-api/createCombinedPdfFromPaths';
import { BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES } from '@contracts/browserPdfCombineWorker';
import { PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS } from '@contracts/pdfCombineOutputPolicy';

const GiB = 1024 ** 3;

/** A store whose documents are OPFS files: a combine rewrite hands the writer a scratch path. */
const storeMock = vi.hoisted(() => {
    const sizes = new Map<string, number>();
    return {
        sizes,
        created: 0,
        stat: vi.fn(async (ref: string) => ({ size: sizes.get(ref) ?? 1_024 })),
        read: vi.fn(async () => new Uint8Array([1, 2, 3])),
        readableBlob: vi.fn(async (ref: string) => new Blob([ref])),
        getDocumentRevision: vi.fn(async (ref: string) => ({ token: `token-of-${ref}` })),
        createStoredDocument: vi.fn(async (fileName: string) => {
            storeMock.created += 1;
            return `browser://documents/created-${storeMock.created}/${fileName}`;
        }),
        rewrite: vi.fn(
            async (
                ref: string,
                _token: null,
                write: (source: Blob, output: string | null) => Promise<Uint8Array | undefined>,
                options: { imported?: boolean; combineScratch?: boolean },
            ) => {
                const id = ref.split('/').at(-2);
                const path = options.combineScratch ? `combine-scratch/${id}` : `docs/${id}/r1.pdf`;
                await write(new Blob([]), storeMock.opfs ? path : null);
            },
        ),
        remove: vi.fn(async () => {}),
        opfs: true,
    };
});
const combineMock = vi.hoisted(() => ({
    fileBacked: vi.fn(),
    inMemory: vi.fn(async () => ({ data: new TextEncoder().encode('%PDF-1.4 in memory') })),
}));
const mergeMock = vi.hoisted(() => vi.fn(async () => 2));

vi.mock('@app/platform/browserDocumentStore', () => ({
    BROWSER_DOCUMENT_CHUNK_SIZE: 4 * 1024 * 1024,
    getBrowserDocumentFileName: (ref: string) => ref.split('/').at(-1) ?? 'document.pdf',
    browserDocumentStore: storeMock,
}));
vi.mock('@app/platform/browser-api/browserPdfCombineWorkerClient', () => ({
    BrowserPdfCombineWorkerUnavailableError: class BrowserPdfCombineWorkerUnavailableError extends Error {},
    canUseBrowserPdfCombineWorker: () => true,
    cloneCombineWorkerInput: (fileName: string, data: Uint8Array) => ({ fileName, data }),
    combineBrowserImageFilesIntoStoreFile: combineMock.fileBacked,
    runBrowserPdfCombineWorkerRequest: combineMock.inMemory,
}));
vi.mock('@app/platform/browser-api/createBrowserPageOpsCapability', () => ({ writePageStructureDocument: mergeMock }));
vi.mock('@app/platform/browser-api/browserDjvuCapability', () => ({ browserDjvuCapability: { cancel: vi.fn() } }));
vi.mock('@app/platform/browser-api/browserDjvuConversionPipeline', () => ({ runBrowserDjvuConversion: vi.fn() }));

describe('browser image combine into a stored document', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        storeMock.sizes.clear();
        storeMock.created = 0;
        storeMock.opfs = true;
        combineMock.fileBacked.mockResolvedValue({ status: 'written', outputLength: 4096, pageCount: 3, wasmMemoryBytes: 1 });
    });

    it('writes images past the in-memory request ceiling to store scratch, with page progress', async () => {
        storeMock.sizes.set('browser://documents/a/scan-1.jpg', 1.2 * GiB);
        storeMock.sizes.set('browser://documents/b/scan-2.tif', 1.2 * GiB);
        combineMock.fileBacked.mockImplementation(async (_inputs, _output, options: { onProgress: (done: number, of: number) => void }) => {
            options.onProgress(1, 2);
            return { status: 'written', outputLength: 4096, pageCount: 3, wasmMemoryBytes: 1 };
        });
        const progress: number[] = [];

        const ref = await createCombinedPdfFromPaths(
            ['browser://documents/a/scan-1.jpg', 'browser://documents/b/scan-2.tif'],
            { onProgress: ({ processed }) => progress.push(processed) },
            { fileName: 'scans.pdf', kind: 'output', retention: 'transient' },
        );

        expect(ref).toBe('browser://documents/created-1/scans.pdf');
        // One request for the JPEG and the TIFF together, by reference; nothing is read whole.
        expect(combineMock.fileBacked).toHaveBeenCalledOnce();
        expect(combineMock.fileBacked.mock.calls[0]![0]).toEqual([
            { fileName: 'scan-1.jpg', blob: expect.any(Blob) },
            { fileName: 'scan-2.tif', blob: expect.any(Blob) },
        ]);
        expect(combineMock.fileBacked.mock.calls[0]![1]).toBe('combine-scratch/created-1');
        // The write names the new document's own revision, which a working copy requires.
        expect(storeMock.rewrite).toHaveBeenCalledWith(ref, `token-of-${ref}`, expect.any(Function), {
            imported: true,
            combineScratch: true,
        });
        expect(storeMock.read).not.toHaveBeenCalled();
        expect(combineMock.inMemory).not.toHaveBeenCalled();
        expect(storeMock.remove).not.toHaveBeenCalled();
        expect(progress).toEqual([1, 2]);
    });

    it('combines in memory when the browser cannot run the file-backed engine, within the request ceiling', async () => {
        combineMock.fileBacked.mockResolvedValue({ status: 'unavailable', reason: 'no synchronous store access' });

        const ref = await createCombinedPdfFromPaths(['browser://documents/a/page.png'], undefined, {
            fileName: 'page.pdf',
            kind: 'output',
            retention: 'transient',
        });

        expect(storeMock.remove).toHaveBeenCalledWith('browser://documents/created-1/page.pdf');
        expect(combineMock.inMemory).toHaveBeenCalledWith(
            'combinePdfs',
            { inputs: [expect.objectContaining({ fileName: 'page.png' })] },
            undefined,
        );
        expect(ref).toBe('browser://documents/created-2/page.pdf');

        storeMock.sizes.set('browser://documents/a/huge.png', BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES + 1);
        await expect(createCombinedPdfFromPaths(['browser://documents/a/huge.png'])).rejects.toMatchObject({ code: 'browser-byte-limit' });
    });

    it('reports a full store as QuotaExceededError and removes the unfinished document', async () => {
        combineMock.fileBacked.mockResolvedValue({ status: 'storage-full' });

        await expect(createCombinedPdfFromPaths(['browser://documents/a/page.jpg'])).rejects.toMatchObject({ name: 'QuotaExceededError' });
        expect(storeMock.remove).toHaveBeenCalledWith('browser://documents/created-1/combined.pdf');
        expect(combineMock.inMemory).not.toHaveBeenCalled();
    });

    it('merges file-backed image runs with PDFs and removes the intermediate run documents', async () => {
        const ref = await createCombinedPdfFromPaths(['browser://documents/a/first.pdf', 'browser://documents/a/scan.jpg']);

        expect(combineMock.fileBacked).toHaveBeenCalledOnce();
        expect(mergeMock).toHaveBeenCalledWith(ref, { kind: 'merge' }, [expect.any(Blob), expect.any(Blob)], undefined);
        expect(storeMock.readableBlob).toHaveBeenCalledWith('browser://documents/created-1/combined-images.pdf');
        expect(storeMock.remove).toHaveBeenCalledWith('browser://documents/created-1/combined-images.pdf');
        expect(storeMock.remove).not.toHaveBeenCalledWith(ref);
        expect(combineMock.inMemory).not.toHaveBeenCalled();
    });

    it('forwards imagePageWidthPoints on image-only and mixed routes when matchImagePageWidths is enabled', async () => {
        await createCombinedPdfFromPaths(['browser://documents/a/scan-1.jpg', 'browser://documents/b/scan-2.png'], {
            matchImagePageWidths: true,
        });
        expect(combineMock.fileBacked).toHaveBeenLastCalledWith(
            expect.any(Array),
            expect.any(String),
            expect.objectContaining({ imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS }),
        );

        combineMock.fileBacked.mockResolvedValue({ status: 'unavailable', reason: 'no synchronous store access' });
        await createCombinedPdfFromPaths(['browser://documents/a/page.png'], { matchImagePageWidths: true });
        expect(combineMock.inMemory).toHaveBeenLastCalledWith(
            'combinePdfs',
            {
                inputs: [expect.objectContaining({ fileName: 'page.png' })],
                imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS,
            },
            undefined,
        );

        combineMock.fileBacked.mockClear();
        combineMock.inMemory.mockClear();
        await createCombinedPdfFromPaths(['browser://documents/a/first.pdf', 'browser://documents/a/scan.jpg'], {
            matchImagePageWidths: true,
        });
        expect(combineMock.fileBacked).toHaveBeenCalledWith(
            [expect.objectContaining({ fileName: 'scan.jpg' })],
            expect.any(String),
            expect.objectContaining({ imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS }),
        );
        expect(combineMock.inMemory).toHaveBeenCalledWith(
            'combinePdfs',
            {
                inputs: [expect.objectContaining({ fileName: 'scan.jpg' })],
                imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS,
            },
            undefined,
        );
    });
});
