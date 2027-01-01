import { describe, expect, it } from 'vitest';
import { effectScope } from 'vue';
import {
    createAllPageSelection,
    createExplicitPageSelection,
    createPredicatePageSelection,
    createRangePageSelection,
} from '@app/utils/pdfPageSelection';
import { usePdfPageScopeSelection } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfPageScopeSelection';

describe('usePdfPageScopeSelection', () => {
    it('returns null for empty selected or invalid range scopes', () => {
        const scope = effectScope();

        scope.run(() => {
            const selection = usePdfPageScopeSelection({
                totalPages: () => 5,
                currentPage: () => 3,
                selectedPages: () => [],
                resolveRangeSelection: () => null,
            });

            selection.scope.value = 'all';
            expect(selection.resolveScopedPageSelection()).toEqual(createAllPageSelection(5));

            selection.scope.value = 'range';
            expect(selection.resolveScopedPageSelection()).toBeNull();

            selection.scope.value = 'selected';
            expect(selection.resolveScopedPageSelection()).toBeNull();
        });

        scope.stop();
    });

    it('resolves current, selected, parity, and range selections and formats printed current-page labels', () => {
        const scope = effectScope();

        scope.run(() => {
            const selection = usePdfPageScopeSelection({
                totalPages: () => 5,
                currentPage: () => 3,
                pageLabels: () => ['i', 'ii', 'iv', '1', '2'],
                formatPdfPage: (page) => `Page ${page}`,
                selectedPageSelection: () => createExplicitPageSelection(5, [2, 5]),
                resolveRangeSelection: () => createRangePageSelection(5, 1, 2),
            });

            expect(selection.currentPageCaption.value).toBe('iv · Page 3');

            selection.scope.value = 'current';
            expect(selection.resolveScopedPageSelection()).toEqual(createExplicitPageSelection(5, [3]));

            selection.scope.value = 'selected';
            expect(selection.resolveScopedPageSelection()).toEqual(createExplicitPageSelection(5, [2, 5]));

            selection.scope.value = 'even';
            expect(selection.resolveScopedPageSelection()).toEqual(createPredicatePageSelection(5, 'even'));

            selection.scope.value = 'odd';
            expect(selection.resolveScopedPageSelection()).toEqual(createPredicatePageSelection(5, 'odd'));

            selection.scope.value = 'range';
            expect(selection.resolveScopedPageSelection()).toEqual(createRangePageSelection(5, 1, 2));

            selection.rangeInput.value = '1-2';
            selection.rangeTouched.value = true;
            selection.resetScopeForOpen('current');

            expect(selection.scope.value).toBe('current');
            expect(selection.rangeInput.value).toBe('');
            expect(selection.rangeTouched.value).toBe(false);
        });

        scope.stop();
    });
});
