import type {IOverlayTextInstructions, ISplitPagesInstructions} from '@contracts/browserPageOpsWriters';

export const SCAN_CLEANUP_LOAD_BUDGET = 512 * 1024 ** 2;
export const SCAN_CLEANUP_SPLIT: ISplitPagesInstructions = {
    pages: [
        {
            sourcePageIndex: 0,
            rotationQuarterTurns: 0,
            outputs: [{cropRect: {x: 0, y: 0, width: 200, height: 100}}],
        },
    ],
};
export const SCAN_CLEANUP_OVERLAY: IOverlayTextInstructions = {
    pages: [{sourcePageIndex: 0, outputPageIndex: 0, matrix: [1, 0, 0, 1, 0, 0]}],
};

/** A classic-xref PDF with real text. Padding lives in a sparse stream that is outside the page tree. */
export function scanCleanupLosslessFixture({padding = 0, pageStream = 0, withText = true} = {}) {
    const segments: {at: number; bytes: Uint8Array<ArrayBuffer>}[] = [];
    const offsets: number[] = [];
    const encoder = new TextEncoder();
    let size = 0;
    function put(text: string) {
        const bytes = encoder.encode(text);
        segments.push({at: size, bytes});
        size += bytes.byteLength;
    }
    function object(id: number, text: string) {
        offsets[id] = size;
        put(`${id} 0 obj\n${text}\nendobj\n`);
    }
    function stream(id: number, content: string, zeros: number) {
        offsets[id] = size;
        put(`${id} 0 obj\n<< /Length ${content.length + zeros} >>\nstream\n${content}`);
        size += zeros;
        put('\nendstream\nendobj\n');
    }

    put('%PDF-1.7\n');
    object(1, '<< /Type /Catalog /Pages 2 0 R >>');
    object(2, '<< /Type /Pages /Kids [3 0 R] /Count 1 >>');
    object(3, '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 160] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>');
    stream(4, withText ? 'BT /F1 12 Tf 20 40 Td (Range-backed text) Tj ET' : 'q Q', pageStream);
    object(5, '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>');
    stream(6, '', padding);
    const xref = size;
    put(
        `xref\n0 7\n0000000000 65535 f \n${offsets
            .slice(1)
            .map((offset) => `${String(offset).padStart(10, '0')} 00000 n \n`)
            .join('')}trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`,
    );
    return {size, segments};
}
