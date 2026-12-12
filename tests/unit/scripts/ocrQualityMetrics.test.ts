import { describe, expect, it } from 'vitest';
import {
    buildOcrQualityCaseCatalog,
    editDistance,
    measureOcrQuality,
    normalizeFaithfulOcrText,
    normalizeCompatibilityOcrText,
    OCR_QUALITY_SUBSETS,
    parseOcrQualityCorpusArgs,
    resolveOcrQualitySelection,
    retainsCriticalToken,
    tokenizeFaithfulOcrWords,
    tokenizeOcrWords,
} from '@scripts/ocrQualityMetrics.mjs';
import { numericOcrTokens } from '@scripts/ocrWordTokens.mjs';

describe('OCR quality metrics', () => {
    it('normalizes multilingual whitespace and dash variants without dropping identifiers', () => {
        expect(normalizeCompatibilityOcrText('  СЧЁТ\nQ7\u20112026  ')).toBe('счёт q7-2026');
        expect(tokenizeOcrWords('СЧЁТ Q7-2026 / 73.45')).toEqual(['счёт', 'q7-2026', '73.45']);
    });

    it('calculates character and word edit rates over Unicode code points', () => {
        expect(editDistance(Array.from('счёт'), Array.from('счет'))).toBe(1);
        expect(measureOcrQuality('alpha beta', 'alpha zeta').faithful).toMatchObject({
            cer: 0.1,
            wer: 0.5,
        });
    });

    it('uses NFC scalar sequences for the faithful score and keeps compatibility scoring explicit', () => {
        const result = measureOcrQuality('Invoice ABC', 'invoice abc');

        expect(result.faithful).toMatchObject({
            cer: expect.any(Number),
            wer: expect.any(Number),
            normalization: 'NFC',
            denominator: {
                cer: 11,
                wer: 2,
            },
            referenceEmpty: false,
        });
        expect(result.faithful.cer).toBeGreaterThan(0);
        expect(result.compatibility).toMatchObject({
            cer: 0,
            wer: 0,
            normalization: 'NFKC + lowercase(und) + Unicode dash folding',
            denominator: {
                cer: 11,
                wer: 2,
            },
        });
        expect(result.compatibility.cer).toBe(0);
    });

    it('treats canonically equivalent text as equal while preserving marks, digits and punctuation errors', () => {
        expect(normalizeFaithfulOcrText('e\u0301lan')).toBe('élan');
        expect(measureOcrQuality('e\u0301lan', 'élan').faithful.cer).toBe(0);
        expect(measureOcrQuality('Version １２３.', 'Version 123').faithful.cer).toBeGreaterThan(0);
        expect(measureOcrQuality('Version 123.', 'Version 124.').faithful.cer).toBeGreaterThan(0);
        expect(measureOcrQuality('Total: 42.', 'Total 42').faithful.cer).toBeGreaterThan(0);
        expect(measureOcrQuality('قَالَ', 'قَال').faithful.cer).toBeGreaterThan(0);
        expect(measureOcrQuality('A😀', 'A😀').faithful.denominator.cer).toBe(2);
    });

    it('keeps combining marks attached in Arabic, Hebrew, Syriac, Greek and Vietnamese words', () => {
        expect(tokenizeFaithfulOcrWords('قَالَ שָׁלוֹם ܫܠܵܡܵܐ ἄνθρωπος Tiếng Việt')).toEqual(['قَالَ', 'שָׁלוֹם', 'ܫܠܵܡܵܐ', 'ἄνθρωπος', 'Tiếng', 'Việt']);
        expect(tokenizeFaithfulOcrWords('قَالَ')).toHaveLength(1);

        for (const [expected, actual] of [
            ['قَالَ', 'قَال'],
            ['שָׁלוֹם', 'שלום'],
            ['ܫܠܵܡܵܐ', 'ܫܠܡܐ'],
            ['ἄνθρωπος', 'ανθρωπος'],
            ['Tiếng Việt', 'Tieng Viet'],
        ]) {
            expect(measureOcrQuality(expected, actual).faithful.cer).toBeGreaterThan(0);
        }
    });

    it('reports inserted text against an empty reference instead of hiding it', () => {
        const result = measureOcrQuality('', 'OCR');

        expect(result.faithful).toMatchObject({
            referenceEmpty: true,
            insertedTextWithEmptyReference: true,
            denominator: {
                cer: 1,
                wer: 1,
            },
            cer: 3,
            wer: 1,
        });
    });

    it('checks whole identifiers alongside standalone numbers in multilingual fixtures', () => {
        expect(numericOcrTokens('No. 417-A, 417-B, 208-К, 3.14, 9, 9')).toEqual(['417-A', '417-B', '208-К', '3.14', '9']);
    });

    it('requires exact normalized critical-token retention', () => {
        expect(retainsCriticalToken('Invoice INV\u20112048 total', 'inv-2048')).toBe(true);
        expect(retainsCriticalToken('Invoice INV-204B total', 'INV-2048')).toBe(false);
        expect(retainsCriticalToken('Archive box 190', '19')).toBe(false);
    });
});

