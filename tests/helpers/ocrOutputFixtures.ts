import { writeFile } from 'node:fs/promises';
import { createCanvas } from '@napi-rs/canvas';
import { PDFDocument, PDFName, StandardFonts } from 'pdf-lib';
import type { IPageText } from '@electron/features/search/pageText';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';

/**
 * Three pages matching scanned books that typeset vector folios or footnotes beside scans:
 * page 1 is born-digital text without a scan, page 2 is a body scan with a visible
 * painted page number in the top margin, and page 3 is a body scan with a visible
 * painted page number and a short vector footnote at the bottom.
 */
export async function writeHybridScannedFolioFixturePdf(filePath: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);

    const renderBodyScan = async (label: string) => {
        const canvas = createCanvas(1126, 1800);
        const context = canvas.getContext('2d');
        context.fillStyle = '#ffffff';
        context.fillRect(0, 0, canvas.width, canvas.height);
        context.fillStyle = '#111111';
        context.font = '60px EvbOcrJourneySans';
        context.fillText(label, 80, 420);
        return doc.embedPng(canvas.toBuffer('image/png'));
    };

    const scanPage2 = await renderBodyScan('Quiet meadow anchor');
    const scanPage3 = await renderBodyScan('Harbor lantern signal');

    // Page 1: pure born-digital text (no raster scan).
    const p1 = doc.addPage([612, 792]);
    p1.node.setFontDictionary(PDFName.of('F1'), font.ref);
    p1.node.set(PDFName.of('Contents'), doc.context.register(doc.context.stream('BT /F1 24 Tf 72 600 Td (Copper weather beacon) Tj ET')));

    // Page 2: body scan (~64% area) + visible painted page number "8" in the top margin.
    const p2 = doc.addPage([612, 792]);
    p2.node.setFontDictionary(PDFName.of('F1'), font.ref);
    p2.node.setXObject(PDFName.of('Im0'), scanPage2.ref);
    p2.node.set(
        PDFName.of('Contents'),
        doc.context.register(doc.context.stream('BT /F1 12 Tf 72 748 Td (8) Tj ET\nq 468 0 0 660 72 60 cm /Im0 Do Q')),
    );

    // Page 3: body scan (~62% area) + visible painted page number "22" + short bottom footnote.
    const p3 = doc.addPage([612, 792]);
    p3.node.setFontDictionary(PDFName.of('F1'), font.ref);
    p3.node.setXObject(PDFName.of('Im0'), scanPage3.ref);
    p3.node.set(
        PDFName.of('Contents'),
        doc.context.register(
            doc.context.stream(
                'BT /F1 12 Tf 72 748 Td (22) Tj ET\nq 468 0 0 640 72 80 cm /Im0 Do Q\nBT /F1 12 Tf 72 42 Td (Original footnote preserved) Tj ET',
            ),
        ),
    );

    await writeFile(filePath, await doc.save());
    return filePath;
}

/**
 * Counts, per page of an OCR result of {@link writeHybridScannedFolioFixturePdf},
 * the native text kept, each scanned body recognized, and each painted folio
 * and footnote. Every count is 1 when OCR kept the painted text exactly once.
 */
export function countHybridScannedFolioWords(pages: readonly IPageText[]) {
    const countWord = (index: number, word: string) => (pages[index]?.text ?? '').toLocaleLowerCase().split(word).length - 1;
    return {
        counts: {
            nativePageKeptOnce: countWord(0, 'beacon'),
            folioScanBodyRecognized: countWord(1, 'meadow'),
            folioNumberNotDuplicated: countWord(1, '8'),
            footnoteScanBodyRecognized: countWord(2, 'lantern'),
            footnoteNumberNotDuplicated: countWord(2, '22'),
            footnoteTextNotDuplicated: countWord(2, 'footnote'),
        },
        pages,
    };
}

/**
 * Reads an OCR result of {@link writeHybridScannedFolioFixturePdf} and counts
 * the preserved native, scanned, folio, and footnote text on each page.
 */
export async function readHybridScannedFolioWordCounts(
    pdfPath: string,
    readPages: (path: string) => Promise<readonly IPageText[]> = extractPdfDocumentText,
) {
    const pages = await readPages(pdfPath);
    return countHybridScannedFolioWords(pages);
}
