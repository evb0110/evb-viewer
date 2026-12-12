import { describe, expect, it } from 'vitest';
import { getDocument } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { coalesceMirroredRtlTextLayerItems } from '@pdf-core/pdfTextItems';

function buildSinglePagePdf(contentStream: string, { width = 422, height = 628 }: { width?: number; height?: number } = {}) {
    const encoder = new TextEncoder();
    const streamBytes = encoder.encode(contentStream);
    const objects = [
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n',
        `3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${width} ${height}] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n`,
        '4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>\nendobj\n',
        `5 0 obj\n<< /Length ${streamBytes.length} >>\nstream\n${contentStream}\nendstream\nendobj\n`,
    ];
    let pdf = '%PDF-1.4\n';
    const offsets: number[] = [0];
    for (const object of objects) {
        offsets.push(encoder.encode(pdf).length);
        pdf += object;
    }
    const xrefOffset = encoder.encode(pdf).length;
    pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
    for (let index = 1; index < offsets.length; index += 1) {
        pdf += `${String(offsets[index]).padStart(10, '0')} 00000 n \n`;
    }
    pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return encoder.encode(pdf);
}

async function extractTextItems(contentStream: string) {
    const data = buildSinglePagePdf(contentStream);
    const loadingTask = getDocument({
        data,
        verbosity: 0,
    });
    try {
        const doc = await loadingTask.promise;
        const page = await doc.getPage(1);
        const content = await page.getTextContent();
        return {
            items: content.items.filter((item): item is Extract<(typeof content.items)[number], { str: string }> => 'str' in item),
            styles: content.styles,
        };
    } finally {
        await loadingTask.destroy();
    }
}

