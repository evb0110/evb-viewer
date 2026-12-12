import { open } from 'node:fs/promises';

/** The large variants are sparse on disk: an inert gap crosses 2 GiB, or a single stream declares that extent. */
export async function writeQpdfRangeFixture(path: string, label: string, width: number, extent: 'dense' | 'sparse' | 'stream') {
    const file = await open(path, 'w');
    try {
        let offset = 0;
        const put = async (text: string) => {
            const bytes = Buffer.from(text, 'ascii');
            const { bytesWritten } = await file.write(bytes, 0, bytes.length, offset);
            if (bytesWritten !== bytes.length) {
                throw new Error('Short fixture write');
            }
            offset += bytesWritten;
        };
        await put('%PDF-1.7\n');
        if (extent === 'sparse') {
            offset += 2 ** 31 + 64 * 1024;
        }
        const objects = [
            '<< /Type /Catalog /Pages 2 0 R >>',
            '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
            `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${width} 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>`,
            '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
        ];
        const offsets: number[] = [];
        for (const [index, object] of objects.entries()) {
            offsets.push(offset);
            await put(`${index + 1} 0 obj\n${object}\nendobj\n`);
        }
        const visible = `BT /F1 12 Tf 20 120 Td (${label}) Tj ET\n`;
        const content = extent === 'dense' ? visible + 'q Q % dense padding\n'.repeat(120_000) : visible;
        offsets.push(offset);
        const streamLength = extent === 'stream' ? 2_254_857_830 : content.length;
        await put(`5 0 obj\n<< /Length ${streamLength} >>\nstream\n`);
        await put(content);
        offset += streamLength - content.length;
        await put('\nendstream\nendobj\n');
        const xrefAt = offset;
        await put(
            `xref\n0 6\n0000000000 65535 f \n${offsets.map((at) => `${String(at).padStart(10, '0')} 00000 n \n`).join('')}` +
                `trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${xrefAt}\n%%EOF\n`,
        );
    } finally {
        await file.close();
    }
}
