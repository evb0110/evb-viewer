import { describe, expect, it } from 'vitest';
import { resolveDocumentPageSourceRenderQueue } from '@app/modules/document-viewer/page-source-renderer/resolveDocumentPageSourceRenderQueue';

describe('resolveDocumentPageSourceRenderQueue', () => {
    it('cancels work behind monotonic scrolling without overbooking worker lanes', () => {
        expect(
            resolveDocumentPageSourceRenderQueue({
                bufferPages: [9, 11],
                concurrency: 2,
                currentPage: 10,
                inFlightPages: [9, 11],
                mountedPages: [9, 10, 11],
                needsRender: () => true,
                preferredDirection: 1,
                residentPages: [9, 10, 11],
                visiblePages: [10],
            }),
        ).toEqual({
            pagesToAbort: [9],
            pagesToRender: [],
        });
    });

    it('renders the viewport before read-ahead and read-ahead nearest the leading edge first', () => {
        const readAhead = Array.from({ length: 12 }, (_, index) => 57 + index);
        const residentPages = [52, 53, 54, 55, 56, ...readAhead];
        expect(
            resolveDocumentPageSourceRenderQueue({
                bufferPages: [52, 53, ...readAhead],
                concurrency: residentPages.length,
                currentPage: 54,
                inFlightPages: [],
                mountedPages: residentPages,
                needsRender: () => true,
                preferredDirection: 1,
                residentPages,
                visiblePages: [54, 55, 56],
            }).pagesToRender,
        ).toEqual([54, 55, 56, ...readAhead, 53, 52]);
    });

    it('prioritizes the visible band when an untrusted scroll leaves the semantic page behind it', () => {
        expect(
            resolveDocumentPageSourceRenderQueue({
                bufferPages: [],
                concurrency: 2,
                currentPage: 27,
                inFlightPages: [],
                mountedPages: [27, 31, 32, 33],
                needsRender: () => true,
                preferredDirection: 1,
                residentPages: [27, 31, 32, 33],
                visiblePages: [27, 31, 32, 33],
            }),
        ).toEqual({
            pagesToAbort: [],
            pagesToRender: [31, 32],
        });
    });

    it('aborts in-flight pages outside the resident window even when scroll direction is neutral', () => {
        expect(
            resolveDocumentPageSourceRenderQueue({
                bufferPages: [155, 158],
                concurrency: 2,
                currentPage: 157,
                inFlightPages: [18, 49],
                mountedPages: [155, 156, 157, 158],
                needsRender: () => true,
                preferredDirection: 0,
                residentPages: [155, 156, 157, 158],
                visiblePages: [156, 157, 158],
            }),
        ).toEqual({
            pagesToAbort: [18, 49],
            pagesToRender: [],
        });
    });
});
