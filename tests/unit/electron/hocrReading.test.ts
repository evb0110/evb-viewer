import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {gunzipSync} from 'node:zlib';
import {describe, expect, it, vi} from 'vitest';
import {decodeHocrEntities, hocrWordText, readHocrLines, readHocrPages, type IHocrPage} from '@ocr-core/hocrReading';
import {assertHocrMatchesTsv, findHocrTsvMismatches, withHocrTsvParityCheck} from '@ocr-core/hocrTsvParity';
import type {IOcrEngineRequest} from '@ocr-core/tesseractEngine';
import {buildTesseractPassArgv, createTesseractPassPlan, listTesseractPassOutputs, type ITesseractOutputs} from '@ocr-core/tesseractRecipe';

const RLM = '\u200F';
const LRM = '\u200E';

/** Tesseract 5.5.3's hOCR document around a page's body, as `hocr_char_boxes=0` writes it. */
function hocrDocument(body: string) {
    return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN"
    "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd">
<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en" lang="en">
 <head>
  <title></title>
  <meta http-equiv="Content-Type" content="text/html;charset=utf-8"/>
  <meta name='ocr-system' content='tesseract 5.5.3' />
  <meta name='ocr-capabilities' content='ocr_page ocr_carea ocr_par ocr_line ocrx_word ocrp_dir ocrp_lang ocrp_wconf'/>
 </head>
 <body>
${body}
 </body>
</html>
`;
}

function page(content: string, box = '0 0 1600 400') {
    return `  <div class='ocr_page' id='page_1' title='image "/work/page.ppm"; bbox ${box}; ppageno 0; scan_res 300 300'>
${content}
  </div>`;
}

function word(id: number, box: string, confidence: number, text: string, attributes = '') {
    return `      <span class='ocrx_word' id='word_1_${id}' title='bbox ${box}; x_wconf ${confidence}'${attributes}>${text}</span>`;
}

function line(id: number, title: string, words: string[], kind = 'ocr_line') {
    return `     <span class='${kind}' id='line_1_${id}' title="${title}; x_size 57; x_descenders 14; x_ascenders 13">
${words.join('\n')}
     </span>`;
}

function readWords(hocr: string) {
    return readHocrPages(hocr).flatMap((entry) =>
        entry.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines.flatMap((entry) => entry.words))),
    );
}

function readLines(hocr: string) {
    return readHocrPages(hocr).flatMap((entry) =>
        entry.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines)),
    );
}

const TSV_HEADER = 'level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext';

/** A TSV row: `[level, block, paragraph, line, word, left, top, width, height, confidence, text]`. */
type TTsvRow = [number, number, number, number, number, number, number, number, number, number, string];

/** The rows with the one whose text is `text` changed by `edit`. */
function editRow(rows: readonly TTsvRow[], text: string, edit: (row: TTsvRow) => void) {
    return rows.map((row) => {
        if (row[10] !== text) {
            return row;
        }
        const edited: TTsvRow = [...row];
        edit(edited);
        return edited;
    });
}

/** The TSV of pages given in order, each page's rows numbered from 1 as Tesseract numbers them. */
function tsvDocument(...pages: (readonly TTsvRow[])[]) {
    return [
        TSV_HEADER,
        ...pages.flatMap((rows, pageIndex) =>
            rows.map(([level, block, paragraph, line, word, ...rest]) =>
                [level, pageIndex + 1, block, paragraph, line, word, ...rest].join('\t'),
            ),
        ),
    ].join('\n');
}

describe('readHocrPages', () => {
    it('reads the page, block, paragraph, line and word hierarchy Tesseract writes without character boxes', () => {
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 81 67 1109 234">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 81 67 1109 234">
${line(1, 'bbox 81 67 1109 124; baseline 0 -14', [word(1, '81 67 177 110', 96, 'The'), word(2, '198 67 342 124', 93, 'quick')])}
${line(2, 'bbox 81 177 725 234; baseline 0.001 -1', [word(3, '81 177 162 220', 17, 'fox')])}
    </p>
   </div>
   <div class='ocr_carea' id='block_1_2' title="bbox 1001 260 1518 335">
    <p class='ocr_par' dir='rtl' id='par_1_2' lang='ara' title="bbox 1001 260 1518 335">
${line(3, 'bbox 1001 260 1518 335; baseline -0.002 -8', [
    word(4, '1410 263 1516 300', 92, 'الحمد'),
    word(5, '1001 260 1089 300', 46, 'PDF', " lang='eng' dir='ltr'"),
])}
    </p>
   </div>`),
        );

        expect(readHocrPages(hocr)).toEqual<IHocrPage[]>([
            {
                box: [0, 0, 1600, 400],
                width: 1600,
                height: 400,
                blocks: [
                    {
                        box: [81, 67, 1109, 234],
                        paragraphs: [
                            {
                                box: [81, 67, 1109, 234],
                                direction: 'ltr',
                                lang: 'eng',
                                lines: [
                                    {
                                        kind: 'line',
                                        box: [81, 67, 1109, 124],
                                        baseline: {slope: 0, intercept: -14},
                                        direction: 'ltr',
                                        lang: 'eng',
                                        words: [
                                            {text: 'The', box: [81, 67, 177, 110], confidence: 96, direction: 'ltr', lang: 'eng'},
                                            {text: 'quick', box: [198, 67, 342, 124], confidence: 93, direction: 'ltr', lang: 'eng'},
                                        ],
                                    },
                                    {
                                        kind: 'line',
                                        box: [81, 177, 725, 234],
                                        baseline: {slope: 0.001, intercept: -1},
                                        direction: 'ltr',
                                        lang: 'eng',
                                        words: [{text: 'fox', box: [81, 177, 162, 220], confidence: 17, direction: 'ltr', lang: 'eng'}],
                                    },
                                ],
                            },
                        ],
                    },
                    {
                        box: [1001, 260, 1518, 335],
                        paragraphs: [
                            {
                                box: [1001, 260, 1518, 335],
                                direction: 'rtl',
                                lang: 'ara',
                                lines: [
                                    {
                                        kind: 'line',
                                        box: [1001, 260, 1518, 335],
                                        baseline: {slope: -0.002, intercept: -8},
                                        direction: 'rtl',
                                        lang: 'ara',
                                        words: [
                                            {text: 'الحمد', box: [1410, 263, 1516, 300], confidence: 92, direction: 'rtl', lang: 'ara'},
                                            {text: 'PDF', box: [1001, 260, 1089, 300], confidence: 46, direction: 'ltr', lang: 'eng'},
                                        ],
                                    },
                                ],
                            },
                        ],
                    },
                ],
            },
        ]);
    });

    it('takes each word override of direction or language alone and leaves the paragraph default for the rest', () => {
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 0 0 900 100">
    <p class='ocr_par' dir='rtl' id='par_1_1' lang='heb' title="bbox 0 0 900 100">
${line(1, 'bbox 0 0 900 100; baseline 0 -5', [
    word(1, '800 0 900 100', 91, 'שלום'),
    word(2, '600 0 780 100', 95, 'Viewer', " lang='eng'"),
    word(3, '400 0 580 100', 88, '2024', " dir='ltr'"),
    word(4, '200 0 380 100', 90, 'עולם', " lang='yid' dir='rtl'"),
])}
    </p>
    <p class='ocr_par' id='par_1_2' title="bbox 0 100 900 200">
${line(2, 'bbox 0 100 900 200; baseline 0 -5', [word(5, '0 100 200 200', 90, 'plain'), word(6, '300 100 500 200', 90, 'שלום', " dir='rtl'")])}
    </p>
   </div>`),
        );

        expect(readWords(hocr).map(({text, direction, lang}) => ({text, direction, lang}))).toEqual([
            {text: 'שלום', direction: 'rtl', lang: 'heb'},
            {text: 'Viewer', direction: 'rtl', lang: 'eng'},
            {text: '2024', direction: 'ltr', lang: 'heb'},
            {text: 'עולם', direction: 'rtl', lang: 'yid'},
            {text: 'plain', direction: 'ltr', lang: undefined},
            {text: 'שלום', direction: 'rtl', lang: undefined},
        ]);
        expect(readLines(hocr).map(({direction, lang}) => ({direction, lang}))).toEqual([
            {direction: 'rtl', lang: 'heb'},
            {direction: 'ltr', lang: undefined},
        ]);
        expect(Object.hasOwn(readLines(hocr)[1]!, 'lang')).toBe(false);
    });

    it('reads a baseline or a text angle for each line, never both', () => {
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 0 0 900 900">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 0 0 900 900">
${line(1, 'bbox 0 0 900 100; baseline 0.003 -13', [word(1, '0 0 100 100', 90, 'one')])}
${line(2, 'bbox 0 100 900 200; baseline -0.041 1.5', [word(2, '0 100 100 200', 90, 'two')])}
${line(3, 'bbox 0 200 900 300; baseline -0 -0', [word(3, '0 200 100 300', 90, 'three')])}
${line(4, 'bbox 0 300 100 900; textangle 90', [word(4, '0 300 100 400', 90, 'four')])}
${line(5, 'bbox 100 300 200 900; textangle 270', [word(5, '100 300 200 400', 90, 'five')])}
${line(6, 'bbox 200 300 300 900', [word(6, '200 300 300 400', 90, 'six')])}
${line(7, 'bbox 300 300 400 900; textangle 180; baseline 0 -3', [word(7, '300 300 400 400', 90, 'seven')])}
    </p>
   </div>`),
        );

        const lines = readLines(hocr);
        expect(lines.map(({baseline, textAngle}) => ({baseline, textAngle}))).toEqual([
            {baseline: {slope: 0.003, intercept: -13}, textAngle: undefined},
            {baseline: {slope: -0.041, intercept: 1.5}, textAngle: undefined},
            {baseline: {slope: 0, intercept: 0}, textAngle: undefined},
            {baseline: undefined, textAngle: 90},
            {baseline: undefined, textAngle: 270},
            {baseline: undefined, textAngle: undefined},
            {baseline: undefined, textAngle: 180},
        ]);
        // Tesseract rounds tiny slopes to `-0`; the reader's zero is a plain zero.
        expect(Object.is(lines[2]!.baseline!.slope, 0)).toBe(true);
        for (const entry of lines) {
            expect(Object.hasOwn(entry, 'baseline') && Object.hasOwn(entry, 'textAngle')).toBe(false);
        }
    });

    it('reads the line classes Tesseract gives heading, pull-out and caption blocks', () => {
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 0 0 900 400">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 0 0 900 400">
${line(1, 'bbox 0 0 900 100; baseline 0 -5', [word(1, '0 0 100 100', 90, 'Heading')], 'ocr_header')}
${line(2, 'bbox 0 100 900 200; baseline 0 -5', [word(2, '0 100 100 200', 90, 'Aside')], 'ocr_textfloat')}
${line(3, 'bbox 0 200 900 300; baseline 0 -5', [word(3, '0 200 100 300', 90, 'Figure')], 'ocr_caption')}
${line(4, 'bbox 0 300 900 400; baseline 0 -5', [word(4, '0 300 100 400', 90, 'Body')])}
    </p>
   </div>`),
        );

        expect(readLines(hocr).map((entry) => [entry.kind, entry.words[0]!.text])).toEqual([
            ['header', 'Heading'],
            ['textfloat', 'Aside'],
            ['caption', 'Figure'],
            ['line', 'Body'],
        ]);
    });

    it('unwraps bold and italic, decodes character references and drops trailing bidi marks', () => {
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 0 0 2000 100">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 0 0 2000 100">
${line(1, 'bbox 0 0 2000 100; baseline 0 -5', [
    word(1, '0 0 100 100', 90, '<strong>Bold</strong>'),
    word(2, '100 0 200 100', 90, '<em>slanted</em>'),
    word(3, '200 0 300 100', 90, '<strong><em>both</em></strong>'),
    word(4, '300 0 400 100', 90, '&amp;&lt;tag&gt;&quot;q&quot;&#39;s&apos;'),
    word(5, '400 0 500 100', 90, '&#1488;&#x5D1;&#X5d2;'),
    word(6, '500 0 600 100', 90, '&#x1D11E;&#128512;&#x10FFFF;'),
    word(7, '600 0 700 100', 90, '&nbsp;&#xD800;&#x110000;&amp'),
    word(8, '700 0 800 100', 90, `0000${RLM}`),
    word(9, '800 0 900 100', 90, `abc${LRM}${RLM}`),
    word(10, '900 0 1000 100', 90, `a${LRM}b`),
    word(11, '1000 0 1100 100', 90, `${RLM}lead`),
])}
    </p>
   </div>`),
        );

        expect(readWords(hocr).map((entry) => entry.text)).toEqual([
            'Bold',
            'slanted',
            'both',
            `&<tag>"q"'s'`,
            'אבג',
            '\u{1D11E}\u{1F600}\u{10FFFF}',
            '&nbsp;&#xD800;&#x110000;&amp',
            '0000',
            'abc',
            `a${LRM}b`,
            `${RLM}lead`,
        ]);
    });

    it('keeps combining marks and astral characters as Tesseract wrote them', () => {
        // Dagesh before qamats is not NFC's order: the reader does not reorder it.
        const hebrew = '\u05D1\u05BC\u05B8\u05E8\u05B8\u05D0';
        const arabic = 'بِسْمِ ٱللَّٰهِ';
        const syriac = 'ܡܰܠܟܳܐ';
        const greek = 'ἐν ἀρχῇ';
        const decomposedGreek = '\u03B1\u0313\u0301';
        const astral = '\u{1D504}\u{1D51E}\u{1F600}';
        const words = [hebrew, ...arabic.split(' '), syriac, ...greek.split(' '), decomposedGreek, astral];
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 0 0 2000 100">
    <p class='ocr_par' id='par_1_1' title="bbox 0 0 2000 100">
${line(
    1,
    'bbox 0 0 2000 100; baseline 0 -5',
    words.map((text, index) => word(index + 1, `${index * 100} 0 ${index * 100 + 90} 100`, 90, text)),
)}
    </p>
   </div>`),
        );

        const read = readWords(hocr).map((entry) => entry.text);
        expect(read).toEqual(words);
        expect(read[0]).not.toBe(read[0]!.normalize('NFC'));
        expect([...read.at(-1)!]).toHaveLength(3);
    });

    it('leaves out empty and whitespace-only words and the lines, paragraphs and blocks they leave empty', () => {
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 0 0 900 300">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 0 0 900 300">
${line(1, 'bbox 0 0 900 100; baseline 0 -5', [
    word(1, '0 0 100 100', 90, 'kept'),
    word(2, '100 0 200 100', 90, ''),
    word(3, '200 0 300 100', 90, '   '),
    word(4, '300 0 400 100', 90, '<strong> </strong>'),
    word(5, '400 0 500 100', 90, RLM),
    word(6, '500 0 600 100', 90, ' padded '),
])}
${line(2, 'bbox 0 100 900 200; baseline 0 -5', [word(7, '0 100 100 200', 90, ' ')])}
    </p>
   </div>
   <div class='ocr_carea' id='block_1_2' title="bbox 0 300 900 400">
    <p class='ocr_par' id='par_1_2' lang='eng' title="bbox 0 300 900 400">
${line(3, 'bbox 0 300 900 400; baseline 0 -5', [word(8, '0 300 100 400', 90, '')])}
    </p>
   </div>`),
        );

        const pages = readHocrPages(hocr);
        expect(pages[0]!.blocks).toHaveLength(1);
        expect(pages[0]!.blocks[0]!.paragraphs[0]!.lines).toHaveLength(1);
        expect(readWords(hocr).map((entry) => entry.text)).toEqual(['kept', 'padded']);
    });

    it('keeps the words of lines, paragraphs and words outside their parents', () => {
        const hocr = hocrDocument(`  <div class='ocr_page' id='page_1' title='bbox 0 0 1000 1000'>
${line(1, 'bbox 10 10 300 50; baseline 0 -5', [word(1, '10 10 100 50', 90, 'stray'), word(2, '120 10 300 50', 90, 'line')])}
    <p class='ocr_par' dir='rtl' lang='heb' title="bbox 400 400 900 450">
${line(2, 'bbox 400 400 900 450; baseline 0 -5', [word(3, '800 400 900 450', 90, 'שלום')])}
    </p>
   <div class='ocr_carea' title="bbox 0 600 1000 700">
${word(4, '0 600 100 700', 90, 'lone')}
${word(5, '200 600 300 650', 90, 'words')}
   </div>
  </div>
${word(6, '0 900 50 950', 90, 'pageless')}`);

        const pages = readHocrPages(hocr);
        expect(pages).toHaveLength(2);
        const text = pages[0]!.blocks.map((block) =>
            block.paragraphs.map((paragraph) => paragraph.lines.map((entry) => entry.words.map((item) => item.text))),
        );
        // The stray line and the stray paragraph after it share the block the line needed.
        expect(text).toEqual([[[['stray', 'line']], [['שלום']]], [[['lone', 'words']]]]);
        // A missing parent reads left to right and takes its box from its children.
        expect(pages[0]!.blocks[0]!.box).toEqual([10, 10, 900, 450]);
        expect(pages[0]!.blocks[0]!.paragraphs.map((paragraph) => paragraph.direction)).toEqual(['ltr', 'rtl']);
        expect(pages[0]!.blocks[1]!.paragraphs[0]!.lines[0]!.box).toEqual([0, 600, 300, 700]);
        expect(pages[1]).toEqual({
            box: [0, 900, 50, 950],
            width: 50,
            height: 50,
            blocks: [
                {
                    box: [0, 900, 50, 950],
                    paragraphs: [
                        {
                            box: [0, 900, 50, 950],
                            direction: 'ltr',
                            lines: [
                                {
                                    kind: 'line',
                                    box: [0, 900, 50, 950],
                                    direction: 'ltr',
                                    words: [{text: 'pageless', box: [0, 900, 50, 950], confidence: 90, direction: 'ltr'}],
                                },
                            ],
                        },
                    ],
                },
            ],
        });
    });

    it('reads past malformed tags in time linear in their length', {timeout: 3_000}, () => {
        const before = page(word(1, '0 0 100 100', 90, 'before'));
        // Each `<b` starts a tag that never ends; a tag scanner that retries from each one is quadratic.
        const unterminated = hocrDocument(`${before}\n<span class='ocrx_word' title='bbox 0 0 1 1' ${'<b '.repeat(70_000)}`);
        expect(unterminated.length).toBeGreaterThan(200_000);
        expect(readWords(unterminated).map((entry) => entry.text)).toEqual(['before']);
        // An attribute name with no value, scanned once rather than from each of its characters.
        const longName = hocrDocument(
            page(
                `${word(1, '0 0 100 100', 90, 'before')}\n      <span ${'a'.repeat(200_000)}>skipped</span>\n${word(2, '100 0 200 100', 90, 'after')}`,
            ),
        );
        expect(readWords(longName).map((entry) => entry.text)).toEqual(['before', 'after']);
        // A quoted value may hold `>`, and a tag left open at the end of the file ends the document.
        const quoted = hocrDocument(
            page(`${word(1, '0 0 100 100', 90, 'kept', ` data-x='a>b' data-y="c>d"`)}\n      <span title='never closed`),
        );
        expect(readWords(quoted).map((entry) => entry.text)).toEqual(['kept']);
    });

    it('unions the boxes of any number of words under an inferred parent', {timeout: 10_000}, () => {
        const count = 150_000;
        const words = Array.from(
            {length: count},
            (_, index) =>
                `<span class='ocrx_word' title='bbox ${index} ${index % 7} ${index + 1} ${20 + (index % 5)}; x_wconf 90'>w</span>`,
        );
        const pages = readHocrPages(words.join(''));
        expect(pages).toHaveLength(1);
        const [line] = pages[0]!.blocks[0]!.paragraphs[0]!.lines;
        expect(line!.words).toHaveLength(count);
        expect(line!.box).toEqual([0, 0, count, 24]);
        expect(pages[0]!.box).toEqual([0, 0, count, 24]);
    });

    it('reads the words of hOCR written with character boxes and LSTM alternatives as `readHocrLines` does', () => {
        const fixtures = join(process.cwd(), 'tests/fixtures/electron/early-print');
        for (const model of ['lat', 'ita_old', 'fra']) {
            const hocr = gunzipSync(readFileSync(join(fixtures, `breviary-1677-rubrics.${model}.hocr.gz`))).toString('utf8');
            const legacyLines = readHocrLines(hocr);
            const lines = readLines(hocr);
            expect(lines.map((entry) => entry.box)).toEqual(legacyLines.map((entry) => entry.box));
            expect(lines.map((entry) => entry.words.map((item) => item.text.normalize('NFC')))).toEqual(
                legacyLines.map((entry) => entry.words.map(hocrWordText)),
            );
        }
    });
});

