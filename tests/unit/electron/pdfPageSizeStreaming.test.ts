import { randomUUID } from 'node:crypto';
import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterAll, afterEach, describe, expect, it } from 'vitest';
import { markUnprovenNativeTermination } from '@contracts/nativeErrors';
import { shutdownDesktopEngine } from '@electron/engine';
import { createPdfPageSizeStore, readPdfPageSizeChunks } from '@electron/pdf/pdfPageSizes';
import {
    PDF_PAGE_SIZE_SIDECAR_FORMAT,
    PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES,
    PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
    PdfPageSizeStore,
    parsePdfPageSizeSidecarHeader,
    readPdfPageSizeSidecarChunks,
    readPdfPageSizeSourceIdentity,
    type IPdfPageSize,
    type IPdfPageSizeChunk,
} from '@evb/scan-cleanup/core/pdfPageSizes';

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

afterAll(async () => {
    await shutdownDesktopEngine();
});

function page(pageNumber: number) {
    return {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 612,
        heightPoints: 792,
        widthInches: 8.5,
        heightInches: 11,
        rotation: 0,
    };
}

async function createSamplePdf(dir: string, widths: readonly number[], name = 'sample.pdf') {
    const doc = await PDFDocument.create();
    for (const width of widths) {
        doc.addPage([width, 792]);
    }
    const pdfPath = join(dir, name);
    await writeFile(pdfPath, await doc.save({ useObjectStreams: false }));
    return pdfPath;
}

describe('page-size sidecar reader', () => {
    it('maps a pre-status sidecar header to unknown for compatibility', () => {
        const header = parsePdfPageSizeSidecarHeader({
            format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
            schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
            pageCount: 1,
            chunkBytes: 512,
        });
        expect(header.dominantImageAnalysis).toBe('unknown');
        expect(header.declaredPageCount).toBe(1);
        expect(header.reachablePageCount).toBe(1);
    });

    it('rejects a sidecar whose declared and reachable counts disagree', () => {
        expect(() =>
            parsePdfPageSizeSidecarHeader({
                format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
                schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
                pageCount: 2,
                declaredPageCount: 2,
                reachablePageCount: 1,
                chunkBytes: 512,
            }),
        ).toThrow('declared 2 pages and reached 1 pages');
    });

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

    it('reads a chunk that crosses the bounded stream window without building a document array', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-page-size-sidecar-'));
        const sidecarPath = join(tempDir, 'page-sizes.jsonl');
        const pages = Array.from({ length: 5_000 }, (_, index) => page(index + 1));
        const header = {
            format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
            schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
            pageCount: pages.length,
            chunkBytes: PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES,
            declaredPageCount: pages.length,
            reachablePageCount: pages.length,
            dominantImageAnalysis: 'performed',
        };
        const chunk = {
            chunkIndex: 0,
            firstPageNumber: 1,
            pages,
        };
        const lines = `${JSON.stringify(header)}\n${JSON.stringify(chunk)}\n`;
        expect(Buffer.byteLength(JSON.stringify(chunk), 'utf8')).toBeGreaterThan(512 * 1024);
        await writeFile(sidecarPath, lines);

        const chunks = [];
        for await (const value of readPdfPageSizeSidecarChunks(sidecarPath)) {
            chunks.push(value);
        }

        expect(chunks).toHaveLength(1);
        expect(chunks[0]?.pageCount).toBe(5_000);
        expect(chunks[0]?.declaredPageCount).toBe(5_000);
        expect(chunks[0]?.reachablePageCount).toBe(5_000);
        expect(chunks[0]?.firstPageNumber).toBe(1);
        expect(chunks[0]?.pages).toHaveLength(5_000);
        expect(chunks[0]?.pages[4_999]?.pageNumber).toBe(5_000);
        expect(chunks[0]?.dominantImageAnalysis).toBe('performed');
        expect(chunks[0]?.offset).toBe(Buffer.byteLength(`${JSON.stringify(header)}\n`, 'utf8'));
        expect(chunks[0]?.byteLength).toBe(Buffer.byteLength(`${JSON.stringify(chunk)}\n`, 'utf8'));
    });

    it('stops between sidecar chunks when the caller cancels', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-page-size-sidecar-'));
        const sidecarPath = join(tempDir, 'page-sizes.jsonl');
        const lines = [
            JSON.stringify({
                format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
                schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
                pageCount: 2,
                declaredPageCount: 2,
                reachablePageCount: 2,
                chunkBytes: 512,
                dominantImageAnalysis: 'unavailable',
            }),
            JSON.stringify({
                chunkIndex: 0,
                firstPageNumber: 1,
                pages: [page(1)],
            }),
            JSON.stringify({
                chunkIndex: 1,
                firstPageNumber: 2,
                pages: [page(2)],
            }),
            '',
        ].join('\n');
        await writeFile(sidecarPath, lines);

        const controller = new AbortController();
        const iterator = readPdfPageSizeSidecarChunks(sidecarPath, controller.signal);
        await expect(iterator.next()).resolves.toMatchObject({ done: false });
        controller.abort(new Error('test cancellation'));
        await expect(iterator.next()).rejects.toThrow('test cancellation');
        await iterator.return(undefined);
    });

    it('answers concurrent sparse reads from one source parse', async () => {
        const pageCount = 4_097;
        let readers = 0;
        const store = new PdfPageSizeStore(() => chunkedSource(pageCount, 1_024, () => (readers += 1)));

        const [first, last, range] = await Promise.all([store.getPage(1), store.getPage(pageCount), store.readRange(2_047, 2_050)]);

        expect(first.pageNumber).toBe(1);
        expect(last.pageNumber).toBe(pageCount);
        expect(range.map((value) => value.pageNumber)).toEqual([2_047, 2_048, 2_049]);
        expect(readers).toBe(1);
        await store.close();
    });
});

