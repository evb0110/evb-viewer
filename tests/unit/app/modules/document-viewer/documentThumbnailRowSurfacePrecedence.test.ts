// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IDocumentThumbnailCommittedState } from '@app/modules/document-viewer/thumbnails/createDocumentThumbnailScheduler';
import type { IDocumentThumbnailVirtualItem } from '@app/modules/document-viewer/thumbnails/useDocumentThumbnailController';
import {
    documentThumbnailRow,
    installDocumentThumbnailListEnvironment,
    mountDocumentThumbnailList,
    restoreDocumentThumbnailListEnvironment,
} from '@tests/helpers/document-viewer/documentThumbnailListHarness';

/**
 * The row template shows a committed surface ahead of an error decoration, so
 * the row name and the failure marker have to follow that same precedence. The
 * controller and the scheduler can hold both facts at once — a page keeps its
 * committed lease until the replacement commits — so this drives the component
 * with a controller double that puts the row in exactly that state.
 */
const controller = vi.hoisted(() => ({
    contentHeight: '0px',
    handlePointerDown: () => {},
    handleScroll: () => {},
    handleWheel: () => {},
    renderErrors: new Set<number>(),
    retryRender: () => {},
    states: new Map<number, IDocumentThumbnailCommittedState>(),
    virtualItems: [] as IDocumentThumbnailVirtualItem[],
}));

vi.mock('@app/modules/document-viewer/thumbnails/useDocumentThumbnailController', async () => {
    const { ref } = await import('vue');
    return {
        useDocumentThumbnailController: () => ({
            ...controller,
            rasterWidth: ref(192),
            outputScale: ref(1),
            userScrollSuppressed: ref(false),
        }),
    };
});

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

function showRow(pageNumber: number) {
    controller.contentHeight = '400px';
    controller.virtualItems.push({
        aspectRatio: '5 / 7',
        height: 200,
        pageNumber,
        top: (pageNumber - 1) * 200,
    });
}

beforeEach(() => {
    controller.contentHeight = '0px';
    controller.renderErrors.clear();
    controller.states.clear();
    controller.virtualItems.length = 0;
    installDocumentThumbnailListEnvironment();
});

afterEach(restoreDocumentThumbnailListEnvironment);

describe('DocumentThumbnailList row surface precedence', () => {
    it('marks the row as failed once there is no surface left to show', () => {
        showRow(3);
        controller.renderErrors.add(3);

        const { host } = mountDocumentThumbnailList(null);

        const failed = documentThumbnailRow(host, 3);
        expect(failed?.querySelector('.document-thumbnail-list__error')).not.toBeNull();
        expect(failed?.querySelector('.document-thumbnail-list__placeholder')).not.toBeNull();
        expect(failed?.hasAttribute('data-thumbnail-render-error')).toBe(true);
        expect(failed?.getAttribute('aria-label')).toBe('documentSourceSidebar.goToPageRenderFailed');
    });

    it('keeps a smaller committed raster mounted without placeholder flash when rasterWidth grows, while capping provider-capped surfaces at native density', () => {
        showRow(1);
        showRow(2);
        const canvas1 = document.createElement('canvas');
        controller.states.set(1, {
            pageNumber: 1,
            widthPx: 128,
            heightPx: 180,
            requestWidthPx: 128,
            revision: '',
            surface: canvas1,
        });
        const canvas2 = document.createElement('canvas');
        controller.states.set(2, {
            pageNumber: 2,
            widthPx: 100,
            heightPx: 140,
            requestWidthPx: 192,
            revision: '',
            surface: canvas2,
        });

        const { host } = mountDocumentThumbnailList(null);

        const row1 = documentThumbnailRow(host, 1)!;
        expect(row1.querySelector('canvas')).toBe(canvas1);
        expect(row1.querySelector('.document-thumbnail-list__placeholder')).toBeNull();
        const host1 = row1.querySelector<HTMLElement>('.document-thumbnail-list__canvas-host')!;
        expect(host1.style.maxWidth).toBe('100%');

        const row2 = documentThumbnailRow(host, 2)!;
        expect(row2.querySelector('canvas')).toBe(canvas2);
        const host2 = row2.querySelector<HTMLElement>('.document-thumbnail-list__canvas-host')!;
        expect(host2.style.maxWidth).toBe('min(100%, 100px)');
    });
});
