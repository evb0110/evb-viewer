import { describe, expect, it, vi } from 'vitest';
import { ref, shallowRef } from 'vue';
import { hasAnnotationChanges } from '@app/modules/workspace-shell/annotations/hasAnnotationChanges';

describe('hasAnnotationChanges', () => {
    it('reports canonical annotation changes even when PDF.js storage is clean', () => {
        const result = hasAnnotationChanges({
            pdfViewerRef: ref({
                getAllShapes: () => [],
                hasCanonicalAnnotationChanges: () => true,
                runSaveTransaction: vi.fn(),
            }),
            pdfDocument: shallowRef(null),
        });

        expect(result).toBe(true);
    });

    it('does not treat a clean imported shape as a change', () => {
        const result = hasAnnotationChanges({
            pdfViewerRef: ref({
                runSaveTransaction: vi.fn(),
                hasCanonicalAnnotationChanges: () => false,
                hasCanonicalShapeChanges: () => false,
                hasShapes: ref(true),
                getAllShapes: () => [],
            }),
            pdfDocument: shallowRef(null),
        });

        expect(result).toBe(false);
    });
});
