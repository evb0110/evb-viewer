export interface IBlankPdfPageSize {
    readonly width: number;
    readonly height: number;
}

/** A4 portrait, in PDF points. */
export const A4_PORTRAIT_PAGE_SIZE = { width: 595, height: 842 } as const satisfies IBlankPdfPageSize;

/**
 * A PDF of blank pages with no content streams. The cross-reference offsets
 * are computed from the exact bytes, so readers need no repair.
 */
export function buildBlankPdf(pageCount: number, size: IBlankPdfPageSize = A4_PORTRAIT_PAGE_SIZE): Uint8Array {
    if (!Number.isInteger(pageCount) || pageCount < 1) {
        throw new RangeError('A blank PDF needs at least one page');
    }
    const pageIds = Array.from({ length: pageCount }, (_, index) => index + 3);
    const objects = [
        '<< /Type /Catalog /Pages 2 0 R >>',
        `<< /Type /Pages /Kids [${pageIds.map((id) => `${id} 0 R`).join(' ')}] /Count ${pageCount} >>`,
        ...pageIds.map(() => `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${size.width} ${size.height}] /Resources << >> >>`),
    ];
    let body = '%PDF-1.7\n%\u00e2\u00e3\u00cf\u00d3\n';
    const offsets: number[] = [];
    for (const [index, object] of objects.entries()) {
        offsets.push(body.length);
        body += `${index + 1} 0 obj\n${object}\nendobj\n`;
    }
    const xrefOffset = body.length;
    body += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
    body += offsets.map((offset) => `${String(offset).padStart(10, '0')} 00000 n \n`).join('');
    body += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    // Every character is below U+0100, so one byte per character keeps the offsets exact.
    return Uint8Array.from(body, (character) => character.charCodeAt(0));
}
