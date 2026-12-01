import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {gunzipSync} from 'node:zlib';
import {describe, expect, it} from 'vitest';
import {decodeHocrEntities, hocrPagesToLines, hocrWordText, readHocrLines, readHocrPages, type IHocrPage} from '@ocr-core/hocrReading';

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
                                        letterHeight: 57,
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
                                        letterHeight: 57,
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
                                        letterHeight: 57,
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

    it('reads past malformed tags in time linear in their length', () => {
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

    it('unions the boxes of any number of words under an inferred parent', () => {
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
            const pages = readHocrPages(hocr);
            const lines = pages.flatMap((entry) =>
                entry.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines)),
            );
            expect(lines.map((entry) => entry.box)).toEqual(legacyLines.map((entry) => entry.box));
            expect(lines.map((entry) => entry.words.map((item) => item.text.normalize('NFC')))).toEqual(
                legacyLines.map((entry) => entry.words.map(hocrWordText)),
            );
            expect(hocrPagesToLines(pages).map((entry) => entry.letterHeight)).toEqual(legacyLines.map((entry) => entry.letterHeight));
        }
    });

    it('carries x_size through hocrPagesToLines and falls back to line box height when absent', () => {
        const hocr = hocrDocument(
            page(`   <div class='ocr_carea' id='block_1_1' title="bbox 0 0 900 200">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 0 0 900 200">
     <span class='ocr_line' id='line_1_1' title="bbox 10 10 300 60; x_size 28.5">
${word(1, '10 10 100 60', 95, 'Sized')}
     </span>
     <span class='ocr_line' id='line_1_2' title="bbox 10 100 300 142">
${word(2, '10 100 100 142', 95, 'Fallback')}
     </span>
    </p>
   </div>`),
        );

        const pages = readHocrPages(hocr);
        const pageLines = pages[0]!.blocks[0]!.paragraphs[0]!.lines;
        expect(pageLines[0]!.letterHeight).toBe(28.5);
        expect(Object.hasOwn(pageLines[1]!, 'letterHeight')).toBe(false);
        expect(hocrPagesToLines(pages).map((entry) => entry.letterHeight)).toEqual([28.5, 42]);
    });
});

describe('decodeHocrEntities', () => {
    it('decodes named, decimal and hexadecimal references and leaves the rest as written', () => {
        expect(decodeHocrEntities('&amp;amp; &#65;&#x42;&#x1F600; &bogus; &#xDFFF;')).toBe('&amp; AB\u{1F600} &bogus; &#xDFFF;');
    });
});
