import {afterEach, describe, expect, it, vi} from 'vitest';

const mocks = vi.hoisted(() => ({
    open: vi.fn(),
    getDocument: vi.fn(),
}));

vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
    return {
        ...actual,
        open: mocks.open,
    };
});

vi.mock('pdfjs-dist/legacy/build/pdf.mjs', async (importOriginal) => {
    const actual = await importOriginal<typeof import('pdfjs-dist/legacy/build/pdf.mjs')>();
    return {
        ...actual,
        getDocument: mocks.getDocument,
    };
});

const {extractPdfjsAppendedPageTextBoxes} = await import('@electron/features/search/pdfjsPageTexts');

describe('extractPdfjsAppendedPageTextBoxes range-read failure handling', () => {
    afterEach(() => {
        vi.clearAllMocks();
    });

    it('propagates queued range-read errors, destroys the loading task, and closes the file handle', async () => {
        const rangeError = new Error('simulated EIO on range read');
        const close = vi.fn(async () => undefined);
        let readCalls = 0;
        const read = vi.fn(async (buffer: Uint8Array, offset: number, length: number) => {
            readCalls += 1;
            if (readCalls === 1) {
                buffer.fill(0x25, offset, offset + length);
                return {bytesRead: length, buffer};
            }
            throw rangeError;
        });
        mocks.open.mockResolvedValueOnce({
            stat: async () => ({size: 128 * 1024}),
            read,
            close,
        });

        const destroy = vi.fn(async () => undefined);
        mocks.getDocument.mockImplementationOnce(({range}: {range: {requestDataRange: (begin: number, end: number) => void}}) => {
            // Trigger a range read while loadingTask.promise never resolves on its own.
            queueMicrotask(() => {
                range.requestDataRange(64 * 1024, 96 * 1024);
            });
            return {
                promise: new Promise<never>(() => undefined),
                destroy,
            };
        });

        await expect(
            extractPdfjsAppendedPageTextBoxes({
                pdfPath: '/fake/large.pdf',
                increment: new Uint8Array([1, 2, 3]),
                pageNumbers: [1],
            }),
        ).rejects.toThrow('simulated EIO on range read');

        expect(destroy).toHaveBeenCalled();
        expect(close).toHaveBeenCalledTimes(1);
    });
});
