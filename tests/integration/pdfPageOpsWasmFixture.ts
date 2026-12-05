import {writeFile} from 'node:fs/promises';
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
