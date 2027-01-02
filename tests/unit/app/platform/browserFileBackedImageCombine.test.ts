import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createCombinedPdfFromPaths } from '@app/platform/browser-api/createCombinedPdfFromPaths';
import { PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS } from '@contracts/pdfCombineOutputPolicy';

/** A store whose documents are OPFS files when `opfs` is true, or buffered writes when false. */
const storeMock = vi.hoisted(() => {
    const writtenBytes = new Map<string, Uint8Array | undefined>();
    return {
        writtenBytes,
        created: 0,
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
                _token: string,
                write: (source: Blob, output: string | null) => Promise<Uint8Array | undefined>,
                options: { imported?: boolean; combineScratch?: boolean },
            ) => {
                const id = ref.split('/').at(-2);
                const stage = options.combineScratch ? `combine-scratch/${id}` : `docs/${id}/r1.pdf`;
                const buffered = await write(new Blob([]), storeMock.opfs ? stage : null);
                writtenBytes.set(ref, buffered);
            },
        ),
        remove: vi.fn(async () => {}),
        opfs: true,
    };
});

const engineMock = vi.hoisted(() => ({
    run: vi.fn(),
}));

vi.mock('@app/platform/browserDocumentStore', () => ({
    getBrowserDocumentFileName: (ref: string) => ref.split('/').at(-1) ?? 'document.pdf',
    browserDocumentStore: storeMock,
}));

vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: engineMock.run,
}));

