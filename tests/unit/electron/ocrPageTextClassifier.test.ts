import { readFileSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { decodePdfOcrTextVisibilityReport, type IPdfOcrLayerLine, type IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';
import { readOcrLayerLayout, strongTextDirection } from '@ocr-core/readOcrLayerLayout';
import { AVAILABLE_OCR_LANGUAGES, type TOcrLanguageScript } from '@contracts/ocrLanguages';
import { classifyOcrPageText, hasOcrScriptLetter, shouldOcrClassifiedPage } from '@ocr-core/pageTextClassifier';
import { selectOcrPagesByExistingText } from '@ocr-core/selectOcrPagesByExistingText';
import {
    MIXED_COLUMN_PAGE,
    MIXED_COLUMN_PARAGRAPHS,
    RTL_TWO_COLUMN_PAGE,
    RTL_TWO_COLUMN_PARAGRAPHS,
} from '@tests/helpers/rtlOcrLayerLines';

function visibility(overrides: Partial<IPdfOcrPageTextVisibility> = {}): IPdfOcrPageTextVisibility {
    return {
        pageNumber: 1,
        evbOcrLayer: false,
        paintedText: false,
        hiddenText: false,
        uncertain: null,
        unsupported: null,
        evbOcrLines: null,
        imageCoverage: 0,
        bitonalImageCoverage: 0,
        rotation: 0,
        ...overrides,
    };
}

const visible = visibility({ paintedText: true });
const hidden = visibility({ hiddenText: true });
const evbLayer = visibility({ evbOcrLayer: true });

describe('OCR page text classification and supersession', () => {
    it('decodes the native text-visibility report both languages read', async () => {
        const fixture: unknown = JSON.parse(
            await readFile(resolve(process.cwd(), 'native/protocol-fixtures/pdf-page-ops-ocr-text-visibility.json'), 'utf8'),
        );
        expect(decodePdfOcrTextVisibilityReport(fixture).pages.map((page) => page.pageNumber)).toEqual([1, 3]);
        expect(() =>
            decodePdfOcrTextVisibilityReport({
                ...(fixture as object),
                schemaVersion: 1,
            }),
        ).toThrow();
        expect(() =>
            decodePdfOcrTextVisibilityReport({
                ...(fixture as object),
                pages: [
                    {
                        ...visibility(),
                        extra: true,
                    },
                ],
            }),
        ).toThrow();
    });

    it('distinguishes native, foreign hidden OCR, current EVB generation, and missing text', () => {
        expect(
            classifyOcrPageText({
                extractedText: '',
                visibility: visible,
            }),
        ).toBe('no-text');
        expect(
            classifyOcrPageText({
                extractedText: 'Native',
                visibility: visible,
            }),
        ).toBe('native-text');
        expect(
            classifyOcrPageText({
                extractedText: 'Foreign OCR',
                visibility: hidden,
            }),
        ).toBe('foreign-hidden-ocr');
        expect(
            classifyOcrPageText({
                extractedText: 'EVB OCR',
                visibility: evbLayer,
            }),
        ).toBe('evb-current-generation');
    });

    it('keeps native text under every policy and repairs hidden OCR with no visible text', () => {
        const classifications = ['native-text', 'foreign-hidden-ocr', 'evb-current-generation', 'no-text'] as const;

        expect(classifications.filter((value) => shouldOcrClassifiedPage(value, 'missing-only'))).toEqual([
            'foreign-hidden-ocr',
            'no-text',
        ]);
        expect(classifications.filter((value) => shouldOcrClassifiedPage(value, 'replace-evb'))).toEqual([
            'foreign-hidden-ocr',
            'evb-current-generation',
            'no-text',
        ]);
        expect(classifications.filter((value) => shouldOcrClassifiedPage(value, 'replace-all'))).toEqual([
            'foreign-hidden-ocr',
            'evb-current-generation',
            'no-text',
        ]);
    });

    it('treats hidden text as a replaceable layer only when nothing else on the page is text', () => {
        expect(
            classifyOcrPageText({
                extractedText: 'Visible Hidden metadata',
                visibility: visibility({
                    paintedText: true,
                    hiddenText: true,
                }),
            }),
        ).toBe('native-text');
        expect(
            classifyOcrPageText({
                extractedText: 'Form layer',
                visibility: visibility({
                    hiddenText: true,
                    uncertain: 'hidden text inside a Form XObject is not removed by OCR replacement',
                }),
            }),
        ).toBe('native-text');
        // Text the inspection could not attribute stays the document's own.
        expect(classifyOcrPageText({ extractedText: 'Unknown origin' })).toBe('native-text');
    });

    it('classifies hybrid scanned pages with only a painted folio or sparse vector overlay for OCR', () => {
        // Scanned body + painted page number (including tightly cropped 1-bit chapter-ending scans).
        expect(
            classifyOcrPageText({
                extractedText: '8',
                visibility: visibility({ paintedText: true, imageCoverage: 0.6372, bitonalImageCoverage: 0.6372 }),
                languages: ['rus'],
            }),
        ).toBe('no-text');
        expect(
            classifyOcrPageText({
                extractedText: '170',
                visibility: visibility({ paintedText: true, imageCoverage: 0.176, bitonalImageCoverage: 0.176 }),
                languages: ['rus'],
            }),
        ).toBe('no-text');
        // Dominant scanned page + painted page number and short patched footnote.
        expect(
            classifyOcrPageText({
                extractedText: '22\n1) В зад. 131-133 предполагается, что суммы или произведения имеют смысл.',
                visibility: visibility({ paintedText: true, imageCoverage: 0.628, bitonalImageCoverage: 0.628 }),
                languages: ['rus'],
            }),
        ).toBe('no-text');

        // Born-digital pages stay native-text: no scan, tiny logo, small/medium captioned photo (<45% non-bitonal), or dense native body beside a large raster.
        expect(
            classifyOcrPageText({
                extractedText: 'Figure 1',
                visibility: visibility({ paintedText: true, imageCoverage: 0.2, bitonalImageCoverage: 0 }),
            }),
        ).toBe('native-text');
        // Dominant raster (>=45% coverage) with only a short caption is an OCR candidate (preserving and deduplicating the painted caption);
        // adding a body paragraph (>300 non-whitespace chars) keeps the page native-text.
        expect(
            classifyOcrPageText({
                extractedText: 'Figure 1',
                visibility: visibility({ paintedText: true, imageCoverage: 0.6, bitonalImageCoverage: 0 }),
            }),
        ).toBe('no-text');
        expect(
            classifyOcrPageText({
                extractedText: `Figure 1\n${'A'.repeat(320)}`,
                visibility: visibility({ paintedText: true, imageCoverage: 0.6, bitonalImageCoverage: 0 }),
            }),
        ).toBe('native-text');
        expect(
            classifyOcrPageText({
                extractedText: '8',
                visibility: visibility({ paintedText: true, imageCoverage: 0 }),
            }),
        ).toBe('native-text');
        expect(
            classifyOcrPageText({
                extractedText: 'Title page with tiny logo',
                visibility: visibility({ paintedText: true, imageCoverage: 0.008 }),
            }),
        ).toBe('native-text');
        expect(
            classifyOcrPageText({
                extractedText: 'A'.repeat(120),
                visibility: visibility({ paintedText: true, imageCoverage: 0.35, bitonalImageCoverage: 0.35 }),
            }),
        ).toBe('native-text');
        expect(
            classifyOcrPageText({
                extractedText: 'A'.repeat(400),
                visibility: visibility({ paintedText: true, imageCoverage: 0.6, bitonalImageCoverage: 0.6 }),
            }),
        ).toBe('native-text');
        // Fail closed when hidden text mixes with painted text or inspection is uncertain.
        expect(
            classifyOcrPageText({
                extractedText: '8',
                visibility: visibility({ paintedText: true, hiddenText: true, imageCoverage: 0.64, bitonalImageCoverage: 0.64 }),
            }),
        ).toBe('native-text');
        expect(
            classifyOcrPageText({
                extractedText: '8',
                visibility: visibility({
                    paintedText: true,
                    imageCoverage: 0.64,
                    bitonalImageCoverage: 0.64,
                    uncertain: 'form unreadable',
                }),
            }),
        ).toBe('native-text');
    });

    const fortyNonWhitespaceCharacters = `${'A'.repeat(20)} \t ${'B'.repeat(20)}`;
    const threeHundredCharacters = 'A'.repeat(300);

    it.each([
        ['at the bitonal coverage floor', 0.15, 0.15, '8', 'no-text'],
        ['below the bitonal coverage floor', 0.15, 0.149, '8', 'native-text'],
        ['at the bitonal text ceiling', 0.2, 0.2, fortyNonWhitespaceCharacters, 'no-text'],
        ['above the bitonal text ceiling', 0.2, 0.2, `${fortyNonWhitespaceCharacters}B`, 'native-text'],
        ['at the raster coverage floor', 0.45, 0, '8', 'no-text'],
        ['below the raster coverage floor', 0.449, 0, '8', 'native-text'],
        ['at the raster text ceiling', 0.6, 0, threeHundredCharacters, 'no-text'],
        ['above the raster text ceiling', 0.6, 0, `${threeHundredCharacters}A`, 'native-text'],
    ] as const)('classifies and selects painted pages %s', (_case, imageCoverage, bitonalImageCoverage, extractedText, expected) => {
        const pageVisibility = visibility({ paintedText: true, imageCoverage, bitonalImageCoverage });
        const page = { pageNumber: 1, languages: ['eng'] };
        const paintedTextBoxes: [number, number, number, number][] = [[0.1, 0.05, 0.2, 0.1]];

        expect(classifyOcrPageText({ extractedText, visibility: pageVisibility, languages: page.languages })).toBe(expected);
        const selection = selectOcrPagesByExistingText({
            pages: [page],
            supersessionPolicy: 'missing-only',
            visibility: new Map([[1, pageVisibility]]),
            texts: new Map([[1, extractedText]]),
            textBoxes: new Map([[1, paintedTextBoxes]]),
        });
        expect(selection.pages).toEqual(expected === 'no-text' ? [{ ...page, paintedTextBoxes }] : []);
    });

    it('requires usable painted geometry before scheduling a hybrid page, including legacy EVB layers', () => {
        const pages: Array<{
            pageNumber: number;
            languages: string[];
            paintedTextBoxes?: readonly [number, number, number, number][];
        }> = [
            { pageNumber: 1, languages: ['eng'] },
            { pageNumber: 2, languages: ['eng'] },
            { pageNumber: 3, languages: ['eng'] },
            { pageNumber: 4, languages: ['eng'] },
            { pageNumber: 5, languages: ['eng'] },
            { pageNumber: 6, languages: ['eng'] },
        ];
        const selection = selectOcrPagesByExistingText({
            pages,
            supersessionPolicy: 'missing-only',
            visibility: new Map([
                // Page 1: legacy EVB hybrid page with painted boxes probed from EVB-stripped view -> scheduled.
                [
                    1,
                    visibility({
                        pageNumber: 1,
                        evbOcrLayer: true,
                        paintedText: true,
                        hiddenText: true,
                        imageCoverage: 0.64,
                    }),
                ],
                // Page 2: legacy EVB hybrid page whose EVB-stripped geometry probe failed -> skipped with warning.
                [
                    2,
                    visibility({
                        pageNumber: 2,
                        evbOcrLayer: true,
                        paintedText: true,
                        hiddenText: true,
                        imageCoverage: 0.64,
                    }),
                ],
                // Page 3: fresh hybrid page whose painted-text box probe returned undefined -> skipped with warning.
                [3, visibility({ pageNumber: 3, paintedText: true, imageCoverage: 0.64 })],
                // Page 4: fresh hybrid page with usable painted boxes -> scheduled.
                [4, visibility({ pageNumber: 4, paintedText: true, imageCoverage: 0.64 })],
                // Page 5: fresh hybrid page with non-empty visible text whose box probe returned [] -> skipped with warning.
                [5, visibility({ pageNumber: 5, paintedText: true, imageCoverage: 0.64 })],
                // Page 6: painted whitespace/out-of-cropbox only (empty extracted text) with [] boxes -> scheduled without exclusions.
                [6, visibility({ pageNumber: 6, paintedText: true, imageCoverage: 0.64 })],
            ]),
            texts: new Map([
                [1, '8\nLegacy body'],
                [2, '9\nLegacy body'],
                [3, '10'],
                [4, '11'],
                [5, '12'],
                [6, '   '],
            ]),
            textBoxes: new Map<number, readonly [number, number, number, number][] | undefined>([
                [1, [[0.1, 0.05, 0.2, 0.1]]],
                [2, undefined],
                [3, undefined],
                [4, [[0.1, 0.05, 0.2, 0.1]]],
                [5, []],
                [6, []],
            ]),
        });
        expect(selection.pages.map((page) => page.pageNumber)).toEqual([1, 4, 6]);
        expect(selection.pages[0]?.paintedTextBoxes).toEqual([[0.1, 0.05, 0.2, 0.1]]);
        expect(selection.pages[1]?.paintedTextBoxes).toEqual([[0.1, 0.05, 0.2, 0.1]]);
        expect(selection.pages[2]?.paintedTextBoxes).toBeUndefined();
        expect(selection.diagnostics).toEqual([
            expect.objectContaining({ pageNumber: 2, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning' }),
            expect.objectContaining({ pageNumber: 3, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning' }),
            expect.objectContaining({ pageNumber: 5, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning' }),
        ]);
    });

    it('does not treat unusable current-generation OCR as complete', () => {
        const garbage = classifyOcrPageText({
            extractedText: 'и,\nАаоЗта НЫ)\nРГ. М\nА\nЧ\nК\nи\nУАТАИ,',
            visibility: evbLayer,
            languages: ['rus'],
        });
        const latinGarbage = classifyOcrPageText({
            extractedText: 'sAtFL4w',
            visibility: evbLayer,
            languages: ['rus'],
        });

        expect(garbage).toBe('foreign-hidden-ocr');
        expect(latinGarbage).toBe('foreign-hidden-ocr');
        expect(shouldOcrClassifiedPage(garbage, 'missing-only')).toBe(true);
        expect(shouldOcrClassifiedPage(latinGarbage, 'missing-only')).toBe(true);
    });

    it.each([
        ['8', 'eng', 'evb-current-generation'],
        ['8 \u0301', 'eng', 'evb-current-generation'],
        ['12 34', 'eng', 'evb-current-generation'],
        ['Глава 1', 'rus', 'evb-current-generation'],
        ['AB12', 'eng', 'foreign-hidden-ocr'],
        ['12A', 'eng', 'foreign-hidden-ocr'],
    ] as const)('classifies and selects an EVB layer containing %j', (extractedText, language, expected) => {
        const page = { pageNumber: 1, languages: [language] };

        expect(classifyOcrPageText({ extractedText, visibility: evbLayer, languages: page.languages })).toBe(expected);
        const selection = selectOcrPagesByExistingText({
            pages: [page],
            supersessionPolicy: 'missing-only',
            visibility: new Map([[1, evbLayer]]),
            texts: new Map([[1, extractedText]]),
        });
        expect(selection.pages).toEqual(expected === 'foreign-hidden-ocr' ? [page] : []);
    });

    it('keeps known non-Latin scripts and does not guess Latin for unknown models', () => {
        for (const languages of [['chi_sim'], ['unknown-model']]) {
            expect(
                classifyOcrPageText({
                    extractedText: '这是中文文本 内容测试',
                    visibility: evbLayer,
                    languages,
                }),
            ).toBe('evb-current-generation');
        }
    });

    it('keeps a readable layer in any offered script, whichever language runs', () => {
        const samples: Record<TOcrLanguageScript, string> = {
            latin: 'Gallia est omnis divisa',
            cyrillic: 'Тихий архив записывает',
            greek: 'Το ήσυχο αρχείο καταγράφει',
            georgian: 'მშვიდი არქივი აღრიცხავს',
            hebrew: 'הארכיון השקט רושם',
            arabic: 'يسجل الأرشيف الهادئ',
            syriac: 'ܐܪܟܝܘܐ ܫܠܝܐ ܟܬܒ',
        };
        // A layer does not record its language, so text in another offered
        // script is a page in that language, not a misreading to replace.
        for (const language of AVAILABLE_OCR_LANGUAGES) {
            for (const [script, text] of Object.entries(samples)) {
                expect(
                    classifyOcrPageText({ extractedText: text, visibility: evbLayer, languages: [language.code] }),
                    `${language.code} over ${script}`,
                ).toBe('evb-current-generation');
            }
        }
    });

    it('keeps an existing Hebrew layer when Arabic OCR runs missing-only, and still repairs fragments', () => {
        const pages = [1, 2, 3].map((pageNumber) => ({ pageNumber, languages: ['ara'] }));
        const selection = selectOcrPagesByExistingText({
            pages,
            supersessionPolicy: 'missing-only',
            visibility: new Map(pages.map(({ pageNumber }) => [pageNumber, visibility({ pageNumber, evbOcrLayer: true })])),
            texts: new Map([
                [1, 'הארכיון השקט רושם את כל המסמכים'],
                // Single pointed letters, each a fragment.
                [2, 'בְּ רֵ שִׁ י תּ'],
                [3, 'sAtFL4w'],
            ]),
        });
        expect(selection.pages.map((page) => page.pageNumber)).toEqual([2, 3]);
    });

    it('counts only letters of a script as that script, not its digits or shared marks', () => {
        // Arabic-Indic digits are not Arabic letters; the tatweel is shared by Arabic and Syriac.
        expect(hasOcrScriptLetter('English archive ٢٠٢٦', 'arabic')).toBe(false);
        expect(hasOcrScriptLetter('أهلا وسهـلا', 'syriac')).toBe(false);
        expect(hasOcrScriptLetter('أهلا وسهـلا', 'arabic')).toBe(true);
        expect(hasOcrScriptLetter('ܐܪܟܝܘܐ ܫܠܝܐ', 'syriac')).toBe(true);
        // A layer in a script OCR does not read is repaired, however many digits or tatweels it holds.
        for (const [extractedText, languages] of [
            ['这是中文文本 ٢٠٢٦', ['ara']],
            ['这是中文文本 内容ـ', ['syr']],
        ] as const) {
            expect(classifyOcrPageText({ extractedText, visibility: evbLayer, languages: [...languages] }), extractedText).toBe(
                'foreign-hidden-ocr',
            );
        }
        // A numeric-only page is still kept.
        for (const extractedText of ['٢٠٢٦', '2026']) {
            expect(classifyOcrPageText({ extractedText, visibility: evbLayer, languages: ['syr'] }), extractedText).toBe(
                'evb-current-generation',
            );
        }
    });

    it('recognizes extended Latin characters through Script_Extensions', () => {
        expect(
            classifyOcrPageText({
                extractedText: 'Žluťoučký kůň',
                visibility: evbLayer,
                languages: ['ces'],
            }),
        ).toBe('evb-current-generation');
    });

    it('accepts a valid isolated word without weakening the garbage guard', () => {
        expect(
            classifyOcrPageText({
                extractedText: 'ГРАММАТИЧЕСКИЙ',
                visibility: evbLayer,
                languages: ['rus'],
            }),
        ).toBe('evb-current-generation');
        expect(
            classifyOcrPageText({
                extractedText: 'sAtFL4w',
                visibility: evbLayer,
                languages: ['unknown-model'],
            }),
        ).toBe('foreign-hidden-ocr');
    });

    it('keeps vocalized Hebrew, Arabic and Syriac layers under missing-only', () => {
        for (const [extractedText, languages] of [
            // Genesis 1:1 with niqqud and cantillation.
            ['בְּרֵאשִׁ֖ית בָּרָ֣א אֱלֹהִ֑ים אֵ֥ת הַשָּׁמַ֖יִם וְאֵ֥ת הָאָֽרֶץ', ['heb']],
            // The basmala with harakat.
            ['بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ', ['ara']],
            // The opening of the Peshitta's Genesis with vowel points.
            ['ܒ݁ܪܺܫܺܝܬ݂ ܒ݁ܪܳܐ ܐܰܠܳܗܳܐ ܝܳܬ݂ ܫܡܰܝܳܐ ܘܝܳܬ݂ ܐܰܪܥܳܐ', ['syr']],
        ] as const) {
            const classification = classifyOcrPageText({ extractedText, visibility: evbLayer, languages: [...languages] });
            expect(classification, extractedText).toBe('evb-current-generation');
            expect(shouldOcrClassifiedPage(classification, 'missing-only'), extractedText).toBe(false);
        }
    });

    it('repairs layers of loose combining marks and isolated vocalized glyphs', () => {
        for (const [extractedText, languages] of [
            // Points with no letters under them.
            ['ְ ִ ֵ ַ ָ ּ ֹ', ['heb']],
            // Single pointed letters, each a fragment.
            ['בְּ רֵ שִׁ י תּ', ['heb']],
            ['َ ُ ِ ّ ْ', ['ara']],
            ['ܒ݁ ܪܺ ܫ ܝ', ['syr']],
        ] as const) {
            const classification = classifyOcrPageText({ extractedText, visibility: evbLayer, languages: [...languages] });
            expect(classification, extractedText).toBe('foreign-hidden-ocr');
            expect(shouldOcrClassifiedPage(classification, 'missing-only'), extractedText).toBe(true);
        }
    });
});

// The lines evb-pdf-page-ops reads from page 1 of the 1677 breviary a user
// reported, as an OCR layer EVB wrote: a title across the page over two columns.
const lines: IPdfOcrLayerLine[] = JSON.parse(
    readFileSync(join(process.cwd(), 'tests/fixtures/electron/early-print/breviary-1677-page-1.layer-lines.json'), 'utf8'),
);

describe('OCR layer layout', () => {
    it('sets a two-column page as its title over two columns of paragraphs', () => {
        const { regions } = readOcrLayerLayout(lines);
        expect(regions.map((region) => region.columns.length)).toEqual([1, 2, 1]);
        expect(regions[0]!.columns[0]).toEqual(['RUBRICZE GENERALES BREVIARIL']);
        const [left, right] = regions[1]!.columns as [string[], string[]];
        // The left column ends where the right begins; neither takes the other's text.
        expect(left.join(' ')).not.toContain('De Dominicis');
        expect(right.join(' ')).not.toContain('Semiduplicifit');
        // Paragraphs join their lines, and a line-end hyphen joins its word.
        expect(left).toContainEqual(
            expect.stringMatching(
                /^3\. Habet primas .* de Concurrentia Officii; & totum Officium fit de Duplici\. incipiendo à primis .* ponitur,$/u,
            ),
        );
        // Lines beside a drop cap stay in their paragraph.
        expect(right).toContainEqual(expect.stringMatching(/^Fficium fit Simplex in diebus Ferialibus , quando occurrit fieri de Feria/u));
        expect(right.at(-1)).toBe('à. De');
        // The edge of the facing page is not a third column.
        expect(regions[2]!.columns[0]!.join(' ').length).toBeLessThan(40);
    });

    it('reads a right-to-left page right column first, with paragraphs set from the right edge', () => {
        // Right-to-left lines start right of where they end; their extent is not negative.
        expect(RTL_TWO_COLUMN_PAGE.filter((line) => line.left < line.right)).toEqual([]);
        expect(readOcrLayerLayout(RTL_TWO_COLUMN_PAGE).regions).toEqual([
            { columns: [[RTL_TWO_COLUMN_PARAGRAPHS.title]], direction: 'rtl' },
            { columns: [RTL_TWO_COLUMN_PARAGRAPHS.right, RTL_TWO_COLUMN_PARAGRAPHS.left], direction: 'rtl' },
        ]);
    });

    it('keeps a bilingual page in its majority direction and each column in its own', () => {
        expect(readOcrLayerLayout(MIXED_COLUMN_PAGE).regions).toEqual([
            { columns: [MIXED_COLUMN_PARAGRAPHS.english, MIXED_COLUMN_PARAGRAPHS.hebrew], direction: 'ltr' },
        ]);
        // With the Hebrew column the longer one, the page reads from the right.
        const hebrewMajority = MIXED_COLUMN_PAGE.map((line) =>
            line.left > line.right ? { ...line, text: `${line.text} ${line.text} ${line.text}` } : line,
        );
        const [region] = readOcrLayerLayout(hebrewMajority).regions;
        expect(region?.direction).toBe('rtl');
        expect(region?.columns[0]?.[0]).toMatch(/^הטקסט העברי/u);
        expect(region?.columns[1]).toEqual(MIXED_COLUMN_PARAGRAPHS.english);
    });

    it('keeps a centered one-word heading above its paragraph and a margin note after it', () => {
        const body = (block: number) =>
            ['פסקה ראשונה של הגוף נמשכת', 'לאורך כל רוחב העמוד', 'ומסתיימת בשורה השלישית'].map((text, index) => ({
                block,
                text,
                left: 900,
                right: 100,
                baseline: 900 - 40 * index,
                size: 30,
            }));
        // One word: its first and last glyph origins coincide.
        const heading = { block: 0, text: 'מבוא', left: 540, right: 540, baseline: 980, size: 40 };
        const page = [heading, ...body(1)];
        expect(readOcrLayerLayout(page).regions).toEqual([
            { columns: [['מבוא', 'פסקה ראשונה של הגוף נמשכת לאורך כל רוחב העמוד ומסתיימת בשורה השלישית']], direction: 'rtl' },
        ]);
        const note = { block: 2, text: 'הערה', left: 990, right: 990, baseline: 860, size: 20 };
        expect(readOcrLayerLayout([...page, note]).regions[0]?.columns[0]?.at(-1)).toBe('הערה');
    });

    it('preserves short single-column lines in reading order instead of demoting them as asides', () => {
        // Matches saved-rtl-ocr.pdf page 1: an 11-letter Arabic greeting above a 17-letter line.
        const arabicPage: IPdfOcrLayerLine[] = [
            { block: 0, text: 'السلام عليكم', left: 1707, right: 1432, baseline: 549, size: 96 },
            { block: 1, text: 'اللغة العربية جميلة', left: 1707, right: 1313, baseline: 383, size: 108 },
        ];
        expect(readOcrLayerLayout(arabicPage).regions).toEqual([{ columns: [['السلام عليكم', 'اللغة العربية جميلة']], direction: 'rtl' }]);
    });

    it('reads Georgian as left to right, beside Arabic too', () => {
        expect(strongTextDirection('მშვიდი არქივი')).toBe('ltr');
        expect(strongTextDirection('მშვიდი არქივი يسجل الأرشيف')).toBe('ltr');
        expect(strongTextDirection('يسجل الأرشيف მშვიდი')).toBe('rtl');
    });

    it('reads the direction of one-word lines from their letters', () => {
        const words = (texts: string[]) =>
            texts.map((text, index) => ({ block: 0, text, left: 500, right: 500, baseline: 900 - 40 * index, size: 30 }));
        expect(readOcrLayerLayout(words(['שלום', 'עולם', 'ומלואו'])).regions.map((region) => region.direction)).toEqual(['rtl']);
        expect(readOcrLayerLayout(words(['Hello', 'world', 'again'])).regions.map((region) => region.direction)).toEqual(['ltr']);
    });

    it('joins a split word across an OCR paragraph boundary only when the next line returns to the margin', () => {
        const lines: IPdfOcrLayerLine[] = [
            { block: 0, text: 'Tunc patriarcha ele-', left: 216, right: 376, baseline: 533, size: 9, role: 'body' },
            { block: 0, text: 'git sex episcopos', left: 216, right: 370, baseline: 519, size: 9, role: 'body', paragraphBreak: true },
            { block: 0, text: 'alia verba-', left: 216, right: 372, baseline: 505, size: 9, role: 'body' },
            { block: 0, text: 'nova pars', left: 232, right: 366, baseline: 491, size: 9, role: 'body', paragraphBreak: true },
        ];
        expect(readOcrLayerLayout(lines).regions[0]?.columns).toEqual([['Tunc patriarcha elegit sex episcopos alia verba-', 'nova pars']]);
    });

    it('reunites running title fragments above both columns in an existing OCR layer', () => {
        const lines: IPdfOcrLayerLine[] = [
            { block: 0, text: '3', left: 25, right: 25, baseline: 590, size: 9, role: 'header' },
            { block: 1, text: 'PATRIARCHÆ ANTIOCHENI', left: 119, right: 183, baseline: 589, size: 6, role: 'header' },
            { block: 2, text: 'ܡܪܝ ܐܬܐܢܢܣܝܘܣ', left: 203, right: 26, baseline: 561, size: 12, role: 'body' },
            { block: 2, text: 'ܐܠܐ ܚܕ', left: 203, right: 26, baseline: 544, size: 12, role: 'body' },
            { block: 3, text: ': SÆC. VIII. 302', left: 244, right: 375, baseline: 588, size: 8, role: 'body' },
            { block: 3, text: 'scilicet qui accidit corporis', left: 216, right: 363, baseline: 561, size: 9, role: 'body' },
            { block: 3, text: 'post animæ', left: 216, right: 363, baseline: 550, size: 9, role: 'body' },
        ];
        expect(readOcrLayerLayout(lines).regions).toEqual([
            { kind: 'header', columns: [['3 PATRIARCHÆ ANTIOCHENI : SÆC. VIII. 302']], direction: 'ltr' },
            { columns: [['ܡܪܝ ܐܬܐܢܢܣܝܘܣ ܐܠܐ ܚܕ'], ['scilicet qui accidit corporis post animæ']], direction: 'ltr' },
        ]);
    });

    it('preserves explicit semantic block roles, paragraph breaks, and table cell grids', () => {
        const structured: IPdfOcrLayerLine[] = [
            { block: 0, text: 'CHAPTER I', left: 100, right: 400, baseline: 960, size: 42, role: 'heading', headingLevel: 1 },
            { block: 1, text: 'First paragraph line one', left: 100, right: 800, baseline: 880, size: 24, role: 'body' },
            {
                block: 1,
                text: 'Second paragraph via ocr_par',
                left: 100,
                right: 800,
                baseline: 840,
                size: 24,
                role: 'body',
                paragraphBreak: true,
            },
            {
                block: 2,
                text: 'Singular',
                left: 100,
                right: 300,
                baseline: 760,
                size: 22,
                role: 'table',
                tableCell: { tableId: 0, row: 0, col: 0 },
            },
            {
                block: 3,
                text: 'Plural',
                left: 350,
                right: 550,
                baseline: 760,
                size: 22,
                role: 'table',
                tableCell: { tableId: 0, row: 0, col: 1 },
            },
            {
                block: 4,
                text: '1. Footnote apparatus.',
                left: 100,
                right: 700,
                baseline: 120,
                size: 18,
                role: 'note',
            },
        ];
        const { regions } = readOcrLayerLayout(structured);
        expect(regions).toEqual([
            { columns: [['CHAPTER I']], direction: 'ltr', kind: 'heading', headingLevel: 1 },
            { columns: [['First paragraph line one', 'Second paragraph via ocr_par']], direction: 'ltr' },
            {
                columns: [['Singular\tPlural']],
                direction: 'ltr',
                kind: 'table',
                table: {
                    rows: 1,
                    cols: 2,
                    cells: [
                        { row: 0, col: 0, paragraphs: ['Singular'], direction: 'ltr' },
                        { row: 0, col: 1, paragraphs: ['Plural'], direction: 'ltr' },
                    ],
                },
            },
            { columns: [['1. Footnote apparatus.']], direction: 'ltr', kind: 'note' },
        ]);
    });
});