describe('OCR quality corpus CLI case selection', () => {
    const sampleCatalog = buildOcrQualityCaseCatalog({
        legacyCases: [
            { id: 'faded-english-receipt', language: 'eng' },
            { id: 'speckled-russian-notice', language: 'rus' },
            { id: 'mixed-language-archive-label', language: 'eng+rus' },
        ],
        languageCodes: ['eng', 'fra', 'deu', 'rus', 'ara', 'heb', 'syr'],
        mixedDocuments: [
            { id: 'mixed-rtl-scripts', selectedLanguages: ['ara', 'heb', 'syr'] },
            { id: 'blank-control', selectedLanguages: [], control: 'blank' },
            { id: 'image-only-control', selectedLanguages: [], control: 'image-only' },
        ],
    });

    it('defaults to full mode when no selection flags are provided', () => {
        expect(parseOcrQualityCorpusArgs([])).toEqual({
            mode: 'full',
            subset: null,
            requestedCaseIds: [],
            reportJsonPath: null,
        });
    });

    it('parses --subset nightly and prunes required models to eng, rus, and heb only', () => {
        const parsed = parseOcrQualityCorpusArgs(['--subset', 'nightly', '--report-json', '.devkit/tmp/report.json']);
        expect(parsed).toEqual({
            mode: 'selected',
            subset: 'nightly',
            requestedCaseIds: [...OCR_QUALITY_SUBSETS.nightly],
            reportJsonPath: '.devkit/tmp/report.json',
        });

        const resolved = resolveOcrQualitySelection(parsed.requestedCaseIds, sampleCatalog);
        expect(resolved.cases.map((entry) => entry.id)).toEqual([
            'faded-english-receipt',
            'mixed-language-archive-label',
            'heb-p2-v2',
            'blank-control',
        ]);
        expect(resolved.requiredModels).toEqual(['eng', 'rus', 'heb']);
    });

    it('parses --cases, --case, and inline = forms while deduplicating case IDs', () => {
        const parsed = parseOcrQualityCorpusArgs([
            '--cases=faded-english-receipt,heb-p2-v2',
            '--case',
            'blank-control',
            '--case=heb-p2-v2',
            '--report-json=/tmp/ocr.json',
        ]);
        expect(parsed).toEqual({
            mode: 'selected',
            subset: null,
            requestedCaseIds: ['faded-english-receipt', 'heb-p2-v2', 'blank-control'],
            reportJsonPath: '/tmp/ocr.json',
        });

        const resolved = resolveOcrQualitySelection(parsed.requestedCaseIds, sampleCatalog);
        expect(resolved.requiredModels).toEqual(['eng', 'heb']);
    });

    it('fails closed on unknown case IDs, unknown subsets, unknown flags, and missing values', () => {
        expect(() => resolveOcrQualitySelection(['heb-p2-v2', 'nonexistent-case'], sampleCatalog)).toThrow(
            /Unknown OCR quality case ID\(s\): nonexistent-case/u,
        );
        expect(() => resolveOcrQualitySelection([], sampleCatalog)).toThrow(/At least one OCR quality case ID/u);
        expect(() => parseOcrQualityCorpusArgs(['--subset', 'unknown'])).toThrow(/Unknown OCR quality subset "unknown"/u);
        expect(() => parseOcrQualityCorpusArgs(['--bogus'])).toThrow(/Unknown OCR quality corpus argument: --bogus/u);
        expect(() => parseOcrQualityCorpusArgs(['--cases', ''])).toThrow(/--cases requires a value/u);
        expect(() => parseOcrQualityCorpusArgs(['--cases=, ,'])).toThrow(/--cases requires at least one case ID/u);
        expect(() => parseOcrQualityCorpusArgs(['--report-json'])).toThrow(/--report-json requires a value/u);
    });
});
