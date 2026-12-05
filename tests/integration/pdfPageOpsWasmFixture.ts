import {open, writeFile} from 'node:fs/promises';
import {PDFDocument, StandardFonts, rgb} from 'pdf-lib';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';

export const TIMEOUT_MS = 120_000;

export async function runQpdf(command: TQpdfCommand) {
    return runDesktopQpdfWasm(command, {
        maxStdoutBytes: 512 * 1024,
        maxStderrBytes: 512 * 1024,
        timeoutMs: TIMEOUT_MS,
    });
}

export async function createMultiPagePdf(filePath: string, pageCount: number, sizes?: Array<[number, number]>) {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    for (let i = 0; i < pageCount; i += 1) {
        const [width, height] = sizes?.[i] ?? [612, 792];
        const page = document.addPage([width, height]);
        page.drawText(`Page ${i + 1}`, {
            color: rgb(0.1, 0.1, 0.1),
            font,
            size: 18,
            x: 72,
            y: height - 72,
        });
    }
    await writeFile(filePath, await document.save());
}

/**
 * Builds a sparse PDF whose large unreferenced stream body is a
 * zero-filled sparse hole so the test uses negligible disk blocks while still
 * allowing a caller to exercise 64-bit offsets above 2^31.
 */
export async function createSparsePdf(filePath: string, payloadBytes: number) {
    const handle = await open(filePath, 'w');
    try {
        const enc = (text: string) => Buffer.from(text, 'latin1');
        let pos = 0;
        const offsets: number[] = [0];

        const writeAtCursor = async (buf: Buffer) => {
            await handle.write(buf, 0, buf.byteLength, pos);
            pos += buf.byteLength;
        };

        await writeAtCursor(enc('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n'));

        offsets[1] = pos;
        await writeAtCursor(enc('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'));

        offsets[2] = pos;
        await writeAtCursor(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'));

        offsets[3] = pos;
        await writeAtCursor(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n'));

        offsets[4] = pos;
        await writeAtCursor(enc(`4 0 obj\n<< /Length ${payloadBytes} >>\nstream\n`));
        // Advance past the payload via sparse write of the final byte.
        pos += payloadBytes - 1;
        await writeAtCursor(Buffer.from([0x20]));
        await writeAtCursor(enc('\nendstream\nendobj\n'));

        const xrefStart = pos;
        let xref = `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
        for (let i = 1; i < offsets.length; i += 1) {
            xref += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
        }
        xref += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefStart}\n%%EOF\n`;
        await writeAtCursor(enc(xref));
        return pos;
    } finally {
        await handle.close();
    }
}
