import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createExplicitPageSelection } from '@pdf-core/pdfPageSelection';
import { requireDocumentRef } from '@contracts/documentRef';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const resolveDocumentTextCatalogMock = vi.hoisted(() => vi.fn());
const resolveDocumentTextCatalogWindowMock = vi.hoisted(() => vi.fn());
const cancelOcrMock = vi.hoisted(() => vi.fn(async () => ({ canceled: true })));

const platformApi = createPlatformApiFixture({
    overrides: {
        ocr: {
            cancel: cancelOcrMock,
            resolveDocumentTextCatalog: resolveDocumentTextCatalogMock,
            resolveDocumentTextCatalogWindow: resolveDocumentTextCatalogWindowMock,
        },
    },
});
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: { warn: vi.fn() } }));

const { loadOcrText, prepareDocumentTextCatalogTextPages } = await import('@app/utils/ocr/loadOcrText');
const TEST_DOCUMENT_REVISION = 'revision-token';

describe('loadOcrText', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        cancelOcrMock.mockResolvedValue({ canceled: true });
        resolveDocumentTextCatalogMock.mockResolvedValue({
            documentRevision: TEST_DOCUMENT_REVISION,
            pageCount: 17,
            pages: Array.from({ length: 17 }, (_value, index) => ({
                pageNumber: index + 1,
                text: `Page ${index + 1}`,
                source: 'evb-ocr',
                contentDigest: `digest-${index + 1}`,
            })),
            contentDigest: 'snapshot-digest',
        });
        resolveDocumentTextCatalogWindowMock.mockImplementation(
            async (_path: string, documentRevision: string, firstPage: number, lastPage: number, pageCount: number) => ({
                documentRevision,
                pageCount,
                firstPage,
                lastPage,
                pages: [
                    {
                        pageNumber: firstPage,
                        text: `Page ${firstPage}`,
                        source: 'evb-ocr',
                        contentDigest: `digest-${firstPage}`,
                    },
                ],
                contentDigest: `window-${firstPage}`,
            }),
        );
    });

    it('reads all canonical pages through the production catalog capability', async () => {
        await expect(loadOcrText(requireDocumentRef('/tmp/work.pdf'), TEST_DOCUMENT_REVISION)).resolves.toContain('Page 17');
        expect(resolveDocumentTextCatalogMock).toHaveBeenCalledWith('/tmp/work.pdf', TEST_DOCUMENT_REVISION);
    });

    it('does not fall back to renderer-side artifacts', async () => {
        resolveDocumentTextCatalogMock.mockResolvedValue({
            documentRevision: TEST_DOCUMENT_REVISION,
            pageCount: 1,
            pages: [],
            contentDigest: 'empty',
        });
        await expect(loadOcrText(requireDocumentRef('/tmp/work.pdf'), TEST_DOCUMENT_REVISION)).resolves.toBeNull();
    });

    it('requests only selected page runs and projects reviewed text before writing', async () => {
        const result = await prepareDocumentTextCatalogTextPages(
            requireDocumentRef('/tmp/work.pdf'),
            TEST_DOCUMENT_REVISION,
            300,
            undefined,
            undefined,
            {
                selection: createExplicitPageSelection(300, [2, 101, 237]),
                reviewPage: (page) => (page.pageNumber === 101 ? { text: 'corrected' } : page),
            },
        );
        const texts = [];
        for await (const page of result!) {
            texts.push(page.text);
        }
        expect(texts).toEqual(['Page 2', 'corrected', 'Page 237']);
        expect(resolveDocumentTextCatalogWindowMock.mock.calls.map((call) => call.slice(2, 4))).toEqual([
            [2, 2],
            [101, 101],
            [237, 237],
        ]);
    });

    it('reports unreadable and incomplete pages before and after the first readable window once each', async () => {
        const unreadable = (pageNumber: number) => ({ pageNumber, text: '', textUnavailable: true });
        resolveDocumentTextCatalogWindowMock
            .mockResolvedValueOnce({ pages: [unreadable(2)] })
            .mockResolvedValueOnce({ pages: [unreadable(65), { pageNumber: 70, text: 'Readable', incompleteText: true }] })
            .mockResolvedValueOnce({ pages: [{ pageNumber: 129, text: '' }, unreadable(130)] });
        const missing: number[] = [];
        const pages = await prepareDocumentTextCatalogTextPages(
            requireDocumentRef('/tmp/work.pdf'),
            TEST_DOCUMENT_REVISION,
            130,
            undefined,
            (number) => missing.push(number),
        );
        const text = [];
        for await (const page of pages!) {
            text.push(page.text);
        }
        expect(text).toEqual(['Readable']);
        expect(missing).toEqual([2, 65, 70, 130]);
    });

    it('cancels an in-flight catalog window with the request id sent to the renderer capability', async () => {
        const controller = new AbortController();
        let resolveWindow:
            | ((window: {
                  documentRevision: string;
                  pageCount: number;
                  firstPage: number;
                  lastPage: number;
                  pages: Array<{
                      pageNumber: number;
                      text: string;
                      source: 'evb-ocr';
                      contentDigest: string;
                  }>;
                  contentDigest: string;
              }) => void)
            | undefined;
        const windowPromise = new Promise<Parameters<NonNullable<typeof resolveWindow>>[0]>((resolve) => {
            resolveWindow = resolve;
        });
        resolveDocumentTextCatalogWindowMock.mockReturnValueOnce(windowPromise);

        const preparing = prepareDocumentTextCatalogTextPages(
            requireDocumentRef('/tmp/work.pdf'),
            TEST_DOCUMENT_REVISION,
            100_001,
            controller.signal,
        );
        await vi.waitFor(() => expect(resolveDocumentTextCatalogWindowMock).toHaveBeenCalledTimes(1));

        const requestId = resolveDocumentTextCatalogWindowMock.mock.calls[0]?.[5];
        expect(typeof requestId).toBe('string');
        expect(resolveDocumentTextCatalogWindowMock).toHaveBeenCalledWith(
            '/tmp/work.pdf',
            TEST_DOCUMENT_REVISION,
            1,
            64,
            100_001,
            requestId,
        );

        controller.abort(new DOMException('DOCX export was canceled.', 'AbortError'));
        await expect(preparing).rejects.toMatchObject({ name: 'AbortError' });
        expect(cancelOcrMock).toHaveBeenCalledTimes(1);
        expect(cancelOcrMock).toHaveBeenCalledWith(requestId);

        resolveWindow?.({
            documentRevision: TEST_DOCUMENT_REVISION,
            pageCount: 100_001,
            firstPage: 1,
            lastPage: 64,
            pages: [
                {
                    pageNumber: 1,
                    text: 'Page 1',
                    source: 'evb-ocr',
                    contentDigest: 'digest-1',
                },
            ],
            contentDigest: 'window-1',
        });
        await windowPromise;
    });

    it('preserves selection, reviewPage, pageNumber, directions, and languages when pageCount is unknown', async () => {
        resolveDocumentTextCatalogMock.mockResolvedValueOnce({
            documentRevision: TEST_DOCUMENT_REVISION,
            pageCount: 3,
            pages: [
                { pageNumber: 1, text: 'Page 1', source: 'evb-ocr', contentDigest: 'd1', languages: ['eng'] },
                { pageNumber: 2, text: '   ', textUnavailable: true, source: 'evb-ocr', contentDigest: 'd2' },
                { pageNumber: 3, text: 'Shalom', source: 'evb-ocr', contentDigest: 'd3', languages: ['heb'] },
            ],
            contentDigest: 'snap',
        });
        const missing: number[] = [];
        const langs: string[] = [];
        const directions = new Map<readonly string[], ReadonlyMap<number, boolean>>([[['Shalom'], new Map([[0, true]])]]);
        const pages = await prepareDocumentTextCatalogTextPages(
            requireDocumentRef('/tmp/work.pdf'),
            TEST_DOCUMENT_REVISION,
            undefined,
            undefined,
            (pageNumber) => missing.push(pageNumber),
            {
                selection: createExplicitPageSelection(3, [2, 3]),
                reviewPage: (page) => (page.pageNumber === 3 ? { text: 'reviewed-3', directions } : page),
                onLanguages: (codes) => langs.push(...codes),
            },
        );
        const collected = [];
        for await (const page of pages!) {
            collected.push(page);
        }
        expect(collected).toEqual([{ text: 'reviewed-3', pageNumber: 3, directions }]);
        expect(missing).toEqual([2]);
        expect(langs).toEqual(['heb']);
    });
});