describe('browser image combine into a stored document', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        storeMock.writtenBytes.clear();
        storeMock.created = 0;
        storeMock.opfs = true;
        engineMock.run.mockResolvedValue({
            output: null,
            report: { pageCount: 2 },
        });
    });

    it('stages images and mixed PDFs to store scratch in one engine job with metadata and progress', async () => {
        engineMock.run.mockImplementation(
            async (_job: unknown, _inputs: readonly Blob[], options?: { onProgress?: (done: number, total: number) => void }) => {
                options?.onProgress?.(1, 3);
                options?.onProgress?.(3, 3);
                return { output: null, report: { pageCount: 4 } };
            },
        );
        const progress: Array<{ processed: number; total: number; percent: number }> = [];

        const ref = await createCombinedPdfFromPaths(
            ['browser://documents/a/first.pdf', 'browser://documents/b/scan-1.jpg', 'browser://documents/c/scan-2.tif'],
            {
                onProgress: ({ processed, total, percent }) => progress.push({ processed, total, percent }),
            },
            { fileName: 'scans.pdf', kind: 'output', retention: 'transient' },
        );

        expect(ref).toBe('browser://documents/created-1/scans.pdf');
        expect(storeMock.createStoredDocument).toHaveBeenCalledOnce();
        expect(storeMock.createStoredDocument).toHaveBeenCalledWith('scans.pdf', new Uint8Array(), {
            kind: 'output',
            retention: 'transient',
            mimeType: 'application/pdf',
            saveKind: 'pdf',
        });
        expect(storeMock.rewrite).toHaveBeenCalledWith(ref, `token-of-${ref}`, expect.any(Function), {
            combineScratch: true,
        });
        expect(engineMock.run).toHaveBeenCalledOnce();
        expect(engineMock.run).toHaveBeenCalledWith(
            {
                kind: 'images-to-pdf',
                options: { names: ['first.pdf', 'scan-1.jpg', 'scan-2.tif'] },
            },
            [expect.any(Blob), expect.any(Blob), expect.any(Blob)],
            expect.objectContaining({
                outputPath: 'combine-scratch/created-1',
                onProgress: expect.any(Function),
            }),
        );
        expect(storeMock.writtenBytes.get(ref)).toBeUndefined();
        expect(storeMock.read).not.toHaveBeenCalled();
        expect(storeMock.remove).not.toHaveBeenCalled();
        expect(progress).toEqual([
            { processed: 1, total: 3, percent: (1 / 3) * 95 },
            { processed: 3, total: 3, percent: 95 },
        ]);

        await createCombinedPdfFromPaths(['browser://documents/b/scan-1.jpg'], undefined, {
            fileName: 'scan-1.pdf',
            kind: 'source',
            retention: 'durable',
            unsaved: false,
        });
        expect(storeMock.rewrite).toHaveBeenLastCalledWith(
            'browser://documents/created-2/scan-1.pdf',
            'token-of-browser://documents/created-2/scan-1.pdf',
            expect.any(Function),
            {
                combineScratch: true,
                imported: true,
            },
        );
    });

    it('writes buffered PDF bytes when the document store has no OPFS scratch stage', async () => {
        storeMock.opfs = false;
        const expectedPdf = new TextEncoder().encode('%PDF-1.7 buffered output');
        engineMock.run.mockResolvedValue({
            output: new Blob([expectedPdf], { type: 'application/pdf' }),
            report: { pageCount: 1 },
        });

        const ref = await createCombinedPdfFromPaths(['browser://documents/a/page.png'], undefined, {
            fileName: 'page.pdf',
            kind: 'output',
            retention: 'transient',
        });

        expect(ref).toBe('browser://documents/created-1/page.pdf');
        expect(engineMock.run).toHaveBeenCalledWith(
            {
                kind: 'images-to-pdf',
                options: { names: ['page.png'] },
            },
            [expect.any(Blob)],
            expect.objectContaining({ outputPath: undefined }),
        );
        expect(storeMock.writtenBytes.get(ref)).toEqual(expectedPdf);
        expect(storeMock.remove).not.toHaveBeenCalled();
    });

    it('forwards imagePageWidthPoints on image-only and mixed routes only when matchImagePageWidths is enabled', async () => {
        const controller = new AbortController();
        await createCombinedPdfFromPaths(['browser://documents/a/scan-1.jpg', 'browser://documents/b/scan-2.png'], {
            matchImagePageWidths: true,
            signal: controller.signal,
        });
        expect(engineMock.run).toHaveBeenLastCalledWith(
            {
                kind: 'images-to-pdf',
                options: {
                    names: ['scan-1.jpg', 'scan-2.png'],
                    imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS,
                },
            },
            [expect.any(Blob), expect.any(Blob)],
            expect.objectContaining({ signal: controller.signal }),
        );

        await createCombinedPdfFromPaths(['browser://documents/a/first.pdf', 'browser://documents/a/scan.jpg'], {
            matchImagePageWidths: true,
        });
        expect(engineMock.run).toHaveBeenLastCalledWith(
            {
                kind: 'images-to-pdf',
                options: {
                    names: ['first.pdf', 'scan.jpg'],
                    imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS,
                },
            },
            [expect.any(Blob), expect.any(Blob)],
            expect.any(Object),
        );

        await createCombinedPdfFromPaths(['browser://documents/a/scan.jpg'], { matchImagePageWidths: false });
        expect(engineMock.run.mock.calls.at(-1)?.[0]).toEqual({
            kind: 'images-to-pdf',
            options: { names: ['scan.jpg'] },
        });
    });

    it('propagates QuotaExceededError and engine failures while removing the unfinished document', async () => {
        engineMock.run.mockRejectedValueOnce(new DOMException('The document store is full', 'QuotaExceededError'));

        await expect(createCombinedPdfFromPaths(['browser://documents/a/page.jpg'])).rejects.toMatchObject({
            name: 'QuotaExceededError',
        });
        expect(storeMock.remove).toHaveBeenCalledWith('browser://documents/created-1/combined.pdf');

        const engineFailure = Object.assign(new Error('Unsupported image extension'), { code: 'invalid-request' });
        engineMock.run.mockRejectedValueOnce(engineFailure);
        storeMock.remove.mockRejectedValueOnce(new Error('cleanup failed'));

        await expect(createCombinedPdfFromPaths(['browser://documents/a/bad.bin'])).rejects.toBe(engineFailure);
        expect(storeMock.remove).toHaveBeenCalledWith('browser://documents/created-2/combined.pdf');
    });

    it('reports deduplicated disabledActions and damagedAttachments via onLosses once committed', async () => {
        engineMock.run.mockResolvedValueOnce({
            output: null,
            report: {
                pageCount: 2,
                damagedAttachments: [0],
                disabledActions: [
                    { input: 0, action: 'signature' },
                    { input: 1, action: 'script' },
                    { input: 1, action: 'signature' },
                ],
            },
        });
        const onLosses = vi.fn();
        await createCombinedPdfFromPaths(['browser://documents/a/signed.pdf', 'browser://documents/b/form.pdf'], { onLosses });
        expect(onLosses).toHaveBeenCalledExactlyOnceWith([
            'pageOps.attachmentsDamaged',
            'pageOps.rewrittenSignatures',
            'pageOps.scriptDisabled',
        ]);
    });
});
