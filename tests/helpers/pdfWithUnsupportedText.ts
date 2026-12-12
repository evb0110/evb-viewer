import { readFile } from 'node:fs/promises';
import { PDFDocument, PDFName, type PDFPage, StandardFonts } from 'pdf-lib';

export async function addUnsupportedText(page: PDFPage, hidden = false) {
    const bytes = await readFile('public/fonts/annotation/DejaVuSans.ttf');
    const { context } = page.doc;
    const descriptor = context.register(
        context.obj({
            Type: 'FontDescriptor',
            FontName: 'DejaVuSans',
            Flags: 32,
            FontBBox: [0, -236, 1000, 928],
            ItalicAngle: 0,
            Ascent: 928,
            Descent: -236,
            CapHeight: 729,
            StemV: 80,
            FontFile2: context.register(context.stream(bytes, { Length1: bytes.length })),
        }),
    );
    const font = context.register(
        context.obj({
            Type: 'Font',
            Subtype: 'TrueType',
            BaseFont: 'DejaVuSans',
            FontDescriptor: descriptor,
            FirstChar: 32,
            LastChar: 126,
            Widths: Array.from({ length: 95 }, () => 600),
        }),
    );
    page.node.setFontDictionary(PDFName.of('F2'), font);
    page.node.addContentStream(
        context.register(context.stream(`BT ${hidden ? 3 : 0} Tr /F2 12 Tf 72 120 Td (Unknown encoding) Tj 0 Tr ET`)),
    );
}

/** An embedded TrueType font without an encoding between two readable pages, then a genuinely blank page. */
export async function buildPdfWithUnsupportedText() {
    const pdf = await PDFDocument.create();
    const regular = await pdf.embedFont(StandardFonts.Helvetica);
    pdf.addPage().drawText('First readable page', { font: regular });
    const page = pdf.addPage();
    await addUnsupportedText(page);
    pdf.addPage().drawText('Third readable page', { font: regular });
    pdf.addPage();
    const mixed = pdf.addPage();
    await addUnsupportedText(mixed);
    mixed.drawText('Fifth readable page', { font: regular, x: 72, y: 700 });
    return pdf.save();
}

export const EXPECTED_PARTIAL_PDF_TEXT = [
    { pageNumber: 1, text: 'First readable page' },
    { pageNumber: 2, text: '', textUnavailable: true },
    { pageNumber: 3, text: 'Third readable page' },
    { pageNumber: 4, text: '' },
    { pageNumber: 5, text: '', textUnavailable: true },
];

export const EXPECTED_VISIBLE_PDF_TEXT = [
    ...EXPECTED_PARTIAL_PDF_TEXT.slice(0, 4),
    { pageNumber: 5, text: 'Fifth readable page', incompleteText: true },
];
