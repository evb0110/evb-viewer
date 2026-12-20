// Rebuild the same one-page fixture as the hardware input lane. Two rows are
// in PDF paint order. The combining mark has zero advance. The five CID to
// glyph mappings below are specific to the bundled annotation font.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { copyFileSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { operation } from './operation.mjs';

function textPdf() {
    const font = readFileSync('public/fonts/annotation/NotoSansSyriac-Regular.ttf');
    assert.equal(createHash('sha256').update(font).digest('hex'), '7e05622602dd5333006807f61b30452a94cca0a0791047a120edff00cf189082');
    const stream = (value, attributes = '') => `<< /Length ${value.length}${attributes} >>\nstream\n${value}\nendstream`;
    const objects = [
        '<< /Type /Catalog /Pages 2 0 R >>',
        '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
        '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>',
        stream(
            'BT /F1 20 Tf 1 0 0 1 100 700 Tm <0001000200030004> Tj ET\nBT /F1 20 Tf 1 0 0 1 100 650 Tm <000100050002000500030004> Tj ET',
        ),
        '<< /Type /Font /Subtype /Type0 /BaseFont /Probe /Encoding /Identity-H /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>',
        '<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Probe /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /CIDToGIDMap 10 0 R /DW 500 /W [1 [500 500 500 500 0]] /FontDescriptor 8 0 R >>',
        stream(`/CIDInit /ProcSet findresource begin
12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Probe def /CMapType 2 def
1 begincodespacerange <0000> <ffff> endcodespacerange
5 beginbfchar
<0001> <0710>
<0002> <0721>
<0003> <0720>
<0004> <072b>
<0005> <0735>
endbfchar
endcmap CMapName currentdict /CMap defineresource pop end end`),
        '<< /Type /FontDescriptor /FontName /Probe /Flags 4 /FontBBox [0 -200 1000 800] /Ascent 800 /Descent -200 /CapHeight 700 /ItalicAngle 0 /FontFile2 9 0 R /StemV 80 >>',
        stream(font.toString('hex') + '>', ` /Filter /ASCIIHexDecode /Length1 ${font.length}`),
        stream('0000000900a8009c011401a4>', ' /Filter /ASCIIHexDecode '),
    ];
    let pdf = '%PDF-1.7\n';
    let xref = 'xref\n0 11\n0000000000 65535 f \n';
    objects.forEach((obj, index) => {
        xref += `${String(pdf.length).padStart(10, '0')} 00000 n \n`;
        pdf += `${index + 1} 0 obj\n${obj}\nendobj\n`;
    });
    return `${pdf}${xref}trailer << /Size 11 /Root 1 0 R >>\nstartxref\n${pdf.length}\n%%EOF\n`;
}

function edits() {
    const text = 'ܫܠܳܡܳܐ ܥܰܡܟܽܘܢ ܘܥܰܡ ܪܽܘܚܳܟ݂ ܐܰܚܰܝ̈ ܡܫܺܝܚܳܐ ܐܶܬ݂ܳܐ';
    const textBoxes = [
        { rect: [60, 640, 300, 720], fontSize: 14, color: [180, 20, 20] },
        { rect: [320, 600, 560, 700], fontSize: 18, color: [20, 60, 170] },
        { rect: [80, 120, 540, 200], fontSize: 24, color: [10, 110, 40] },
    ].map((box, i) => ({ textBox: { pageIndex: 0, stableKey: `syriac-${i}`, text, rotation: 0, ...box } }));
    const document = operation([], {
        operation: 'textBoxAppearance',
        payload: { page: { view: [0, 0, 612, 792], rotation: 0, userUnit: 1 }, textBoxes },
    });
    return {
        intent: 'display',
        edits: {
            documents: [document.toString('base64')],
            entries: textBoxes.map(({ textBox }, i) => ({
                action: 'append',
                id: textBox.stableKey,
                appearanceDocument: 0,
                appearanceIndex: i,
            })),
        },
    };
}

const out = process.argv[2];
const pdf = readFileSync('landing/recorder/documents/noldeke-1880-raw-scan.pdf');
assert.ok(pdf.length > 4096);
writeFileSync(join(out, 'valid.pdf'), pdf);
writeFileSync(join(out, 'broken.pdf'), pdf.subarray(0, 4096));
copyFileSync('tests/fixtures/electron/djvu-fixtures/eusebius-syriac-1898-80-pages.djvu', join(out, 'valid.djvu'));
copyFileSync('tests/fixtures/djvu/sources/corrupt-truncated.djvu', join(out, 'broken.djvu'));
copyFileSync('tests/fixtures/optimize-typeset-photo.pdf', join(out, 'zoom.pdf'));
writeFileSync(join(out, 'text.pdf'), textPdf());
writeFileSync(join(out, 'slice.json'), JSON.stringify(edits()));
