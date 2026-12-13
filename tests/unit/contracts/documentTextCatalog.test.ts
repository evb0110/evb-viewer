import { describe, expect, it } from 'vitest';
import {
    decodeDocumentOcrAvailability,
    decodeDocumentOcrPageSnapshot,
    decodeDocumentTextCatalogWindow,
    MAX_DOCUMENT_TEXT_CATALOG_PAGE_WORDS,
} from '@contracts/documentTextCatalog';

const DOCUMENT_REVISION = 'drt1:document-text-catalog-test';

function createPage(words: unknown[]) {
    return {
        pageNumber: 1,
        text: 'page text',
        source: 'evb-ocr',
        words,
        render: {
            dpi: 300,
            imagePx: {
                w: 1200,
                h: 1600,
            },
        },
        contentDigest: 'page-digest',
    };
}

describe('document text catalog page-scoped decoders', () => {
    it('preserves a page decline and rejects contradictory text or geometry', () => {
        const page = { pageNumber: 1, text: '', source: 'pdf-native', textUnavailable: true, contentDigest: 'digest' };
        const payload = {
            documentRevision: DOCUMENT_REVISION,
            pageCount: 2,
            firstPage: 1,
            lastPage: 2,
            pages: [page],
            contentDigest: 'all',
        };
        expect(decodeDocumentTextCatalogWindow(payload)).toEqual(payload);
        for (const extra of [
            { text: 'text' },
            { incompleteText: true },
            { words: [] },
            { layout: { regions: [] } },
            { textUnavailable: 'true' },
        ]) {
            expect(decodeDocumentTextCatalogWindow({ ...payload, pages: [{ ...page, ...extra }] })).toBeNull();
        }
        const incomplete = { pageNumber: 2, text: 'readable', source: 'pdf-native', incompleteText: true, contentDigest: 'digest-2' };
        expect(decodeDocumentTextCatalogWindow({ ...payload, pages: [incomplete] })).toEqual({ ...payload, pages: [incomplete] });
        for (const extra of [{ text: '' }, { text: '   ' }, { incompleteText: 'true' }]) {
            expect(decodeDocumentTextCatalogWindow({ ...payload, pages: [{ ...incomplete, ...extra }] })).toBeNull();
        }
    });

    it('rejects duplicate or out-of-range availability page numbers', () => {
        expect(
            decodeDocumentOcrAvailability({
                documentRevision: DOCUMENT_REVISION,
                pageCount: 2,
                pageNumbers: [1, 1],
            }),
        ).toBeNull();
        expect(
            decodeDocumentOcrAvailability({
                documentRevision: DOCUMENT_REVISION,
                pageCount: 2,
                pageNumbers: [3],
            }),
        ).toBeNull();
    });

    it('rejects a page before validating an excessive word collection', () => {
        const word = {
            text: 'word',
            x: 1,
            y: 1,
            width: 1,
            height: 1,
        };
        expect(
            decodeDocumentOcrPageSnapshot({
                documentRevision: DOCUMENT_REVISION,
                pageCount: 1,
                page: createPage(Array.from({ length: MAX_DOCUMENT_TEXT_CATALOG_PAGE_WORDS + 1 }, () => word)),
            }),
        ).toBeNull();
    });

    it('keeps the reading direction of each layout region and rejects regions without one', () => {
        const window = (regions: unknown[]) =>
            decodeDocumentTextCatalogWindow({
                documentRevision: DOCUMENT_REVISION,
                pageCount: 1,
                firstPage: 1,
                lastPage: 1,
                pages: [{ ...createPage([]), layout: { regions } }],
                contentDigest: 'window-digest',
            });
        const regions = [
            { columns: [['כותרת']], direction: 'rtl' },
            { columns: [['ימין'], ['שמאל']], direction: 'rtl' },
            { columns: [['English']], direction: 'ltr' },
        ];
        expect(window(regions)?.pages[0]?.layout?.regions).toEqual(regions);
        expect(window([{ columns: [['text']] }])).toBeNull();
        expect(window([{ columns: [['text']], direction: 'ttb' }])).toBeNull();
    });
});
