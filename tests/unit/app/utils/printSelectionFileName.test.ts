import { describe, expect, it } from 'vitest';
import { buildPrintSelectionFileName } from '@app/utils/buildPrintSelectionFileName';

const formatters = {
    formatPage: (page: number) => `page ${String(page)}`,
    formatPages: (pages: string) => `pages ${pages}`,
    formatSelection: (selection: { count: number; first: number; last: number; fingerprint: string }) =>
        `pages ${String(selection.count)}-selected_${String(selection.first)}-to-${String(selection.last)}` +
        `_id-${selection.fingerprint}`,
};

function buildFileName(options?: { fileName?: string | null; pageNumbers?: number[]; totalPages?: number }) {
    return buildPrintSelectionFileName({
        fileName: options?.fileName ?? 'document.pdf',
        pageNumbers: options?.pageNumbers,
        totalPages: options?.totalPages ?? 20,
        ...formatters,
    });
}

describe('print selection file names', () => {
    it('keeps the source name when all pages are printed', () => {
        expect(buildFileName()).toBe('document.pdf');
        expect(
            buildFileName({
                pageNumbers: [3, 1, 2],
                totalPages: 3,
            }),
        ).toBe('document.pdf');
    });

    it('sanitizes and bounds all-page print names without adding a page label', () => {
        const longStem = `folder/${'Ա'.repeat(240)}:approved`;
        const fileName = buildFileName({ fileName: longStem });

        expect(new TextEncoder().encode(fileName).byteLength).toBeLessThanOrEqual(180);
        expect(fileName.length).toBeLessThanOrEqual(180);
        expect(fileName).toMatch(/~\.pdf$/u);
        expect(fileName).not.toContain(':');
        expect(buildFileName({ fileName: 'notes' })).toBe('notes.pdf');
    });

    it('compresses contiguous page selections into a range', () => {
        const pageNumbers = [6, 4, 5];

        expect(buildFileName({ pageNumbers })).toBe('document - pages 4-6.pdf');
    });

    it('joins disjoint ranges with underscores instead of commas', () => {
        const pageNumbers = [12, 4, 5, 6, 8, 11, 4];
        const fileName = buildFileName({ pageNumbers });

        expect(fileName).toBe('document - pages 4-6_8_11-12.pdf');
        expect(fileName).not.toContain(',');
    });

    it('sanitizes Windows-forbidden source characters without removing legal commas', () => {
        expect(
            buildFileName({
                fileName: 'budget: final, approved?.pdf',
                pageNumbers: [1, 2],
            }),
        ).toBe('budget_ final, approved_ - pages 1-2.pdf');
    });

    it('guards reserved Windows device names in modified suggestions', () => {
        expect(
            buildFileName({
                fileName: 'C:\\incoming\\CON.pdf',
                pageNumbers: [1, 2],
            }),
        ).toBe('_CON - pages 1-2.pdf');
    });
});
