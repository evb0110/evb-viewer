import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {mkdtemp, readdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {createOcrPageSizeSource} from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import {pageOpsPort, type TPageOpsTestDouble} from '@tests/helpers/scanCleanupTestPorts';

let tempDir: string | null = null;

afterEach(async () => {
    if (tempDir) {
        await rm(tempDir, {
            recursive: true,
            force: true,
        });
        tempDir = null;
    }
});

function nativePageSizesCommand(pageSizes: unknown[]) {
    return vi.fn<TPageOpsTestDouble>(async (_wasmPath, request) => {
        if (request.kind !== 'pageSizes') {
            throw new Error(`unexpected PageOps request ${request.kind}`);
        }
        await writeFile(
            request.outputPath,
            `${JSON.stringify({
                format: 'evb-pdf-page-sizes',
                schemaVersion: 1,
                pageCount: pageSizes.length,
                chunkBytes: 512,
            })}\n${JSON.stringify({
                chunkIndex: 0,
                firstPageNumber: 1,
                pages: pageSizes,
            })}\n`,
        );
        return {written: true} as never;
    });
}

describe('OCR worker native page-size probe', () => {
    it('fails without deleting geometry a surviving native reader still owns', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-page-size-probe-'));
        const error = markUnprovenNativeTermination(new Error('native reader alive'), 'stop unproven');
        const source = createOcrPageSizeSource({
            pdfPageOpsBinary: '/native/evb-pdf-page-ops',
            tempDir,
            runPageOps: pageOpsPort(async (_wasmPath, request) => {
                if (request.kind === 'pageSizes') {
                    await writeFile(request.outputPath, 'native partial geometry');
                }
                throw error;
            }),
        });
        await expect(source.read(join(tempDir, 'source.pdf'), [1])).rejects.toBe(error);
        await source.close();
        expect(await readdir(tempDir)).toHaveLength(1);
    });

    it('reads every request batch of a job from one metadata-only native sidecar', async () => {
        const probeTempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-page-size-probe-'));
        tempDir = probeTempDir;
        const sourcePdfPath = join(probeTempDir, 'huge.pdf');
        const runPageOps = nativePageSizesCommand(
            Array.from({length: 6}, (_, index) => ({
                pageNumber: index + 1,
                widthInches: 8.5 + index,
                heightInches: 11,
            })),
        );
        const source = createOcrPageSizeSource({
            pdfPageOpsBinary: '/native/evb-pdf-page-ops',
            tempDir: probeTempDir,
            runPageOps: pageOpsPort(runPageOps),
        });

        const firstBatch = await source.read(sourcePdfPath, [2, 1]);
        const secondBatch = await source.read(sourcePdfPath, [5, 9]);

        expect(firstBatch).toEqual({
            status: 'available',
            pageSizes: new Map([
                [
                    1,
                    {
                        width: 8.5,
                        height: 11,
                    },
                ],
                [
                    2,
                    {
                        width: 9.5,
                        height: 11,
                    },
                ],
            ]),
        });
        expect(secondBatch).toEqual({
            status: 'available',
            pageSizes: new Map([
                [
                    5,
                    {
                        width: 12.5,
                        height: 11,
                    },
                ],
            ]),
        });
        expect(runPageOps).toHaveBeenCalledOnce();
        expect(runPageOps.mock.calls[0]?.[0]).toBe('/native/evb-pdf-page-ops');
        expect(runPageOps.mock.calls[0]?.[1]).toEqual({
            kind: 'pageSizes',
            inputPath: sourcePdfPath,
            outputPath: expect.any(String),
            metadataOnly: true,
        });

        await source.close();
        expect(await readdir(probeTempDir)).toEqual([]);
    });

    it('probes a new source path, such as the Poppler fallback copy, once more', async () => {
        const probeTempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-page-size-probe-'));
        tempDir = probeTempDir;
        const runPageOps = nativePageSizesCommand([
            {
                pageNumber: 1,
                widthInches: 8.5,
                heightInches: 11,
            },
        ]);
        const source = createOcrPageSizeSource({
            pdfPageOpsBinary: '/native/evb-pdf-page-ops',
            tempDir: probeTempDir,
            runPageOps: pageOpsPort(runPageOps),
        });

        await source.read(join(probeTempDir, 'source.pdf'), [1]);
        await source.read(join(probeTempDir, 'normalized.pdf'), [1]);
        await source.read(join(probeTempDir, 'normalized.pdf'), [1]);

        expect(runPageOps.mock.calls.map((call) => (call[1] as {inputPath: string}).inputPath)).toEqual([
            join(probeTempDir, 'source.pdf'),
            join(probeTempDir, 'normalized.pdf'),
        ]);
        await source.close();
        expect(await readdir(probeTempDir)).toEqual([]);
    });

    it('returns a typed degraded result when native page-size tooling is unavailable', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-page-size-probe-'));
        const sourcePdfPath = join(tempDir, 'two-gigabyte.pdf');
        const runPageOps = vi.fn<TPageOpsTestDouble>();

        const result = await createOcrPageSizeSource({
            tempDir,
            runPageOps: pageOpsPort(runPageOps),
        }).read(sourcePdfPath, [1]);

        expect(result.status).toBe('degraded');
        if (result.status !== 'degraded') {
            throw new Error('expected degraded native page-size result');
        }
        expect(result.reason).toBe('native-tool-unavailable');
        expect(result.message).not.toContain('larger than');
        expect(result.pageSizes).toEqual(new Map());
        expect(runPageOps).not.toHaveBeenCalled();
    });

    it('keeps OCR running with conservative defaults when native inspection fails', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-page-size-probe-'));
        const runPageOps = vi.fn<TPageOpsTestDouble>(async () => {
            throw new Error('page-size helper unavailable');
        });

        const result = await createOcrPageSizeSource({
            pdfPageOpsBinary: '/native/evb-pdf-page-ops',
            tempDir,
            runPageOps: pageOpsPort(runPageOps),
        }).read(join(tempDir, 'huge.pdf'), [1]);

        expect(result).toMatchObject({
            status: 'degraded',
            reason: 'native-tool-failed',
            pageSizes: new Map(),
        });
        if (result.status !== 'degraded') {
            throw new Error('expected degraded native page-size result');
        }
        expect(result.message).toContain('page-size helper unavailable');
    });
});
