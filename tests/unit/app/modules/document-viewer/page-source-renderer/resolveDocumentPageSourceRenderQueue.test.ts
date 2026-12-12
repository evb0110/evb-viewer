import { describe, expect, it } from 'vitest';
import { resolveDocumentPageSourceRenderQueue } from '@app/modules/document-viewer/page-source-renderer/resolveDocumentPageSourceRenderQueue';

describe('resolveDocumentPageSourceRenderQueue', () => {
    it('cancels work behind monotonic scrolling without overbooking worker lanes', () => {
        expect(
            resolveDocumentPageSourceRenderQueue({
                bufferPages: [9, 11],
                concurrency: 2,
                currentPage: 10,
                guardRadius: 12,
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

    it('prioritizes the visible band when an untrusted scroll leaves the semantic page behind it', () => {
        expect(
            resolveDocumentPageSourceRenderQueue({
                bufferPages: [],
                concurrency: 2,
                currentPage: 27,
                guardRadius: 12,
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
});
