// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IDocumentPageSource } from '@app/modules/document-viewer/source/documentPageSource';
import {
    createDocumentThumbnailSourceHarness,
    installDocumentThumbnailListEnvironment,
    mountDocumentThumbnailList,
    restoreDocumentThumbnailListEnvironment,
    settleDocumentThumbnailList,
} from '@tests/helpers/document-viewer/documentThumbnailListHarness';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

beforeEach(installDocumentThumbnailListEnvironment);
afterEach(restoreDocumentThumbnailListEnvironment);

/** Lists `pages` of `source` in order, as the Scan Cleanup rail's filter does. */
function project(source: IDocumentPageSource, pages: readonly number[]): IDocumentPageSource {
    const pageAt = (row: number) => pages[row - 1] ?? row;
    const provider = source.thumbnailProvider!;
    return {
        kind: source.kind,
        documentRef: source.documentRef,
        pageCount: pages.length,
        sourceIdentity: source,
        sourcePageAt: pageAt,
        getPageMetrics: (row, signal) => source.getPageMetrics(pageAt(row), signal),
        renderPage: (request) => source.renderPage({ ...request, pageNumber: pageAt(request.pageNumber) }),
        thumbnailProvider: {
            renderThumbnail: (request) => provider.renderThumbnail({ ...request, pageNumber: pageAt(request.pageNumber) }),
        },
        dispose() {},
    };
}

describe('DocumentThumbnailList projections', () => {
    it('keeps the pixels of pages still listed when a filtered projection drops another page', async () => {
        const harness = createDocumentThumbnailSourceHarness(5, '/review.pdf');
        const list = mountDocumentThumbnailList(project(harness.source, [1, 2, 3, 4, 5]));
        await settleDocumentThumbnailList();
        const renderedBefore = new Set(harness.renderCalls);
        expect(renderedBefore.has(1) && renderedBefore.has(3)).toBe(true);
        const row3CanvasBefore = list.host.querySelector<HTMLCanvasElement>('[data-thumbnail-page="3"] canvas');
        expect(row3CanvasBefore).not.toBeNull();
        const callsBefore = harness.renderCalls.length;

        // Page 2's flag is resolved, so the filtered rail lists it no more and
        // page 3 moves up into its row.
        list.setSource(project(harness.source, [1, 3, 4, 5]));
        await settleDocumentThumbnailList();

        const renderedAfter = harness.renderCalls.slice(callsBefore);
        expect(renderedAfter.filter((page) => renderedBefore.has(page))).toEqual([]);
        expect(renderedAfter.every((page) => page === 4 || page === 5)).toBe(true);
        expect(list.host.querySelector<HTMLCanvasElement>('[data-thumbnail-page="2"] canvas')).toBe(row3CanvasBefore);
    });

    it('re-renders instead of retaining thumbnails when a same-path reload swaps the backing source', async () => {
        const firstHarness = createDocumentThumbnailSourceHarness(4, '/review.pdf');
        const list = mountDocumentThumbnailList(project(firstHarness.source, [1, 2, 3, 4]));
        await settleDocumentThumbnailList();
        const row2CanvasBefore = list.host.querySelector<HTMLCanvasElement>('[data-thumbnail-page="2"] canvas');
        expect(row2CanvasBefore).not.toBeNull();

        // Reloading the same path after deleting a page produces a new backing source.
        const reloadedHarness = createDocumentThumbnailSourceHarness(3, '/review.pdf');
        list.setSource(project(reloadedHarness.source, [1, 2, 3]));
        await settleDocumentThumbnailList();

        expect(reloadedHarness.renderCalls).toContain(1);
        expect(reloadedHarness.renderCalls).toContain(2);
        const row2CanvasAfter = list.host.querySelector<HTMLCanvasElement>('[data-thumbnail-page="2"] canvas');
        expect(row2CanvasAfter).not.toBeNull();
        expect(row2CanvasAfter).not.toBe(row2CanvasBefore);
    });
});
