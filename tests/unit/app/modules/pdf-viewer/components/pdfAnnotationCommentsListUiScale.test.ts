// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, h, nextTick } from 'vue';
import { resolveAnnotationCommentRowMetrics } from '@app/modules/pdf-viewer/engine/pdfAnnotationCommentRowMetrics';
import { useTypedI18n } from '@app/composables/useTypedI18n';
import { BASE_ROOT_FONT_SIZE_PX } from '@app/utils/rootFontSize';
import {
    ANNOTATION_COMMENT_FIXTURE_COUNT,
    applyUiScale,
    mountAnnotationCommentsList,
    readRows,
    readWrapper,
    unmountAnnotationCommentsLists,
} from '@tests/helpers/pdfAnnotationCommentsListHarness';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));

function stub(marker: string) {
    return {
        default: defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { attrs }) =>
                () =>
                    h('div', {
                        ...attrs,
                        [marker]: '',
                    }),
        }),
    };
}

vi.mock('@app/components/AppSearchInput.vue', () => stub('data-search-input-stub'));
vi.mock('@app/components/document-viewer/DocumentPanelEmptyState.vue', () => stub('data-empty-state-stub'));

afterEach(() => {
    unmountAnnotationCommentsLists();
});

/**
 * A row shows `${t('annotations.page')} ${comment.pageNumber}`, and the fixture at
 * index N carries page number N + 1. Reading the key back through the translator
 * this spec mocked above pins the whole label without restating either the mock's
 * output or a shipped translation.
 */
const { t } = useTypedI18n();

function expectedPageLabel(rowIndex: number) {
    return `${t('annotations.page')} ${rowIndex + 1}`;
}

/**
 * Where the user is looking, in the terms the component's own output offers: the
 * logical row the top edge of the viewport falls in, how deep into the list that
 * is measured in rows, and the label that row is showing. Everything comes from
 * the scroll container and the virtual spacer, never from component internals.
 */
function readViewportTop(host: HTMLElement, container: HTMLElement, stridePx: number) {
    const firstRenderedIndex = readWrapper(host).marginTopPx / stridePx;
    const topRowIndex = Math.floor(container.scrollTop / stridePx);

    return {
        depthInRows: container.scrollTop / stridePx,
        pageLabel: readRows(host)[topRowIndex - firstRenderedIndex]?.pageLabel,
        topRowIndex,
    };
}

/**
 * A scale change propagates through a mutation observer, a computed remeasure
 * and a virtual-list recalculation, so the number of flushes it takes is an
 * implementation detail. Wait for the observable end state instead: the virtual
 * spacer and every rendered row agreeing on the new stride.
 */
async function waitForRenderedStride(host: HTMLElement, expectedStridePx: number) {
    await vi.waitFor(() => {
        const wrapper = readWrapper(host);
        const rows = readRows(host);

        expect(wrapper.heightPx + wrapper.marginTopPx).toBe(ANNOTATION_COMMENT_FIXTURE_COUNT * expectedStridePx);
        expect(rows.length).toBeGreaterThan(0);
        for (const row of rows) {
            expect(row.heightPx + row.gapPx).toBe(expectedStridePx);
        }
    });
}

describe('annotation comments list under UI scaling', () => {
    it('keeps the same comment at the top of the viewport when the UI scale changes', async () => {
        applyUiScale(1);
        const { container, host, scrollTo } = mountAnnotationCommentsList();
        await nextTick();

        const before = resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX);
        const after = resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX * 1.25);
        const topRowIndex = 9;
        await scrollTo(topRowIndex * before.rowStridePx);

        const seen = readViewportTop(host, container, before.rowStridePx);
        expect(seen.topRowIndex).toBe(topRowIndex);
        expect(seen.pageLabel).toBe(expectedPageLabel(topRowIndex));

        applyUiScale(1.25);
        await waitForRenderedStride(host, after.rowStridePx);

        // The scroll offset is pixels; the stride it addresses just changed. Left
        // alone, 9 old strides would land inside comment 7 and the list would jump
        // under the user, so the offset has to be restated in the new stride.
        const now = readViewportTop(host, container, after.rowStridePx);
        expect(now.topRowIndex).toBe(topRowIndex);
        expect(now.pageLabel).toBe(expectedPageLabel(topRowIndex));
        expect(container.scrollTop).toBe(topRowIndex * after.rowStridePx);
    });
});