describe('PDF.js rotated/deskewed OCR lines with per-word Tz', () => {
    it('keeps a deskewed OCR line with varying Tz in a single chunk without spurious EOLs', async () => {
        const stream = [
            'q',
            '1.0000602 -0.0021817517 0.0021817966 1.0000398 -69.53594 50.429417 cm',
            'BT',
            '3 Tr',
            '/F1 6.849351 Tf',
            '104.60784 Tz 1.0830489 0 0 1 96.48 70.43065 Tm (Herstellung: ) Tj',
            '126.82353 Tz 1.0830489 0 0 1 153.8 70.43065 Tm (Druck ) Tj',
            '110.0 Tz 1.0830489 0 0 1 182.9 70.43065 Tm (Partner ) Tj',
            '155.29411 Tz 1.0830489 0 0 1 218.5 70.43065 Tm (GmbH, ) Tj',
            '133.45589 Tz 1.0830489 0 0 1 256.4 70.43065 Tm (Hemsbach) Tj',
            'ET',
            'Q',
        ].join('\n');

        const { items } = await extractTextItems(stream);
        const nonEmpty = items.filter((item) => item.str.trim().length > 0);
        expect(nonEmpty).toHaveLength(1);
        expect(nonEmpty[0]?.str).toBe('Herstellung: Druck Partner GmbH, Hemsbach');
        expect(nonEmpty[0]?.hasEOL).toBe(false);
    });

    it('keeps multi-line deskewed OCR blocks cleanly separated only between lines', async () => {
        // Courier advance is 0.6 em; place each word right after the previous word + a 0.35 em space.
        const stream = [
            'q',
            '1.0000602 -0.0021817517 0.0021817966 1.0000398 -69.53594 50.429417 cm',
            'BT 3 Tr',
            '/F1 6.953 Tf',
            '129.4 Tz 1 0 0 1 148.80 111.85 Tm (Georg ) Tj',
            '134.3 Tz 1 0 0 1 178.20 111.85 Tm (Olms ) Tj',
            '153.1 Tz 1 0 0 1 203.10 111.85 Tm (AG,) Tj',
            '/F1 6.474 Tf',
            '161.3 Tz 1 0 0 1 173.04 99.69 Tm (ISBN ) Tj',
            '124.3 Tz 1 0 0 1 200.60 99.69 Tm (3-487-09479-7) Tj',
            'ET',
            'Q',
        ].join('\n');

        const { items } = await extractTextItems(stream);
        const nonEmpty = items.filter((item) => item.str.trim().length > 0);
        expect(nonEmpty.map((item) => item.str)).toEqual(['Georg Olms AG,', 'ISBN 3-487-09479-7']);
        expect(nonEmpty.every((item) => !item.hasEOL)).toBe(true);
    });

    it('keeps strongly rotated lines with varying Tz in a single chunk', async () => {
        const radians = (15 * Math.PI) / 180;
        const cos = Math.cos(radians).toFixed(6);
        const sin = Math.sin(radians).toFixed(6);
        const negSin = (-Math.sin(radians)).toFixed(6);
        const stream = [
            'q',
            `${cos} ${sin} ${negSin} ${cos} 80 120 cm`,
            'BT 3 Tr /F1 10 Tf',
            '90 Tz 1 0 0 1 0 0 Tm (Alpha ) Tj',
            '140 Tz 1 0 0 1 30.5 0 Tm (Beta ) Tj',
            '75 Tz 1 0 0 1 67.6 0 Tm (Gamma) Tj',
            'ET',
            'Q',
        ].join('\n');

        const { items } = await extractTextItems(stream);
        const nonEmpty = items.filter((item) => item.str.trim().length > 0);
        expect(nonEmpty).toHaveLength(1);
        expect(nonEmpty[0]?.str).toBe('Alpha Beta Gamma');
        expect(nonEmpty[0]?.hasEOL).toBe(false);
    });

    it('keeps sheared oblique lines with varying Tz in a single chunk', async () => {
        const stream = [
            'BT 3 Tr /F1 10 Tf',
            '95 Tz 1 0 0.2 1 40 200 Tm (Oblique ) Tj',
            '135 Tz 1 0 0.2 1 83.4 200 Tm (OCR ) Tj',
            '85 Tz 1 0 0.2 1 111.2 200 Tm (text) Tj',
            'ET',
        ].join('\n');

        const { items } = await extractTextItems(stream);
        const nonEmpty = items.filter((item) => item.str.trim().length > 0);
        expect(nonEmpty).toHaveLength(1);
        expect(nonEmpty[0]?.str).toBe('Oblique OCR text');
        expect(nonEmpty[0]?.hasEOL).toBe(false);
    });

    it('preserves deskewed mirrored glyphs without spurious EOL splits for RTL coalescing', async () => {
        // Mirror each glyph across X (negative horizontal scale) under a deskew CTM,
        // varying Tz between adjacent words as EVB's OCR layer does.
        const stream = [
            'q',
            '0.9999976 -0.0021817 0.0021817 0.9999976 0 0 cm',
            'BT 3 Tr',
            '/F1 10.001 Tf 120 Tz -1 0 0 1 200 120 Tm (a) Tj',
            '/F1 10.002 Tf 120 Tz -1 0 0 1 192.8 120 Tm (b) Tj',
            '/F1 10.003 Tf 85 Tz -1 0 0 1 180 120 Tm (c) Tj',
            '/F1 10.004 Tf 85 Tz -1 0 0 1 174.9 120 Tm (d) Tj',
            'ET',
            'Q',
        ].join('\n');

        const { items, styles } = await extractTextItems(stream);
        const nonEmpty = items.filter((item) => item.str.trim().length > 0);
        expect(nonEmpty.every((item) => !item.hasEOL)).toBe(true);
        // Coalescing stays a no-op for LTR-dir ASCII glyphs; verify no spurious empty EOL markers either.
        expect(items.filter((item) => item.hasEOL)).toHaveLength(0);
        expect(coalesceMirroredRtlTextLayerItems(items, styles)).toBe(items);
    });
});
