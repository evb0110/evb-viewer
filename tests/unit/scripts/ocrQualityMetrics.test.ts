import { describe, expect, it } from 'vitest';
import {
    buildOcrQualityCaseCatalog,
    compareWordBoxesAndConfidence,
    countSyriacWords,
    editDistance,
    evaluateCheckpointWordQuality,
    evaluateEarlyPrintReading,
    evaluateSyriacHistoricalReading,
    measureOcrQuality,
    measureUnicodeMarks,
    normalizeFaithfulOcrText,
    normalizeCompatibilityOcrText,
    OCR_QUALITY_SUBSETS,
    parseOcrQualityCorpusArgs,
    resolveOcrQualitySelection,
    retainsCriticalToken,
    tokenizeFaithfulOcrWords,
    tokenizeOcrWords,
    wordsReadRight,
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

    it('counts only the original marks on aligned base letters', () => {
        const reading = (a: string, b: string) => measureUnicodeMarks(a, b);
        expect(reading('בַ', 'בָ')).toMatchObject({ expected: 1, actual: 1, missing: 1, extra: 1, retainedRatio: 0 });
        expect(reading('בַב', 'בבַ').retainedRatio).toBe(0);
        expect(reading('café', 'cafe').retainedRatio).toBe(0);
        expect(reading('café', 'caafe\u0301').retainedRatio).toBe(1);
        expect(reading('שָׁ', 'שָ')).toMatchObject({ expected: 2, actual: 1, missing: 1, retainedRatio: 0.5 });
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

    it('supports special early-print and Syriac fixture cases and expands sub-languages in selection', () => {
        const extendedCatalog = buildOcrQualityCaseCatalog({
            legacyCases: [{ id: 'faded-english-receipt', language: 'eng' }],
            languageCodes: ['eng', 'ell', 'grc', 'syr'],
            mixedDocuments: [{ id: 'mixed-rtl-scripts', selectedLanguages: ['ara', 'heb', 'syr'] }],
            specialCases: [
                {
                    id: 'early-print-breviary-1677',
                    kind: 'early-print',
                    languages: ['lat'],
                    requiredModels: ['lat', 'ita_old', 'fra', 'lat_dictionary'],
                },
                {
                    id: 'syriac-eusebius-p40',
                    kind: 'syriac-fixture',
                    languages: ['syr'],
                    requiredModels: ['syr'],
                },
            ],
        });

        const ellSelection = resolveOcrQualitySelection(['ell-p1-v1'], extendedCatalog);
        expect(ellSelection.requiredModels).toEqual(['ell', 'grc']);

        const specialSelection = resolveOcrQualitySelection(['early-print-breviary-1677', 'syriac-eusebius-p40'], extendedCatalog);
        expect(specialSelection.cases.map((entry) => entry.kind)).toEqual(['early-print', 'syriac-fixture']);
        expect(specialSelection.requiredModels).toEqual(['lat', 'ita_old', 'fra', 'lat_dictionary', 'syr']);
    });
});

describe('OCR checkpoint box, confidence, early-print and Syriac quality checks', () => {
    it('evaluates early-print long-s, ligature and real-f invariants without weakening thresholds', () => {
        const gt = [
            'OFFICIUM fit duplex in diebus à Feria',
            'quinta in Cœna Domini uſque ad Feriam iij.',
            'Paſchæ in feſto Chriſti & Eccleſiæ hæc Sanctorum',
            'Defunctorum depoſitionis prædicta Officium fit Duplex',
            'totum Officium fit de Duplici.',
        ].join('\n');

        expect(wordsReadRight(gt, gt)).toBe(1);
        const good = evaluateEarlyPrintReading(gt, gt);
        expect(good.passed).toBe(true);
        expect(good.missingWords).toEqual([]);
        expect(good.forbiddenMisreads).toEqual([]);
        expect(good.officiumFitCount).toBe(2);

        const broken = evaluateEarlyPrintReading(gt, gt.replace('uſque', 'ufque').replace('Officium fit', 'Officium ſit'));
        expect(broken.passed).toBe(false);
        expect(broken.missingWords).toContain('uſque');
        expect(broken.forbiddenMisreads).toContain('ufque');
        expect(broken.officiumFitCount).toBe(1);
    });

    it('evaluates Syriac historical reading coverage, anchor retention, and confidence floor', () => {
        const anchors = ['ܒܛܝܠܘܬܐ', 'ܡܡܙܓܐܝܬ', 'ܦܘܠܚܢܐ', 'ܒܫܘܠܛܢܐ', 'ܫܘܒܩܢܐ', 'ܐܫܬܚܠܦ', 'ܠܡܥܒܕ'];
        const fullText = [...anchors, ...Array.from({ length: 160 }, () => 'ܕܐܠܗܐ')].join(' ');
        expect(countSyriacWords(fullText)).toBe(167);

        const passing = evaluateSyriacHistoricalReading({
            rawText: fullText,
            viewerText: fullText,
            popplerText: fullText,
            meanConfidence: 78.5,
        });
        expect(passing.passed).toBe(true);
        expect(passing.missingAnchors).toEqual([]);

        const failing = evaluateSyriacHistoricalReading({
            rawText: fullText,
            viewerText: 'ܒܛܝܠܘܬܐ',
            popplerText: fullText.replace('ܫܘܒܩܢܐ', ''),
            meanConfidence: 62,
        });
        expect(failing.passed).toBe(false);
        expect(failing.missingAnchors).toContain('ܫܘܒܩܢܐ');
        expect(failing.failures.some((msg) => msg.includes('viewerText'))).toBe(true);
        expect(failing.failures.some((msg) => msg.includes('mean confidence'))).toBe(true);
    });

    it('bounds confidence boxes against the same page raster as the text layer', () => {
        const bbox = [0, 0, 100, 50];
        const check = (confidenceBox: number[]) =>
            evaluateCheckpointWordQuality({
                layer: { rasterWidthPx: 100, rasterHeightPx: 50, blocks: [{ lines: [{ words: [{ text: 'A', bbox }] }] }] },
                text: 'A',
                words: [{ text: 'A', bbox: confidenceBox, confidence: 96 }],
                meanConfidence: 96,
            });
        expect(check(bbox)).toMatchObject({ passed: true, invalidBoxCount: 0 });
        for (const outside of [
            [100, 0, 200, 50],
            [0, 1, 100, 51],
            [-1, 0, 99, 50],
        ]) {
            expect(check(outside)).toMatchObject({ passed: false, invalidBoxCount: 1 });
        }
    });

    it('validates checkpoint word boxes, confidences, and layer text integrity', () => {
        const valid = evaluateCheckpointWordQuality({
            layer: {
                rasterWidthPx: 1000,
                rasterHeightPx: 500,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [10, 20, 200, 50],
                                words: [
                                    { text: 'Hello', bbox: [10, 20, 90, 50], spaceAfter: true },
                                    { text: 'world', bbox: [100, 20, 200, 50], spaceAfter: false },
                                ],
                            },
                        ],
                    },
                ],
            },
            text: 'Hello world',
            words: [
                { text: 'Hello', bbox: [10, 20, 90, 50], confidence: 96 },
                { text: 'world', bbox: [100, 20, 200, 50], confidence: 92 },
            ],
            meanConfidence: 94,
            expectNonEmpty: true,
        });
        expect(valid).toMatchObject({
            passed: true,
            wordCount: 2,
            layerWordCount: 2,
            meanConfidence: 94,
            minConfidence: 92,
            maxConfidence: 96,
            invalidBoxCount: 0,
            invalidConfidenceCount: 0,
            layerTextMatches: true,
        });

        const invalid = evaluateCheckpointWordQuality({
            layer: {
                rasterWidthPx: 100,
                rasterHeightPx: 100,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [0, 0, 120, 50],
                                words: [{ text: 'Oops', bbox: [10, 20, 150, 50], spaceAfter: false }],
                            },
                        ],
                    },
                ],
            },
            text: 'Different text',
            words: [{ text: 'Oops', bbox: [50, 20, 40, 50], confidence: 120 }],
            meanConfidence: 80,
            expectNonEmpty: true,
        });
        expect(invalid.passed).toBe(false);
        expect(invalid.invalidLayerBoxCount).toBe(1);
        expect(invalid.invalidWordBoxCount).toBe(1);
        expect(invalid.invalidConfidenceCount).toBe(1);
        expect(invalid.layerTextMatches).toBe(false);

        const blankControl = evaluateCheckpointWordQuality({
            layer: null,
            text: '',
            words: [],
            meanConfidence: null,
            expectNonEmpty: false,
        });
        expect(blankControl.passed).toBe(true);
    });

    it('compares reference and actual word boxes and confidences using the S8 IoU matching metric', () => {
        const ref = [
            { text: 'Alpha', bbox: [10, 10, 100, 40] as const, confidence: 94 },
            { text: 'Beta', bbox: [110, 10, 200, 40] as const, confidence: 88 },
        ];
        const actual = [
            { text: 'Alpha', bbox: [10, 10, 100, 40] as const, confidence: 93 },
            { text: 'Beta', bbox: [112, 10, 200, 40] as const, confidence: 90 },
        ];
        const match = compareWordBoxesAndConfidence(ref, actual);
        expect(match).toMatchObject({
            exactBoxCount: 1,
            matchedCount: 2,
            unmatchedReferenceCount: 0,
            unmatchedActualCount: 0,
            textMatches: true,
            confidenceMae: 1.5,
        });

        const missed = compareWordBoxesAndConfidence(ref, [actual[0]!]);
        expect(missed.unmatchedReferenceCount).toBe(1);
        expect(missed.confidenceMae).toBeGreaterThan(50);
    });
});
