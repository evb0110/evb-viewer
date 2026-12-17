import { describe, expect, it } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import {
    buildEngineOcrOptions,
    collectOcrSelectionModels,
    filterValidOcrModelCodes,
    getFirstOcrSelectionPage,
    getOcrPageSelectionCount,
    parseValidOcrSha256,
    toEngineOcrPageSelection,
    toOcrDiagnostics,
} from '@contracts/ocrJob';

describe('OCR engine job contract helpers', () => {
    it('normalizes legacy arrays and scalar selections to engine OcrPageSelection', () => {
        expect(
            toEngineOcrPageSelection([
                { pageNumber: requirePageNumber(2), languages: ['eng'] },
                { pageNumber: requirePageNumber(5), languages: ['rus'] },
            ]),
        ).toEqual({
            kind: 'pages',
            pages: [
                { pageNumber: 2, languages: ['eng'] },
                { pageNumber: 5, languages: ['rus'] },
            ],
        });
        expect(toEngineOcrPageSelection({ kind: 'all', pageCount: 4, languages: ['eng'] })).toEqual({
            kind: 'all',
            pageCount: 4,
            languages: ['eng'],
        });
        expect(toEngineOcrPageSelection({ kind: 'range', firstPage: 2, lastPage: 4, languages: ['fra'] })).toEqual({
            kind: 'range',
            firstPage: 2,
            lastPage: 4,
            languages: ['fra'],
        });
        expect(
            toEngineOcrPageSelection({
                kind: 'ranges',
                ranges: [
                    { firstPage: 1, lastPage: 2 },
                    { firstPage: 5, lastPage: 6 },
                ],
                languages: ['deu'],
            }),
        ).toEqual({
            kind: 'ranges',
            ranges: [
                { firstPage: 1, lastPage: 2 },
                { firstPage: 5, lastPage: 6 },
            ],
            languages: ['deu'],
        });
    });

    it('counts pages and identifies the first page across all selection variants', () => {
        expect(getOcrPageSelectionCount({ kind: 'all', pageCount: 7, languages: ['eng'] })).toBe(7);
        expect(getFirstOcrSelectionPage({ kind: 'all', pageCount: 7, languages: ['eng'] })).toBe(1);

        expect(getOcrPageSelectionCount({ kind: 'range', firstPage: 3, lastPage: 6, languages: ['eng'] })).toBe(4);
        expect(getFirstOcrSelectionPage({ kind: 'range', firstPage: 3, lastPage: 6, languages: ['eng'] })).toBe(3);

        const ranges = {
            kind: 'ranges' as const,
            ranges: [
                { firstPage: 2, lastPage: 3 },
                { firstPage: 8, lastPage: 10 },
            ],
            languages: ['eng'],
        };
        expect(getOcrPageSelectionCount(ranges)).toBe(5);
        expect(getFirstOcrSelectionPage(ranges)).toBe(2);
    });

    it('collects required models with sublanguages and eligible optional early-print models', () => {
        expect(collectOcrSelectionModels({ kind: 'all', pageCount: 2, languages: ['eng'] })).toEqual({
            requestedLanguages: ['eng'],
            requiredModels: ['eng'],
            optionalModels: ['ita_old', 'fra'],
        });
        expect(collectOcrSelectionModels({ kind: 'all', pageCount: 2, languages: ['fra'] })).toEqual({
            requestedLanguages: ['fra'],
            requiredModels: ['fra'],
            optionalModels: ['ita_old'],
        });
        expect(collectOcrSelectionModels({ kind: 'all', pageCount: 2, languages: ['lat'] })).toEqual({
            requestedLanguages: ['lat'],
            requiredModels: ['lat'],
            optionalModels: ['ita_old', 'fra', 'lat_dictionary'],
        });
        expect(collectOcrSelectionModels({ kind: 'all', pageCount: 2, languages: ['ell'] })).toEqual({
            requestedLanguages: ['ell'],
            requiredModels: ['ell', 'grc'],
            optionalModels: [],
        });
        expect(collectOcrSelectionModels({ kind: 'all', pageCount: 2, languages: ['eng', 'rus'] })).toEqual({
            requestedLanguages: ['eng', 'rus'],
            requiredModels: ['eng', 'rus'],
            optionalModels: [],
        });
    });

    it('builds engine OcrOptions and narrows model codes and SHA-256 hashes', () => {
        expect(
            buildEngineOcrOptions(
                { kind: 'range', firstPage: 1, lastPage: 3, languages: ['eng'] },
                {
                    renderDpi: 300,
                    qualityProfile: 'accurate',
                    preprocessingMode: 'clean',
                    pageSegmentationMode: 6,
                    supersessionPolicy: 'replace-all',
                    replaceAllAcknowledged: true,
                },
                ['eng', 'ita_old'],
                { selectOnly: true },
            ),
        ).toEqual({
            pages: { kind: 'range', firstPage: 1, lastPage: 3, languages: ['eng'] },
            models: ['eng', 'ita_old'],
            selectOnly: true,
            renderDpi: 300,
            qualityProfile: 'accurate',
            preprocessingMode: 'clean',
            pageSegmentationMode: 6,
            supersessionPolicy: 'replace-all',
            replaceAllAcknowledged: true,
        });

        expect(filterValidOcrModelCodes(['eng', 'unknown', 'ita_old', 'eng'])).toEqual(['eng', 'ita_old']);
        expect(parseValidOcrSha256('a'.repeat(64))).toBe('a'.repeat(64));
        expect(parseValidOcrSha256('not-a-sha')).toBeUndefined();
        expect(
            toOcrDiagnostics([
                { code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 2 },
                { code: 'OCR_NO_TEXT_RECOGNIZED', severity: 'warning', message: 'blank' },
            ]),
        ).toEqual([
            { code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 2 },
            { code: 'OCR_NO_TEXT_RECOGNIZED', severity: 'warning', message: 'blank' },
        ]);
    });
});