describe('decodeHocrEntities', () => {
    it('decodes named, decimal and hexadecimal references and leaves the rest as written', () => {
        expect(decodeHocrEntities('&amp;amp; &#65;&#x42;&#x1F600; &bogus; &#xDFFF;')).toBe('&amp; AB\u{1F600} &bogus; &#xDFFF;');
    });
});

describe('hOCR and TSV parity', () => {
    const firstBlock = `   <div class='ocr_carea' id='block_1_1' title="bbox 81 67 1109 234">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 81 67 1109 234">
${line(1, 'bbox 81 67 400 124; baseline 0 -14', [word(1, '81 67 177 110', 96, 'The'), word(2, '198 67 342 124', 93, '&amp;')])}
${line(2, 'bbox 81 177 725 234; baseline 0 -14', [word(3, '81 177 162 220', 17, 'fox')])}
    </p>
   </div>`;
    const hocr = hocrDocument(
        page(`${firstBlock}
   <div class='ocr_carea' id='block_1_2' title="bbox 1001 260 1518 335">
    <p class='ocr_par' dir='rtl' id='par_1_2' lang='ara' title="bbox 1001 260 1518 335">
${line(3, 'bbox 1001 260 1518 335; baseline 0 -8', [word(4, '1380 260 1516 335', 49, `0000${RLM}`, " lang='eng'"), word(5, '1001 260 1089 300', 92, 'بكم')])}
    </p>
   </div>`),
    );
    const rows: TTsvRow[] = [
        [1, 0, 0, 0, 0, 0, 0, 1600, 400, -1, ''],
        [2, 1, 0, 0, 0, 81, 67, 1028, 167, -1, ''],
        [3, 1, 1, 0, 0, 81, 67, 1028, 167, -1, ''],
        [4, 1, 1, 1, 0, 81, 67, 319, 57, -1, ''],
        [5, 1, 1, 1, 1, 81, 67, 96, 43, 96.4, 'The'],
        [5, 1, 1, 1, 2, 198, 67, 144, 57, 93.1, '&'],
        [4, 1, 1, 2, 0, 81, 177, 644, 57, -1, ''],
        [5, 1, 1, 2, 1, 81, 177, 81, 43, 17.9, 'fox'],
        [2, 2, 0, 0, 0, 1001, 260, 517, 75, -1, ''],
        [3, 2, 1, 0, 0, 1001, 260, 517, 75, -1, ''],
        [4, 2, 1, 1, 0, 1001, 260, 517, 75, -1, ''],
        [5, 2, 1, 1, 1, 1380, 260, 136, 75, 49.38, `0000${RLM}`],
        [5, 2, 1, 1, 2, 1001, 260, 88, 40, 92.9, 'بكم'],
    ];

    it('finds no difference between the hOCR and the TSV of the same recognition', () => {
        expect(findHocrTsvMismatches(hocr, tsvDocument(rows))).toEqual([]);
        expect(() => assertHocrMatchesTsv(hocr, tsvDocument(rows))).not.toThrow();
    });

    it('reports a word whose text or box differs', () => {
        const taller = editRow(rows, '&', (row) => {
            row[8] = 58;
        });
        const edited = editRow(taller, `0000${RLM}`, (row) => {
            row[10] = '0001';
        });
        expect(findHocrTsvMismatches(hocr, tsvDocument(edited))).toEqual([
            'word 1: hOCR "&" [198 67 342 124], TSV "&" [198 67 342 125]',
            'word 3: hOCR "0000" [1380 260 1516 335], TSV "0001" [1380 260 1516 335]',
        ]);
    });

    it('reports words grouped into other lines, paragraphs or blocks', () => {
        const regrouped = editRow(rows, 'fox', (row) => {
            row[3] = 1;
            row[4] = 3;
        });
        expect(findHocrTsvMismatches(hocr, tsvDocument(regrouped))).toEqual(['word 2 ("fox") starts a line in only one output']);

        const moveToFoxLine = (row: TTsvRow) => {
            row[1] = 1;
            row[3] = 2;
        };
        const oneBlock = editRow(editRow(rows, `0000${RLM}`, moveToFoxLine), 'بكم', moveToFoxLine);
        expect(findHocrTsvMismatches(hocr, tsvDocument(oneBlock))).toEqual([
            'word 3 ("0000") starts a block in only one output',
            'word 3 ("0000") starts a paragraph in only one output',
            'word 3 ("0000") starts a line in only one output',
        ]);
    });

    it('reports missing words, unusable TSV boxes and differing confidence', () => {
        expect(findHocrTsvMismatches(hocr, tsvDocument(rows.filter((row) => row[10] !== 'fox')))).toEqual([
            'hOCR has 5 words, TSV has 4',
            'word 2: hOCR "fox" [81 177 162 220], TSV "0000" [1380 260 1516 335]',
            'word 3: hOCR "0000" [1380 260 1516 335], TSV "بكم" [1001 260 1089 300]',
            'word 4: hOCR "بكم" [1001 260 1089 300], TSV nothing',
        ]);

        const zeroWidth = editRow(rows, 'fox', (row) => {
            row[7] = 0;
        });
        expect(findHocrTsvMismatches(hocr, tsvDocument(zeroWidth))).toEqual(['1 TSV words have no usable box']);

        const confident = editRow(rows, 'fox', (row) => {
            row[9] = 20.5;
        });
        expect(findHocrTsvMismatches(hocr, tsvDocument(confident))).toEqual(['word 2 ("fox") has confidence 20 or more in TSV only']);
        expect(() => assertHocrMatchesTsv(hocr, tsvDocument(confident))).toThrow(
            /hOCR words differ from TSV words:\nword 2 \("fox"\) has confidence 20 or more in TSV only/u,
        );
    });

    it('compares the confidence of each word, not only the set of confident words', () => {
        // Two identical words at the same x and width on two lines; the outputs disagree on which one is confident.
        const echoes = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 100 0 200 140">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 100 0 200 140">
${line(1, 'bbox 100 0 200 40; baseline 0 -5', [word(1, '100 0 200 40', 90, 'echo')])}
${line(2, 'bbox 100 100 200 140; baseline 0 -5', [word(2, '100 100 200 140', 10, 'echo')])}
    </p>
   </div>`),
        );
        const echoRows = (first: number, second: number): TTsvRow[] => [
            [1, 0, 0, 0, 0, 0, 0, 1600, 400, -1, ''],
            [2, 1, 0, 0, 0, 100, 0, 100, 140, -1, ''],
            [3, 1, 1, 0, 0, 100, 0, 100, 140, -1, ''],
            [4, 1, 1, 1, 0, 100, 0, 100, 40, -1, ''],
            [5, 1, 1, 1, 1, 100, 0, 100, 40, first, 'echo'],
            [4, 1, 1, 2, 0, 100, 100, 100, 40, -1, ''],
            [5, 1, 1, 2, 1, 100, 100, 100, 40, second, 'echo'],
        ];

        expect(findHocrTsvMismatches(echoes, tsvDocument(echoRows(90.2, 10.7)))).toEqual([]);
        expect(findHocrTsvMismatches(echoes, tsvDocument(echoRows(10.7, 90.2)))).toEqual([
            'word 0 ("echo") has confidence 20 or more in hOCR only',
            'word 1 ("echo") has confidence 20 or more in TSV only',
        ]);
    });

    it('groups the words of each page apart, as Tesseract numbers each page afresh', () => {
        // One block per page: without its page number, the TSV's second page continues the first page's block.
        const twoPages = hocrDocument(`${page(firstBlock)}\n${page(firstBlock)}`);
        const firstBlockRows = rows.slice(0, 8);

        expect(findHocrTsvMismatches(twoPages, tsvDocument(firstBlockRows, firstBlockRows))).toEqual([]);
        expect(findHocrTsvMismatches(twoPages, tsvDocument([...firstBlockRows, ...firstBlockRows]))).toEqual([
            'word 3 ("The") starts a block in only one output',
            'word 3 ("The") starts a paragraph in only one output',
        ]);
        const regrouped = editRow(firstBlockRows, 'fox', (row) => {
            row[3] = 1;
        });
        expect(findHocrTsvMismatches(twoPages, tsvDocument(firstBlockRows, regrouped))).toEqual([
            'word 5 ("fox") starts a line in only one output',
        ]);
    });

    const plan = (outputBase: string, outputs: ITesseractOutputs) =>
        createTesseractPassPlan({outputBase, languages: ['eng'], dpi: 300, outputs});
    /** An engine writing `hocrBytes` for each hOCR, `tsvBytes` for each TSV and one byte for each PDF. */
    const fakeEngine = (hocrBytes: Uint8Array, tsvBytes: Uint8Array) =>
        vi.fn(async (request: IOcrEngineRequest) => ({
            passes: request.passes.map((pass) => ({
                stderr: '',
                outputs: listTesseractPassOutputs(pass).map((path) =>
                    path.endsWith('.hocr') ? hocrBytes : path.endsWith('.tsv') ? tsvBytes : new Uint8Array([1]),
                ),
            })),
        }));

    it('checks every TSV pass of an engine request against word hOCR it does not return', async () => {
        const encoder = new TextEncoder();
        const tsv = encoder.encode(tsvDocument(rows));
        const recognize = fakeEngine(encoder.encode(hocr), tsv);
        const checked = withHocrTsvParityCheck(recognize);
        const request: IOcrEngineRequest = {
            image: new Uint8Array(),
            passes: [plan('/work/out', {pdf: true, tsv: true}), plan('/work/early', {hocr: true}), plan('/work/pdf', {pdf: true})],
        };

        const result = await checked(request);
        const [sent, early, pdfOnly] = recognize.mock.calls[0]![0].passes;
        // Only the TSV pass changes: it writes hOCR too, on the same warm instance and without character boxes.
        expect(sent).toEqual({
            ...request.passes[0],
            runtime: {...request.passes[0]!.runtime, outputs: {pdf: true, tsv: true, hocr: true}},
        });
        expect(sent!.initKey).toBe(request.passes[0]!.initKey);
        expect(buildTesseractPassArgv(sent!, {bilevel: false}).join(' ')).toContain('-c tessedit_create_hocr=1 -c hocr_char_boxes=0');
        expect([early, pdfOnly]).toEqual(request.passes.slice(1));
        expect(buildTesseractPassArgv(early!, {bilevel: false}).join(' ')).toContain('-c tessedit_create_hocr=1 -c hocr_char_boxes=1');
        // The caller gets the outputs its plans list: the PDF and TSV, the early-print hOCR, the PDF.
        expect(result.passes.map((pass) => pass.outputs.length)).toEqual([2, 1, 1]);
        expect(result.passes[0]!.outputs[1]).toBe(tsv);

        recognize.mockImplementationOnce(fakeEngine(encoder.encode(hocrDocument('')), tsv));
        await expect(checked(request)).rejects.toThrow('hOCR has 0 words, TSV has 5');
    });

    it('checks a pass that asks for both TSV and hOCR against its own hOCR and returns that hOCR', async () => {
        const encoder = new TextEncoder();
        const tsv = encoder.encode(tsvDocument(rows));
        const ownHocr = encoder.encode(hocr);
        const recognize = fakeEngine(ownHocr, tsv);
        const checked = withHocrTsvParityCheck(recognize);
        // The early-print base pass: PDF, TSV and hOCR with character boxes, in the order the engine returns them.
        const request: IOcrEngineRequest = {image: new Uint8Array(), passes: [plan('/work/out', {pdf: true, tsv: true, hocr: true})]};
        expect(request.passes[0]!.runtime.hocrCharBoxes).toBe(true);

        const result = await checked(request);
        expect(recognize.mock.calls[0]![0].passes).toEqual(request.passes);
        expect(result.passes[0]!.outputs).toHaveLength(3);
        expect(result.passes[0]!.outputs[1]).toBe(tsv);
        expect(result.passes[0]!.outputs[2]).toBe(ownHocr);

        recognize.mockImplementationOnce(fakeEngine(encoder.encode(hocrDocument('')), tsv));
        await expect(checked(request)).rejects.toThrow('hOCR has 0 words, TSV has 5');
        expect(recognize.mock.calls[1]![0].passes).toEqual(request.passes);
    });
});
