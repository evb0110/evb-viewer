import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
    PDF_PAGE_SIZE_SIDECAR_FORMAT,
    PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES,
    PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
    PdfPageSizeStore,
    parsePdfPageSizeSidecarHeader,
    readPdfPageSizeChunks,
    readPdfPageSizeSidecarChunks,
} from '@evb/scan-cleanup/core/pdfPageSizes';
import { pageOpsPort, type TPageOpsTestDouble } from '@tests/helpers/scanCleanupTestPorts';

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

    it('uses collision-proof native sidecar names for concurrent reads', async () => {
        const nativeTempDir = await mkdtemp(join(tmpdir(), 'evb-page-size-native-'));
        tempDir = nativeTempDir;
        const outputPaths: string[] = [];
        const release = Promise.withResolvers<undefined>();
        let commandCalls = 0;
        const runPageOps: TPageOpsTestDouble = async (_wasmPath, request) => {
            if (request.kind !== 'pageSizes') {
                throw new Error(`unexpected PageOps request ${request.kind}`);
            }
            const outputPath = request.outputPath;
            outputPaths.push(outputPath);
            commandCalls += 1;
            if (commandCalls === 2) {
                release.resolve(undefined);
            }
            await release.promise;
            await writeFile(
                outputPath,
                `${JSON.stringify({
                    format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
                    schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
                    pageCount: 1,
                    chunkBytes: 512,
                })}\n${JSON.stringify({
                    chunkIndex: 0,
                    firstPageNumber: 1,
                    pages: [page(1)],
                })}\n`,
            );
            return { written: true } as never;
        };
        const read = async () => {
            const chunks = [];
            for await (const chunk of readPdfPageSizeChunks('/tmp/source.pdf', {
                pdfPageOpsBinary: '/tmp/evb-pdf-page-ops',
                tempDir: nativeTempDir,
                log: () => undefined,
                runPageOps: pageOpsPort(runPageOps),
            })) {
                chunks.push(chunk);
            }
            return chunks;
        };

        const [first, second] = await Promise.all([read(), read()]);

        expect(outputPaths).toHaveLength(2);
        expect(new Set(outputPaths).size).toBe(2);
        expect(first.flatMap((chunk) => chunk.pages).map((value) => value.pageNumber)).toEqual([1]);
        expect(second.flatMap((chunk) => chunk.pages).map((value) => value.pageNumber)).toEqual([1]);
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

    it('keeps concurrent sparse windows independent', async () => {
        const pageCount = 4_097;
        let secondChunkReaders = 0;
        let releaseSecondChunk: () => void = () => undefined;
        let signalSecondChunkReaders: () => void = () => undefined;
        const secondChunkBarrier = new Promise<void>((resolve) => {
            releaseSecondChunk = resolve;
        });
        const bothReadersReachedSecondChunk = new Promise<void>((resolve) => {
            signalSecondChunkReaders = resolve;
        });
        const store = new PdfPageSizeStore(async function* () {
            for (let firstPageNumber = 1, chunkIndex = 0; firstPageNumber <= pageCount; firstPageNumber += 1_024, chunkIndex += 1) {
                if (chunkIndex === 1) {
                    secondChunkReaders += 1;
                    if (secondChunkReaders === 2) {
                        signalSecondChunkReaders();
                    }
                    await secondChunkBarrier;
                }
                yield {
                    pageCount,
                    chunkIndex,
                    firstPageNumber,
                    offset: 0,
                    byteLength: 0,
                    pages: Array.from({ length: Math.min(1_024, pageCount - firstPageNumber + 1) }, (_, index) =>
                        page(firstPageNumber + index),
                    ),
                };
            }
        });

        const firstPage = store.getPage(1);
        const lastPage = store.getPage(pageCount);
        const rangePages = store.readRange(2_047, 2_050);
        await bothReadersReachedSecondChunk;
        releaseSecondChunk();
        const [first, last, range] = await Promise.all([firstPage, lastPage, rangePages]);

        expect(first.pageNumber).toBe(1);
        expect(last.pageNumber).toBe(pageCount);
        expect(range.map((value) => value.pageNumber)).toEqual([2_047, 2_048, 2_049]);
        await store.close();
    });
});
