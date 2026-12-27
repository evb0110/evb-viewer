import type { BrowserWindow } from 'electron';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { IAgentTabSnapshot } from '@contracts/agent';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePaneId } from '@contracts/editorPanes';
import { requireEpochMs } from '@contracts/timestamps';
import { requireTabId } from '@contracts/windowTabs';

const mocks = vi.hoisted(() => ({
    assertWorkingCopyRevisionCurrent: vi.fn(),
    getWorkingCopyRevision: vi.fn(),
    ensureSearchIndex: vi.fn(),
    readPdfPageTexts: vi.fn(),
    resolveSearchablePdfPath: vi.fn(),
    searchExistingIndex: vi.fn(),
    searchIndexedDocument: vi.fn(),
    searchPdfPages: vi.fn(),
}));

vi.mock('@electron/file-access/documentStore', () => ({
    assertWorkingCopyRevisionCurrent: mocks.assertWorkingCopyRevisionCurrent,
    getWorkingCopyRevision: mocks.getWorkingCopyRevision,
}));

vi.mock('@electron/features/search/public', () => ({
    ensureSearchIndex: mocks.ensureSearchIndex,
    pdfSearchDocument: (pdfPath: string, documentRevision: string) => ({
        pdfPath,
        documentRevision,
    }),
    readPdfPageTexts: mocks.readPdfPageTexts,
    resolveSearchablePdfPath: mocks.resolveSearchablePdfPath,
    searchExistingIndex: mocks.searchExistingIndex,
    searchIndexedDocument: mocks.searchIndexedDocument,
    searchPdfPages: mocks.searchPdfPages,
}));

const { inspectAgentDocumentText, readAgentDocumentPages, searchAgentDocument } = await import('@electron/features/agent/documentText');

const fakeWindow = { webContents: { id: 17 } } as unknown as BrowserWindow;

function createPdfTab(overrides: Partial<IAgentTabSnapshot> = {}): IAgentTabSnapshot {
    return {
        tabId: requireTabId('tab-1'),
        paneId: requirePaneId('pane-1'),
        fileName: 'Book.pdf',
        originalPath: requireDocumentRef('/tmp/original/Book.pdf'),
        documentIdentity: {
            version: 1,
            token: requireDocumentRevisionToken('rev-copy-a'),
            documentRef: requireDocumentRef('/tmp/working/copy-a.pdf'),
            authority: 'browser-document-store',
            contentRevision: 3,
            mintedAt: requireEpochMs(3),
        },
        isDirty: false,
        kind: 'pdf',
        workspaceAttached: true,
        hasPdf: true,
        isDjvu: false,
        isOpeningDocument: false,
        hasOpenError: false,
        currentPage: 1,
        totalPages: 120,
        readiness: {
            status: 'unknown',
            reasons: [],
            recommendations: [],
        },
        ...overrides,
    };
}

