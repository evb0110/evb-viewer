import { describe, expect, it } from 'vitest';
import type { TOcrTextSupersessionPolicy } from '@contracts/electronApiOcr';
import type { IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';
import { formatExistingTextProbeFailure } from '@ocr-core/ocrPageSelection';
import { selectOcrPagesByExistingText } from '@ocr-core/selectOcrPagesByExistingText';

function pages(pageNumbers: readonly number[]) {
    return pageNumbers.map((pageNumber) => ({ pageNumber, languages: ['eng'] }));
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
    return { selection, logs };
}

describe('OCR page selection notices', () => {
    it('names the failed probe pages without deciding what happens to them', () => {
        expect(formatExistingTextProbeFailure(1, 256, 'worker exited')).toBe('Existing-text probe failed for pages 1-256: worker exited');
        expect(formatExistingTextProbeFailure(7, 7, 'bad xref')).toBe('Existing-text probe failed for page 7: bad xref');
    });

    it('reports 500 pages scheduled without a probe as one warning and one log line', () => {
        const pageNumbers = Array.from({ length: 500 }, (_, index) => index + 1);

        const { selection, logs } = selectWithoutProbe(pageNumbers, 'replace-all');

        expect(selection.pages).toHaveLength(500);
        expect(selection.diagnostics).toEqual([]);
        const expected = 'Scheduled pages 1-500: existing-text probe was unavailable under replace-all policy';
        expect(selection.warnings).toEqual([expected]);
        expect(logs).toEqual([['warn', expected]]);
    });

    it('splits skipped pages at gaps and keeps a diagnostic per page', () => {
        const { selection, logs } = selectWithoutProbe([1, 2, 3, 5], 'missing-only');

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
        const evbLayer = new Map([1, 2, 4].map((pageNumber) => [pageNumber, visibility(pageNumber, { evbOcrLayer: true })] as const));

        const { selection } = selectWithoutProbe([1, 2, 3, 4], 'replace-evb', evbLayer);

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([1, 2, 4]);
        expect(selection.warnings).toEqual([
            'Scheduled pages 1-2: existing-text probe was unavailable under replace-evb policy',
            'Skipped page 3: existing-text probe was unavailable under replace-evb policy',
            'Scheduled page 4: existing-text probe was unavailable under replace-evb policy',
        ]);
    });

    it('schedules available empty text after the visibility probe failed', () => {
        const selection = selectOcrPagesByExistingText({
            pages: pages([1]),
            supersessionPolicy: 'missing-only',
            visibility: new Map(),
            texts: new Map([[1, '']]),
        });

        expect(selection).toEqual({ pages: pages([1]), diagnostics: [], warnings: [] });
    });

    it('keeps a known EVB layer under missing-only when extracted text is unavailable', () => {
        const evbLayer = new Map([[1, visibility(1, { evbOcrLayer: true })]]);

        const { selection } = selectWithoutProbe([1], 'missing-only', evbLayer);

        expect(selection.pages).toEqual([]);
        expect(selection.warnings).toEqual(['Skipped page 1: existing-text probe was unavailable under missing-only policy']);
    });

    it('reports the writer refusal under replace-all when extracted text is unavailable', () => {
        const nativeVisibility = new Map([[1, visibility(1, { unsupported: 'text clipping cannot be preserved' })]]);

        const { selection } = selectWithoutProbe([1], 'replace-all', nativeVisibility);

        const message = 'Skipped page 1: its existing text cannot be replaced safely (text clipping cannot be preserved)';
        expect(selection.pages).toEqual([]);
        expect(selection.warnings).toEqual([message]);
        expect(selection.diagnostics).toEqual([{ pageNumber: 1, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning', message }]);
    });

    it('schedules repair of an EVB layer in an unsupported script when English OCR runs', () => {
        const selection = selectOcrPagesByExistingText({
            pages: pages([1]),
            supersessionPolicy: 'missing-only',
            visibility: new Map([[1, visibility(1, { evbOcrLayer: true })]]),
            texts: new Map([[1, '漢字文本 日語文字']]),
        });

        expect(selection.pages).toEqual(pages([1]));
    });

    it('keeps distinct warnings for neighbouring skips and preserves the hybrid deduplication reason', () => {
        const selection = selectOcrPagesByExistingText({
            pages: pages([1, 2]),
            supersessionPolicy: 'missing-only',
            visibility: new Map([[2, visibility(2, { paintedText: true })]]),
            texts: new Map([[2, 'Folio']]),
            textBoxes: new Map([[2, []]]),
        });

        const hybridWarning =
            'Skipped page 2: visible painted text could not be deduplicated safely (painted-text geometry probe returned no word boxes)';
        expect(selection.pages).toEqual([]);
        expect(selection.warnings).toEqual([
            'Skipped page 1: existing-text probe was unavailable under missing-only policy',
            hybridWarning,
        ]);
        expect(selection.diagnostics).toContainEqual({
            pageNumber: 2,
            code: 'OCR_EXISTING_TEXT_SKIPPED',
            severity: 'warning',
            message: hybridWarning,
        });
    });

    it('uses writer visibility to distinguish a foreign hidden layer from unsafe or inconclusive pages without a probe', () => {
        const visibilityByPage = new Map<number, IPdfOcrPageTextVisibility>([
            [2, visibility(2)],
            [3, visibility(3, { evbOcrLayer: true })],
            [4, visibility(4, { evbOcrLayer: true, hiddenText: true })],
            [5, visibility(5, { paintedText: true, hiddenText: true })],
            [6, visibility(6, { hiddenText: true, uncertain: 'hidden text inside a Form XObject is not removed by OCR replacement' })],
            [7, visibility(7, { hiddenText: true, unsupported: 'hidden text shares a content stream with an inline image' })],
            [8, visibility(8, { hiddenText: true })],
        ]);

        const missingOnly = selectWithoutProbe([1, 2, 3, 4, 5, 6, 7, 8], 'missing-only', visibilityByPage).selection;
        expect(missingOnly.pages.map((page) => page.pageNumber)).toEqual([8]);
        expect(missingOnly.diagnostics.map((diagnostic) => diagnostic.pageNumber)).toEqual([1, 2, 3, 4, 5, 6, 7]);
        expect(missingOnly.diagnostics.find((diagnostic) => diagnostic.pageNumber === 7)?.message).toBe(
            'Skipped page 7: its existing text cannot be replaced safely (hidden text shares a content stream with an inline image)',
        );
        expect(missingOnly.warnings).toEqual([
            'Skipped pages 1-6: existing-text probe was unavailable under missing-only policy',
            'Skipped page 7: its existing text cannot be replaced safely (hidden text shares a content stream with an inline image)',
            'Scheduled page 8: existing-text probe was unavailable under missing-only policy',
        ]);

        const replaceEvb = selectWithoutProbe([1, 2, 3, 4, 5, 6, 7, 8], 'replace-evb', visibilityByPage).selection;
        expect(replaceEvb.pages.map((page) => page.pageNumber)).toEqual([3, 4, 8]);
        expect(replaceEvb.diagnostics.map((diagnostic) => diagnostic.pageNumber)).toEqual([1, 2, 5, 6, 7]);

        const replaceAll = selectWithoutProbe([1, 2, 3, 4, 5, 6, 7, 8], 'replace-all', visibilityByPage).selection;
        expect(replaceAll.pages.map((page) => page.pageNumber)).toEqual([1, 2, 3, 4, 8]);
        expect(replaceAll.diagnostics.map((diagnostic) => diagnostic.pageNumber)).toEqual([5, 6, 7]);
    });
});
