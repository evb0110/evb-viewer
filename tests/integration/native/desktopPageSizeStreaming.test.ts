import { mkdtemp, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterAll, afterEach, describe, expect, it } from 'vitest';
import { shutdownDesktopEngine } from '@electron/engine';
import { createPdfPageSizeStore, readPdfPageSizeChunks } from '@electron/pdf/pdfPageSizes';
import type { IPdfPageSizeChunk } from '@evb/scan-cleanup/core/pdfPageSizes';

let tempDir: string | null = null;

afterEach(async () => {
    if (tempDir !== null) {
        await rm(tempDir, {
            recursive: true,
            force: true,
        });
        tempDir = null;
    }
});

afterAll(shutdownDesktopEngine);

async function createSamplePdf(dir: string, widths: readonly number[], name = 'sample.pdf') {
    const doc = await PDFDocument.create();
    for (const width of widths) {
        doc.addPage([width, 792]);
    }
    const pdfPath = join(dir, name);
    await writeFile(pdfPath, await doc.save({ useObjectStreams: false }));
    return pdfPath;
}

describe('desktop PDF page size streaming', () => {
    it('streams concurrent native sidecar reads cleanly via evb-engine and removes temp sidecars', async () => {
        const nativeTempDir = await mkdtemp(join(tmpdir(), 'evb-page-size-native-'));
        tempDir = nativeTempDir;
        const pdfPath = await createSamplePdf(nativeTempDir, [612, 595]);

        const read = async () => {
            const chunks: IPdfPageSizeChunk[] = [];
            for await (const chunk of readPdfPageSizeChunks(pdfPath, { tempDir: nativeTempDir })) {
                chunks.push(chunk);
            }
            return chunks;
        };

        const [first, second] = await Promise.all([read(), read()]);

        expect(first.flatMap((chunk) => chunk.pages).map((value) => [value.pageNumber, value.widthPoints])).toEqual([
            [1, 612],
            [2, 595],
        ]);
        expect(second.flatMap((chunk) => chunk.pages).map((value) => [value.pageNumber, value.widthPoints])).toEqual([
            [1, 612],
            [2, 595],
        ]);
        expect((await readdir(nativeTempDir)).filter((name) => name.startsWith('page-sizes-'))).toEqual([]);
    });

    it('reads real PDF geometry through createPdfPageSizeStore and reparses when the PDF changes', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-page-size-engine-store-'));
        const pdfPath = await createSamplePdf(tempDir, [612, 612, 612]);
        const store = createPdfPageSizeStore(pdfPath, { tempDir });

        expect((await store.getPage(2)).widthPoints).toBe(612);
        expect(store.pageCount).toBe(3);

        await createSamplePdf(tempDir, [595, 595, 595, 595], 'sample.pdf');
        expect((await store.getPage(4)).widthPoints).toBe(595);
        expect(store.pageCount).toBe(4);
        await store.close();
    });
});
