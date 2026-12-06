import {describe, expect, it} from 'vitest';
import type {TOcrTextSupersessionPolicy} from '@contracts/electronApiOcr';
import type {IPdfOcrPageTextVisibility} from '@contracts/pdfOcrTextVisibility';
import {formatExistingTextProbeFailure} from '@ocr-core/ocrPageSelection';
import {selectOcrPagesByExistingText} from '@ocr-core/selectOcrPagesByExistingText';

function pages(pageNumbers: readonly number[]) {
    return pageNumbers.map((pageNumber) => ({pageNumber, languages: ['eng']}));
}

function visibility(pageNumber: number, overrides: Partial<IPdfOcrPageTextVisibility> = {}): IPdfOcrPageTextVisibility {
    return {
        pageNumber,
        evbOcrLayer: false,
        paintedText: false,
        hiddenText: false,
        uncertain: null,
        unsupported: null,
        evbOcrLines: null,
        imageCoverage: 1,
        bitonalImageCoverage: 0,
        rotation: 0,
        ...overrides,
    };
}

/** Selects `pageNumbers` as if the existing-text probe read none of them. */
function selectWithoutProbe(
    pageNumbers: readonly number[],
    supersessionPolicy: TOcrTextSupersessionPolicy,
    visibilityByPage = new Map<number, IPdfOcrPageTextVisibility>(),
) {
    const logs: Array<[string, string]> = [];
    const selection = selectOcrPagesByExistingText({
        pages: pages(pageNumbers),
        supersessionPolicy,
        visibility: visibilityByPage,
        texts: new Map(),
        log: (level, message) => logs.push([level, message]),
    });
    return {selection, logs};
}

describe('OCR page selection notices', () => {
    it('names the failed probe pages without deciding what happens to them', () => {
        expect(formatExistingTextProbeFailure(1, 256, 'worker exited')).toBe('Existing-text probe failed for pages 1-256: worker exited');
        expect(formatExistingTextProbeFailure(7, 7, 'bad xref')).toBe('Existing-text probe failed for page 7: bad xref');
    });

    it('reports 500 pages scheduled without a probe as one warning and one log line', () => {
        const pageNumbers = Array.from({length: 500}, (_, index) => index + 1);

        const {selection, logs} = selectWithoutProbe(pageNumbers, 'replace-all');

        expect(selection.pages).toHaveLength(500);
        expect(selection.diagnostics).toEqual([]);
        const expected = 'Scheduled pages 1-500: existing-text probe was unavailable under replace-all policy';
        expect(selection.warnings).toEqual([expected]);
        expect(logs).toEqual([['warn', expected]]);
    });

    it('splits skipped pages at gaps and keeps a diagnostic per page', () => {
        const {selection, logs} = selectWithoutProbe([1, 2, 3, 5], 'missing-only');

        expect(selection.pages).toEqual([]);
        expect(selection.warnings).toEqual([
            'Skipped pages 1-3: existing-text probe was unavailable under missing-only policy',
            'Skipped page 5: existing-text probe was unavailable under missing-only policy',
        ]);
        expect(logs).toEqual(selection.warnings.map((message) => ['warn', message]));
        expect(selection.diagnostics.map((diagnostic) => [diagnostic.pageNumber, diagnostic.severity, diagnostic.message])).toEqual([
            [1, 'warning', 'Skipped page 1: existing-text probe was unavailable under missing-only policy'],
            [2, 'warning', 'Skipped page 2: existing-text probe was unavailable under missing-only policy'],
            [3, 'warning', 'Skipped page 3: existing-text probe was unavailable under missing-only policy'],
            [5, 'warning', 'Skipped page 5: existing-text probe was unavailable under missing-only policy'],
        ]);
    });

    it('starts a new line where the outcome changes between neighbouring pages', () => {
        const evbLayer = new Map([1, 2, 4].map((pageNumber) => [pageNumber, visibility(pageNumber, {evbOcrLayer: true})] as const));

        const {selection} = selectWithoutProbe([1, 2, 3, 4], 'replace-evb', evbLayer);

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([1, 2, 4]);
        expect(selection.warnings).toEqual([
            'Scheduled pages 1-2: existing-text probe was unavailable under replace-evb policy',
            'Skipped page 3: existing-text probe was unavailable under replace-evb policy',
            'Scheduled page 4: existing-text probe was unavailable under replace-evb policy',
        ]);
    });
});
