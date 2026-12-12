// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { shouldClearPdfPageSelection } from '@app/modules/pdf-viewer/engine/annotations/shouldClearPdfPageSelection';

describe('pdf page selection policy', () => {
    it('keeps captured annotation clicks inside the editor layer', () => {
        const layer = document.createElement('div');
        layer.className = 'pdf-annotation-editor-layer';
        const child = document.createElement('div');
        layer.append(child);

        expect(shouldClearPdfPageSelection(layer)).toBe(false);
        expect(shouldClearPdfPageSelection(child)).toBe(false);
    });

    it('clears selection for page background clicks', () => {
        const page = document.createElement('div');
        const annotation = document.createElement('div');
        annotation.dataset.annotationId = 'annotation';
        page.append(annotation);

        expect(shouldClearPdfPageSelection(page)).toBe(true);
        expect(shouldClearPdfPageSelection(annotation)).toBe(false);
        expect(shouldClearPdfPageSelection(null)).toBe(true);
    });

    it('clears selection when clicking a navigable native PDF link inside an annotation section', () => {
        const annotationLayer = document.createElement('div');
        annotationLayer.className = 'annotation-layer annotationLayer';

        const internalSection = document.createElement('section');
        internalSection.className = 'linkAnnotation';
        internalSection.dataset.annotationId = '42R';
        const internalLink = document.createElement('a');
        internalLink.href = '#';
        internalLink.dataset.elementId = '42R';
        internalSection.append(internalLink);

        const externalSection = document.createElement('section');
        externalSection.className = 'linkAnnotation';
        externalSection.dataset.annotationId = '43R';
        const externalLink = document.createElement('a');
        externalLink.setAttribute('role', 'link');
        externalLink.setAttribute('tabindex', '0');
        externalLink.dataset.href = 'https://example.com';
        externalSection.append(externalLink);

        const nonNavigableSection = document.createElement('section');
        nonNavigableSection.className = 'linkAnnotation';
        nonNavigableSection.dataset.annotationId = '44R';
        const nonNavigableChild = document.createElement('span');
        nonNavigableSection.append(nonNavigableChild);

        annotationLayer.append(internalSection, externalSection, nonNavigableSection);

        expect(shouldClearPdfPageSelection(internalLink)).toBe(true);
        expect(shouldClearPdfPageSelection(externalLink)).toBe(true);
        expect(shouldClearPdfPageSelection(nonNavigableChild)).toBe(false);
    });
});
