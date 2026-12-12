// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { getPageContainer } from '@app/modules/pdf-viewer/engine/pdf-page-buffer-manager/getPageContainer';
import { requirePageIndex } from '@contracts/pageNumbers';

function createPageContainerRoot(pageNumbers: number[]) {
    const root = document.createElement('div');
    for (const pageNumber of pageNumbers) {
        const container = document.createElement('div');
        container.classList.add('page_container');
        container.dataset.page = String(pageNumber);
        root.append(container);
    }
    return root;
}

describe('pdfPageBufferManager.getPageContainer', () => {
    it('does not use positional fallback when target page is not mounted', () => {
        const root = createPageContainerRoot([41, 44]);

        expect(getPageContainer(root, requirePageIndex(0))).toBeNull();
    });
});