describe('agent documentText', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.resolveSearchablePdfPath.mockImplementation(async (requestedPath: string) => requestedPath);
        mocks.assertWorkingCopyRevisionCurrent.mockResolvedValue(undefined);
        mocks.getWorkingCopyRevision.mockResolvedValue({ token: requireDocumentRevisionToken('fallback-rev') });
    });

    it('resolves the tab working-copy ref and rejects a stale revision', async () => {
        const tab = createPdfTab();
        mocks.assertWorkingCopyRevisionCurrent.mockRejectedValueOnce(new Error('Document revision is stale.'));

        await expect(readAgentDocumentPages(fakeWindow, { tab, options: { pages: [1] } })).rejects.toThrow('Document revision is stale.');
        expect(mocks.resolveSearchablePdfPath).toHaveBeenCalledWith('/tmp/working/copy-a.pdf', 17, undefined);
        expect(mocks.assertWorkingCopyRevisionCurrent).toHaveBeenCalledWith('/tmp/working/copy-a.pdf', 'rev-copy-a', 17);
        expect(mocks.readPdfPageTexts).not.toHaveBeenCalled();
    });

    it('runs bounded page searches without building a full document index on cache miss', async () => {
        const tab = createPdfTab();
        mocks.searchExistingIndex.mockResolvedValueOnce(null);
        mocks.readPdfPageTexts.mockResolvedValueOnce([
            {
                pageNumber: 5,
                text: 'Theorem 1 holds.',
            },
            {
                pageNumber: 6,
                text: '   ',
            },
        ]);
        mocks.searchPdfPages.mockResolvedValueOnce({
            results: [
                {
                    pageNumber: 5,
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 0,
                    endOffset: 7,
                    excerpt: {
                        prefix: false,
                        suffix: false,
                        before: '',
                        match: 'Theorem',
                        after: ' 1 holds.',
                    },
                },
            ],
            truncated: false,
        });

        const result = await searchAgentDocument(fakeWindow, {
            tab,
            options: {
                query: 'Theorem',
                pages: [6, 5, 5],
            },
        });

        expect(mocks.searchExistingIndex).toHaveBeenCalledOnce();
        expect(mocks.searchIndexedDocument).not.toHaveBeenCalled();
        expect(mocks.ensureSearchIndex).not.toHaveBeenCalled();
        expect(mocks.readPdfPageTexts).toHaveBeenCalledWith('/tmp/working/copy-a.pdf', [5, 6], undefined, { visiblePageOnly: true });
        expect(mocks.searchPdfPages).toHaveBeenCalledOnce();
        expect(result.returnedResults).toBe(1);
        expect(result.textStatus).toMatchObject({
            status: 'partial',
            coverageScope: 'requested-pages',
            inspectedPages: [5, 6],
            textPageCount: 1,
            missingTextPages: [6],
        });
    });

    it('reports partial text even when every page has a searchable word', async () => {
        const tab = createPdfTab();
        mocks.ensureSearchIndex.mockResolvedValueOnce({
            pageCount: 1,
            pagesScanned: 1,
            pagesWritten: 1,
            truncated: false,
            incompleteText: true,
            missingTextPageSample: [],
        });
        const result = await inspectAgentDocumentText(fakeWindow, { tab, options: {} });
        expect(result.textStatus).toMatchObject({
            status: 'partial',
            scanComplete: true,
            missingTextPageCount: 0,
            incompleteText: true,
        });
    });

    it('marks incompleteText even when zero pages could be indexed', async () => {
        const tab = createPdfTab({ totalPages: 1 });
        mocks.ensureSearchIndex.mockResolvedValueOnce({
            pageCount: 1,
            pagesScanned: 1,
            pagesWritten: 0,
            truncated: false,
            incompleteText: true,
            missingTextPageSample: [1],
        });
        const result = await inspectAgentDocumentText(fakeWindow, { tab, options: {} });
        expect(result.textStatus).toMatchObject({
            status: 'none',
            incompleteText: true,
            missingTextPageSample: [1],
        });
        expect(result.recommendations[0]?.reason).toContain('could not be read');
    });

    it('scopes missingTextPageCount to scanned pages and omits ocr_all_pages when scan is incomplete', async () => {
        const tab = createPdfTab();
        mocks.ensureSearchIndex.mockResolvedValueOnce({
            pageCount: 120,
            pagesScanned: 40,
            pagesWritten: 35,
            truncated: true,
            missingTextPageSample: [2, 9, 11, 20, 31],
        });

        const result = await inspectAgentDocumentText(fakeWindow, { tab, options: {} });

        expect(result.textStatus).toMatchObject({
            status: 'partial',
            pageCount: 120,
            pagesScanned: 40,
            textPageCount: 35,
            missingTextPageCount: 5,
            scanComplete: false,
        });
        expect(result.recommendations).toEqual([]);
    });

    it('never reports complete when truncated coverage hits the size cap on the last page', async () => {
        const tab = createPdfTab({ totalPages: 2 });
        mocks.ensureSearchIndex.mockResolvedValueOnce({
            pageCount: 2,
            pagesScanned: 2,
            pagesWritten: 2,
            truncated: true,
            incompleteText: false,
            missingTextPageSample: [],
        });

        const result = await inspectAgentDocumentText(fakeWindow, { tab, options: {} });

        expect(result.textStatus).toMatchObject({
            status: 'partial',
            pageCount: 2,
            pagesScanned: 2,
            textPageCount: 2,
            scanComplete: false,
        });
        expect(result.recommendations).toEqual([]);
    });

    it('distinguishes unreadable and incomplete pages from blank pages while retaining available text', async () => {
        mocks.readPdfPageTexts.mockResolvedValueOnce([
            { pageNumber: 1, text: 'Search me' },
            { pageNumber: 2, text: '', textUnavailable: true },
            { pageNumber: 3, text: '' },
            { pageNumber: 4, text: 'Mixed math text', incompleteText: true },
        ]);
        const result = await readAgentDocumentPages(fakeWindow, { tab: createPdfTab({ totalPages: 4 }), options: { pages: [1, 2, 3, 4] } });
        expect(result.pages).toMatchObject([
            { page: 1, hasText: true, text: 'Search me' },
            { page: 2, hasText: false, textUnavailable: true },
            { page: 3, hasText: false },
            { page: 4, hasText: true, text: 'Mixed math text', incompleteText: true },
        ]);
        expect(result.pages[2]).not.toHaveProperty('textUnavailable');
        expect(result.textStatus).toMatchObject({
            status: 'partial',
            missingTextPages: [2, 3],
            unavailableTextPages: [2],
            incompleteText: true,
        });
    });

    it('truncates page text without splitting UTF-16 surrogate pairs', async () => {
        const tab = createPdfTab({ totalPages: 2 });
        mocks.readPdfPageTexts.mockResolvedValueOnce([
            {
                pageNumber: 1,
                text: 'a😀b',
            },
        ]);

        const result = await readAgentDocumentPages(fakeWindow, {
            tab,
            options: {
                pages: [1],
                maxCharsPerPage: 2,
            },
        });

        expect(result.pages).toEqual([
            {
                page: 1,
                hasText: true,
                textLength: 4,
                truncated: true,
                source: 'direct-pdf',
                text: 'a',
            },
        ]);
    });

    it('rejects an explicit page selection that normalizes to empty instead of searching the whole document', async () => {
        const tab = createPdfTab({ totalPages: 120 });

        await expect(
            searchAgentDocument(fakeWindow, {
                tab,
                options: {
                    query: 'Theorem',
                    pages: [121],
                },
            }),
        ).rejects.toThrow(/1-120/u);
        expect(mocks.searchIndexedDocument).not.toHaveBeenCalled();
        expect(mocks.searchExistingIndex).not.toHaveBeenCalled();
    });

    it('S3: throws an explicit budget error in bounded search when a page reports overBudget instead of treating pages as blank', async () => {
        const tab = createPdfTab();
        mocks.searchExistingIndex.mockResolvedValueOnce(null);
        mocks.readPdfPageTexts.mockResolvedValueOnce([
            {
                pageNumber: 5,
                text: 'Readable page 5',
            },
            {
                pageNumber: 6,
                text: '',
                overBudget: true,
            },
        ]);

        await expect(
            searchAgentDocument(fakeWindow, {
                tab,
                options: {
                    query: 'Theorem',
                    pages: [5, 6, 7],
                },
            }),
        ).rejects.toThrow(RangeError);
        expect(mocks.searchPdfPages).not.toHaveBeenCalled();
    });

    it('S3: throws an explicit budget error in page reading when a page reports overBudget instead of returning blank text', async () => {
        const tab = createPdfTab();
        mocks.readPdfPageTexts.mockResolvedValueOnce([
            {
                pageNumber: 2,
                text: 'Readable page 2',
            },
            {
                pageNumber: 3,
                text: '',
                overBudget: true,
            },
        ]);

        await expect(
            readAgentDocumentPages(fakeWindow, {
                tab,
                options: {
                    pages: [2, 3, 4],
                },
            }),
        ).rejects.toThrow(/Page 3.*budget/u);
    });
});