async function* chunkedSource(
    pageCount: number,
    pagesPerChunk: number,
    onOpen: () => void = () => undefined,
): AsyncGenerator<IPdfPageSizeChunk> {
    onOpen();
    for (let firstPageNumber = 1, chunkIndex = 0; firstPageNumber <= pageCount; firstPageNumber += pagesPerChunk, chunkIndex += 1) {
        await Promise.resolve();
        yield {
            pageCount,
            chunkIndex,
            firstPageNumber,
            offset: 0,
            byteLength: 0,
            pages: Array.from({ length: Math.min(pagesPerChunk, pageCount - firstPageNumber + 1) }, (_, index) =>
                page(firstPageNumber + index),
            ),
        };
    }
}

/** Writes a native-shaped sidecar whose page width encodes the source file's current bytes. */
async function writeSyntheticSidecar(inputPath: string, outputPath: string, pagesPerChunk = 3) {
    const source = await readFile(inputPath, 'utf8');
    const [pageCountText = '', widthText = ''] = source.split(' ');
    const pageCount = Number(pageCountText);
    const lines = [
        JSON.stringify({
            format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
            schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
            pageCount,
            chunkBytes: PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES,
        }),
    ];
    for (let firstPageNumber = 1, chunkIndex = 0; firstPageNumber <= pageCount; firstPageNumber += pagesPerChunk, chunkIndex += 1) {
        lines.push(
            JSON.stringify({
                chunkIndex,
                firstPageNumber,
                pages: Array.from({ length: Math.min(pagesPerChunk, pageCount - firstPageNumber + 1) }, (_, index) => ({
                    ...page(firstPageNumber + index),
                    widthPoints: Number(widthText),
                })),
            }),
        );
    }
    await writeFile(outputPath, `${lines.join('\n')}\n`);
}

