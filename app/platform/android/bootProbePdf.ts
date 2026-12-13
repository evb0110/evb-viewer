// A blank page with fixed byte offsets. Allocate fresh bytes because the worker takes ownership.
export function bootProbePdf() {
    return new TextEncoder().encode(
        [
            '%PDF-1.4',
            '1 0 obj',
            '<< /Type /Catalog /Pages 2 0 R >>',
            'endobj',
            '2 0 obj',
            '<< /Type /Pages /Count 1 /Kids [3 0 R] >>',
            'endobj',
            '3 0 obj',
            '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << >> >>',
            'endobj',
            'xref',
            '0 4',
            '0000000000 65535 f\r',
            '0000000009 00000 n\r',
            '0000000058 00000 n\r',
            '0000000115 00000 n\r',
            'trailer',
            '<< /Size 4 /Root 1 0 R >>',
            'startxref',
            '201',
            '%%EOF',
            '',
        ].join('\n'),
    );
}
