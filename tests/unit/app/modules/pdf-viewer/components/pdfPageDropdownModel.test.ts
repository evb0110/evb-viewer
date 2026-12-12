import { describe, expect, it } from 'vitest';
import { getPdfPageDropdownIndicatorParts, resolvePdfPageDropdownDisplayPage } from '@app/modules/pdf-viewer/engine/pdfPageDropdownModel';
import { createPageLabelModel } from '@app/modules/document-viewer/pageLabels';

function createPageLabels() {
    return Array.from({ length: 584 }, (_, index) => {
        if (index === 0) {
            return 'Cover';
        }
        if (index === 34) {
            return '10';
        }
        return String(index + 1);
    });
}

describe('pdfPageDropdownModel', () => {
    it('resolves the pending navigation page for display instead of the old current page', () => {
        const page = resolvePdfPageDropdownDisplayPage({
            currentPage: 1,
            navigationPage: 35,
            totalPages: 584,
        });

        expect(page).toBe(35);
        expect(
            getPdfPageDropdownIndicatorParts({
                page,
                pageLabels: createPageLabels(),
                totalPages: 584,
            }),
        ).toEqual({
            primary: '10',
            secondary: '(35)',
        });
    });

    it('uses the compact range model when a whole-document labels array is unavailable', () => {
        const pageLabelModel = createPageLabelModel(273, [
            {
                startPage: 1,
                style: null,
                prefix: 'Cover',
                startNumber: 1,
            },
            {
                startPage: 2,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 273,
                style: null,
                prefix: 'Back Cover',
                startNumber: 1,
            },
        ]);

        expect(
            getPdfPageDropdownIndicatorParts({
                page: 1,
                pageLabels: pageLabelModel,
                totalPages: 273,
            }),
        ).toEqual({
            primary: 'Cover',
            secondary: '(1)',
        });
        expect(
            getPdfPageDropdownIndicatorParts({
                page: 272,
                pageLabels: pageLabelModel,
                totalPages: 273,
            }),
        ).toEqual({
            primary: '271',
            secondary: '(272)',
        });
        expect(
            getPdfPageDropdownIndicatorParts({
                page: 273,
                pageLabels: pageLabelModel,
                totalPages: 273,
            }),
        ).toEqual({
            primary: 'Back Cover',
            secondary: '(273)',
        });
    });
});