describe('page-size store snapshot', () => {
    async function sidecarBackedStore(sourceText: string, calls: string[]) {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-page-size-store-'));
        const dir = tempDir;
        const sourcePath = join(dir, 'source.pdf');
        await writeFile(sourcePath, sourceText);
        const store = new PdfPageSizeStore(
            async function* () {
                const outputPath = join(dir, `page-sizes-${randomUUID()}.jsonl`);
                calls.push(outputPath);
                try {
                    await writeSyntheticSidecar(sourcePath, outputPath);
                    yield* readPdfPageSizeSidecarChunks(outputPath);
                } finally {
                    await rm(outputPath, { force: true }).catch(() => undefined);
                }
            },
            () => readPdfPageSizeSourceIdentity(sourcePath),
        );
        return { sourcePath, store, sidecarDir: dir };
    }

    it('reads a document in many range windows with one parse, matching one full read', async () => {
        const calls: string[] = [];
        const { store, sidecarDir } = await sidecarBackedStore('50 612', calls);
        const fullRead: IPdfPageSize[] = [];
        for await (const chunk of readPdfPageSizeSidecarChunks(await writeReferenceSidecar(sidecarDir, '50 612'))) {
            fullRead.push(...chunk.pages);
        }

        const windows: IPdfPageSize[] = [];
        for (let firstPageNumber = 1; firstPageNumber <= 50; firstPageNumber += 5) {
            windows.push(...(await store.readRange(firstPageNumber, Math.min(51, firstPageNumber + 5))));
        }
        const chunked: IPdfPageSize[] = [];
        await store.forEachChunk((chunk) => {
            chunked.push(...chunk.pages);
        });

        expect(fullRead).toHaveLength(50);
        expect(windows).toEqual(fullRead);
        expect(chunked).toEqual(fullRead);
        expect(await store.getPage(17)).toEqual(fullRead[16]);
        expect(store.pageCount).toBe(50);
        expect(calls).toHaveLength(1);
        await store.close();
        expect((await readdir(sidecarDir)).filter((name) => name.startsWith('page-sizes-'))).toEqual([]);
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

    it('parses the source again after the file changes and never serves the old geometry', async () => {
        const calls: string[] = [];
        const { sourcePath, store } = await sidecarBackedStore('4 612', calls);
        expect((await store.getPage(2)).widthPoints).toBe(612);
        expect((await store.readRange(1, 5)).map((value) => value.widthPoints)).toEqual([612, 612, 612, 612]);
        expect(calls).toHaveLength(1);

        await writeFile(sourcePath, '6 595.25');

        expect((await store.getPage(2)).widthPoints).toBe(595.25);
        expect((await store.readRange(1, 7)).map((value) => value.widthPoints)).toEqual([595.25, 595.25, 595.25, 595.25, 595.25, 595.25]);
        expect(store.pageCount).toBe(6);
        expect(calls).toHaveLength(2);
        await store.close();
    });

    it('shares one parse with forks until the last handle closes', async () => {
        const calls: string[] = [];
        const { store } = await sidecarBackedStore('8 612', calls);
        const fork = store.fork();
        await expect(fork.getPage(8)).resolves.toMatchObject({ pageNumber: 8 });
        await store.close();

        await expect(store.getPage(1)).rejects.toThrow('Page-size store is closed');
        await expect(fork.readRange(3, 5)).resolves.toHaveLength(2);
        expect(calls).toHaveLength(1);
        await fork.close();
        await expect(fork.getPage(1)).rejects.toThrow('Page-size store is closed');
    });

    it('lets a caller that joined a canceled parse retry with its own', async () => {
        let readers = 0;
        const store = new PdfPageSizeStore(async function* () {
            readers += 1;
            if (readers === 1) {
                await Promise.resolve();
                throw new Error('first caller canceled');
            }
            yield* chunkedSource(3, 2);
        });

        const [first, second] = await Promise.allSettled([store.getPage(1), store.getPage(3)]);

        expect(first).toMatchObject({ status: 'rejected', reason: new Error('first caller canceled') });
        expect(second).toMatchObject({ status: 'fulfilled', value: { pageNumber: 3 } });
        expect(readers).toBe(2);
        await store.close();
    });

    it('does not retry a parse whose native worker termination is unproven', async () => {
        let readers = 0;
        const unproven = markUnprovenNativeTermination(new Error('page-ops worker refused termination'), 'worker still running');
        const store = new PdfPageSizeStore(async function* () {
            readers += 1;
            if (readers === 1) {
                await Promise.resolve();
                throw unproven;
            }
            yield* chunkedSource(2, 2);
        });

        const results = await Promise.allSettled([store.getPage(1), store.getPage(2)]);

        expect(results).toEqual([
            { status: 'rejected', reason: unproven },
            { status: 'rejected', reason: unproven },
        ]);
        expect(readers).toBe(1);
        await store.close();
    });

    it('rejects a source whose chunks skip pages', async () => {
        const store = new PdfPageSizeStore(async function* () {
            await Promise.resolve();
            yield { pageCount: 3, chunkIndex: 0, firstPageNumber: 1, offset: 0, byteLength: 0, pages: [page(1), page(3)] };
        });

        await expect(store.getPage(1)).rejects.toThrow('Page-size source returned no geometry for page 2');
        await store.close();
    });

    it('rejects ranges past the last page', async () => {
        const store = new PdfPageSizeStore(() => chunkedSource(3, 2));

        await expect(store.readRange(2, 5)).rejects.toThrow(new RangeError('Page-size source has no geometry for page 4'));
        await expect(store.getPage(4)).rejects.toThrow(RangeError);
        await expect(store.readRange(1, 4)).resolves.toHaveLength(3);
        await store.close();
    });
});

async function writeReferenceSidecar(dir: string, sourceText: string) {
    const sourcePath = join(dir, 'reference-source.pdf');
    const outputPath = join(dir, 'reference.jsonl');
    await writeFile(sourcePath, sourceText);
    await writeSyntheticSidecar(sourcePath, outputPath);
    return outputPath;
}
