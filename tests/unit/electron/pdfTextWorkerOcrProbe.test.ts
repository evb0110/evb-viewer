import {EventEmitter} from 'node:events';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {Worker} from 'node:worker_threads';
import {afterEach, describe, expect, it} from 'vitest';
import {
    extractPdfjsAppendedPageTextBoxes as extractPdfjsAppendedPageTextBoxesHosted,
    probePdfjsOcrPageBatches,
    setPdfTextLaneFactoryForTests,
    streamPdfjsPageTexts,
} from '@electron/features/search/pdfPageTexts';
import {
    extractPdfjsAppendedPageTextBoxes,
    extractPdfjsPageTexts,
    probePdfjsOcrPageBatchInWorker,
    type TExtractPdfjsPageTextPurpose,
} from '@electron/features/search/pdfjsPageTexts';
import {createPdfTextBatchWriter} from '@electron/features/search/pdfTextWorkerProtocol';
import {getBundledPdfjsSnapshot} from '@electron/pdf/pdfjsAssets';
import type {IDesktopEngineLane, IDesktopEngineLaneReadyInfo} from '@electron/utils/desktopEngineHostClient';

function buildSyntheticPdf({
    pagesExtra = '',
    pageExtra = '',
    content = '',
    resourcesExtra = '',
    extraObjects = [],
}: {
    pagesExtra?: string;
    pageExtra?: string;
    content?: string;
    resourcesExtra?: string;
    extraObjects?: string[];
}) {
    const objects = [
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        `2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 ${pagesExtra} >>\nendobj\n`,
        `3 0 obj\n<< /Type /Page /Parent 2 0 R ${pageExtra} /Resources << /Font << /F1 5 0 R >> ${resourcesExtra} >> /Contents 4 0 R >>\nendobj\n`,
        `4 0 obj\n<< /Length ${content.length} >>\nstream\n${content}\nendstream\nendobj\n`,
        '5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n',
        ...extraObjects,
    ];
    let pdf = '%PDF-1.5\n';
    const offsets = [0];
    for (const obj of objects) {
        offsets.push(pdf.length);
        pdf += obj;
    }
    const xrefOffset = pdf.length;
    pdf += `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
    for (let index = 1; index < offsets.length; index += 1) {
        pdf += `${String(offsets[index]).padStart(10, '0')} 00000 n \n`;
    }
    pdf += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return Buffer.from(pdf, 'latin1');
}

function createNodeWorkerLaneAdapter(workerPath: string, workerData: Record<string, unknown>): IDesktopEngineLane {
    const emitter = new EventEmitter();
    const readyDeferred = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
    const exitDeferred = Promise.withResolvers<number>();
    void readyDeferred.promise.catch(() => undefined);
    let exited = false;
    let failure: Error | undefined;
    const worker = new Worker(workerPath, {workerData});
    worker.once('online', () => readyDeferred.resolve({}));
    worker.on('message', (payload: unknown) => emitter.emit('message', payload, {}));
    worker.on('error', (error: Error) => {
        failure ??= error;
        readyDeferred.reject(error);
        if (emitter.listenerCount('error') > 0) {
            emitter.emit('error', error);
        }
    });
    worker.once('exit', (code: number) => {
        exited = true;
        exitDeferred.resolve(code);
        emitter.emit('exit', code);
    });
    const lane: IDesktopEngineLane = Object.assign(emitter, {
        id: 1,
        family: 'search' as const,
        kind: 'pdf-text' as const,
        ready: readyDeferred.promise,
        get failure() {
            return failure;
        },
        get exited() {
            return exited;
        },
        exitProof: exitDeferred.promise,
        postMessage(message: unknown) {
            worker.postMessage(message);
        },
        cancel() {
            // One-shot worker uses terminate on cancel/timeout.
        },
        terminate() {
            return worker.terminate().then(() => exitDeferred.promise);
        },
    });
    return lane;
}

let tempDir: string | null = null;

async function ensureTempDir() {
    tempDir ??= await mkdtemp(join(tmpdir(), 'evb-pdf-text-worker-ocr-'));
    return tempDir;
}

afterEach(async () => {
    setPdfTextLaneFactoryForTests(null);
    if (tempDir) {
        await rm(tempDir, {recursive: true, force: true});
        tempDir = null;
    }
});

describe('pdf-text worker OCR probe (S3 + S5)', () => {
    it('terminates a CPU-bound worker when the per-batch deadline expires and fails closed only for that batch', async () => {
        const dir = await ensureTempDir();
        const workerPath = join(dir, 'spin-timeout-worker.mjs');
        await writeFile(
            workerPath,
            `import {lstatSync, writeFileSync} from 'node:fs';
import {parentPort, workerData} from 'node:worker_threads';
if (workerData.firstPage === 1) {
    for (;;) {
        // Hang batch 1 so parent deadline must terminate the worker.
    }
}
const payload = Buffer.from(JSON.stringify({
    kind: 'entry',
    pageNumber: workerData.firstPage,
    result: {status: 'available', text: 'batch two ok'},
}), 'utf8');
const frame = Buffer.allocUnsafe(4 + payload.byteLength);
frame.writeUInt32LE(payload.byteLength, 0);
payload.copy(frame, 4);
writeFileSync(workerData.outputPath, frame);
const st = lstatSync(workerData.outputPath, {bigint: true});
parentPort.postMessage({
    type: 'result',
    ok: true,
    data: {
        resultPath: workerData.outputPath,
        resultBytes: frame.byteLength,
        resultIdentity: {
            dev: st.dev.toString(),
            ino: st.ino.toString(),
            size: st.size.toString(),
            mtimeNs: st.mtimeNs.toString(),
        },
        entryCount: 1,
        warningCount: 0,
    },
});
`,
        );

        setPdfTextLaneFactoryForTests((start) => createNodeWorkerLaneAdapter(workerPath, start.workerData ?? {}));

        const warnings: string[] = [];
        const results = await probePdfjsOcrPageBatches({
            pdfPath: '/fake/doc.pdf',
            batches: [
                {firstPage: 1, lastPage: 2},
                {firstPage: 3, lastPage: 3},
            ],
            timeoutMs: 120,
            maxOutputBytes: 64 * 1024 * 1024,
            signal: new AbortController().signal,
            onWarning: (message) => warnings.push(message),
        });

        expect(results.get(1)).toMatchObject({status: 'unavailable', reason: 'extraction-failed'});
        expect(results.get(2)).toMatchObject({status: 'unavailable', reason: 'extraction-failed'});
        expect(results.get(3)).toEqual({status: 'available', text: 'batch two ok'});
        expect(warnings.some((warning) => warning.includes('pages 1-2') && warning.includes('timed out'))).toBe(true);
    });

    it('runs probePdfjsOcrPageBatchInWorker with stopAtErrors: true so damaged /Fm Do fails closed while S1 and S2 succeed', async () => {
        const dir = await ensureTempDir();

        const damagedPath = join(dir, 'damaged-form.pdf');
        await writeFile(
            damagedPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800]',
                resourcesExtra: '/XObject << /Fm 6 0 R >>',
                content: '/Fm Do',
                extraObjects: ['6 0 obj\n<< /Type /XObject /Subtype /Form >>\nendobj\n'],
            }),
        );
        const damaged = await probePdfjsOcrPageBatchInWorker({
            pdfPath: damagedPath,
            pdfjsAssetRoot: getBundledPdfjsSnapshot().assetRoot,
            firstPage: 1,
            lastPage: 1,
            maxOutputBytes: 64 * 1024 * 1024,
        });
        expect(damaged.entries).toEqual([[1, expect.objectContaining({status: 'unavailable', reason: 'extraction-failed'})]]);
        expect(damaged.warnings).toHaveLength(1);

        const apStream = 'BT /F1 12 Tf 10 15 Td (Author note) Tj ET';
        const stampPath = join(dir, 'stamp.pdf');
        await writeFile(
            stampPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800] /Annots [6 0 R]',
                content: '',
                extraObjects: [
                    '6 0 obj\n<< /Type /Annot /Subtype /Stamp /F 4 /Rect [50 700 250 740] /AP << /N 7 0 R >> >>\nendobj\n',
                    `7 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${apStream.length} >>\nstream\n${apStream}\nendstream\nendobj\n`,
                ],
            }),
        );
        const stamp = await probePdfjsOcrPageBatchInWorker({
            pdfPath: stampPath,
            pdfjsAssetRoot: getBundledPdfjsSnapshot().assetRoot,
            firstPage: 1,
            lastPage: 1,
            maxOutputBytes: 64 * 1024 * 1024,
        });
        expect(stamp.entries).toEqual([[1, {status: 'available', text: 'Author note'}]]);
        expect(stamp.warnings).toEqual([]);
    });

    it('extracts catalog vs visible-search projections, sparse page lists, and enforces single-page maxPageBytes via shared readPdfjsPageText', async () => {
        const dir = await ensureTempDir();
        const croppedPath = join(dir, 'cropped-actualtext.pdf');
        await writeFile(
            croppedPath,
            buildSyntheticPdf({
                pagesExtra: '/MediaBox [0 0 600 800] /CropBox [100 100 500 700]',
                content: [
                    'BT /F1 12 Tf 15 760 Td (CROPPED_OUTSIDE) Tj ET',
                    'BT /F1 12 Tf 150 400 Td /Span << /ActualText (LOGICAL_SPAN) >> BDC (RAW_SPAN) Tj EMC ET',
                ].join('\n'),
            }),
        );

        const catalogPages: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
        await extractPdfjsPageTexts(croppedPath, {}, (page) => catalogPages.push(page), undefined, {purpose: 'catalog'});
        expect(catalogPages).toHaveLength(1);
        expect(catalogPages[0]!.text).toContain('CROPPED_OUTSIDE');
        expect(catalogPages[0]!.text).toContain('LOGICAL_SPAN');
        expect(catalogPages[0]!.text).not.toContain('RAW_SPAN');

        const visiblePages: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
        await extractPdfjsPageTexts(croppedPath, {}, (page) => visiblePages.push(page), undefined, {purpose: 'visible-search'});
        expect(visiblePages).toHaveLength(1);
        expect(visiblePages[0]!.text).not.toContain('CROPPED_OUTSIDE');
        expect(visiblePages[0]!.text).toContain('RAW_SPAN');

        // Single-page byte cap stops extraction and emits an overBudget marker instead of posting unbounded text.
        const cappedPages: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
        await extractPdfjsPageTexts(croppedPath, {}, (page) => cappedPages.push(page), undefined, {
            purpose: 'visible-search',
            maxPageBytes: 4,
        });
        expect(cappedPages).toEqual([{pageNumber: 1, text: '', overBudget: true}]);

        // Sparse pageNumbers request reads only the named pages.
        const sparsePages: Array<{pageNumber: number; text: string}> = [];
        await extractPdfjsPageTexts(croppedPath, {firstPage: 1, lastPage: 1}, (page) => sparsePages.push(page), undefined, {
            purpose: 'catalog',
            pageNumbers: [1, 99],
        });
        expect(sparsePages.map((p) => p.pageNumber)).toEqual([1]);
    });

    it('S2: resumes across worker batch transport caps without marking valid pages overBudget', async () => {
        const foreignRtlPath = resolve('tests/fixtures/browser/search/foreign-rtl.pdf');

        // Batch 1 emits page 1 (~60 bytes <= 100 byte batch cap) and stops cleanly before page 2 (~41 bytes).
        const batch1Pages: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
        const batch1 = await extractPdfjsPageTexts(foreignRtlPath, {}, (page) => batch1Pages.push(page), undefined, {
            purpose: 'catalog',
            maxPageBytes: 8 * 1024,
            maxBatchBytes: 100,
        });
        expect(batch1).toEqual({
            batchLimitReached: true,
            nextPage: 2,
        });
        expect(batch1Pages).toEqual([
            {
                pageNumber: 1,
                text: 'السلام عليكم\nاللغة\nالعربية\nجميلة',
            },
        ]);

        // Batch 2 resumes at page 2 cleanly with no overBudget flag.
        const batch2Pages: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
        const batch2 = await extractPdfjsPageTexts(
            foreignRtlPath,
            {firstPage: batch1.nextPage!},
            (page) => batch2Pages.push(page),
            undefined,
            {
                purpose: 'catalog',
                maxPageBytes: 8 * 1024,
                maxBatchBytes: 100,
            },
        );
        expect(batch2).toEqual({batchLimitReached: false});
        expect(batch2Pages).toEqual([
            {
                pageNumber: 2,
                text: 'הַקְדְשָה\nוְהַטְהֶרֶה',
            },
        ]);

        // Inject a hosted pdf-text lane executing extractPdfjsPageTexts into the main-owned batch file.
        setPdfTextLaneFactoryForTests((start, options) => {
            const emitter = new EventEmitter();
            const exitDeferred = Promise.withResolvers<number>();
            let exited = false;
            const wd = start.workerData as {
                pdfPath: string;
                pdfjsAssetRoot: string;
                outputPath: string;
                maxResultBytes: number;
                firstPage?: number;
                lastPage?: number;
                pageNumbers?: number[];
                purpose: TExtractPdfjsPageTextPurpose;
                maxPageBytes?: number;
                maxBatchBytes?: number;
            };
            const lane: IDesktopEngineLane = Object.assign(emitter, {
                id: 1,
                family: 'search' as const,
                kind: 'pdf-text' as const,
                ready: Promise.resolve({}),
                failure: undefined,
                get exited() {
                    return exited;
                },
                exitProof: exitDeferred.promise,
                postMessage() {},
                cancel() {},
                terminate() {
                    if (!exited) {
                        exited = true;
                        exitDeferred.resolve(0);
                        emitter.emit('exit', 0);
                    }
                    return exitDeferred.promise;
                },
            });
            queueMicrotask(() => {
                void (async () => {
                    const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                    try {
                        const result = await extractPdfjsPageTexts(
                            wd.pdfPath,
                            {
                                ...(wd.firstPage === undefined ? {} : {firstPage: wd.firstPage}),
                                ...(wd.lastPage === undefined ? {} : {lastPage: wd.lastPage}),
                            },
                            (page) => {
                                writer.writeRecord(page);
                                emitter.emit('message', {type: 'progress', pageNumber: page.pageNumber}, {});
                            },
                            options?.signal,
                            {
                                purpose: wd.purpose,
                                ...(wd.pageNumbers === undefined ? {} : {pageNumbers: wd.pageNumbers}),
                                ...(wd.maxPageBytes === undefined ? {} : {maxPageBytes: wd.maxPageBytes}),
                                ...(wd.maxBatchBytes === undefined ? {} : {maxBatchBytes: wd.maxBatchBytes}),
                                pdfjsAssetRoot: wd.pdfjsAssetRoot,
                            },
                        );
                        const witness = writer.closeAndWitness();
                        emitter.emit(
                            'message',
                            {
                                type: 'result',
                                ok: true,
                                data: {
                                    resultPath: witness.resultPath,
                                    resultBytes: witness.resultBytes,
                                    resultIdentity: witness.resultIdentity,
                                    recordCount: witness.recordCount,
                                    batchLimitReached: result.batchLimitReached,
                                    ...(result.nextPage === undefined ? {} : {nextPage: result.nextPage}),
                                },
                            },
                            {},
                        );
                    } catch (error) {
                        writer.abortAndCleanup();
                        emitter.emit('error', error instanceof Error ? error : new Error(String(error)));
                    }
                })();
            });
            return lane;
        });

        // End-to-end streamPdfjsPageTexts automatically resumes across batches with zero overBudget markers,
        // including when maxBatchBytes (50) is smaller than a single valid page (60 bytes <= maxPageBytes).
        for (const maxBatchBytes of [100, 50] as const) {
            const streamedPages: Array<{pageNumber: number; text: string; overBudget?: true}> = [];
            for await (const page of streamPdfjsPageTexts(foreignRtlPath, {firstPage: 1, lastPage: 2}, undefined, {
                purpose: 'catalog',
                maxPageBytes: 8 * 1024,
                maxBatchBytes,
            })) {
                streamedPages.push(page);
            }
            expect(streamedPages, `maxBatchBytes=${maxBatchBytes}`).toEqual([
                {
                    pageNumber: 1,
                    text: 'السلام عليكم\nاللغة\nالعربية\nجميلة',
                },
                {
                    pageNumber: 2,
                    text: 'הַקְדְשָה\nוְהַטְהֶרֶה',
                },
            ]);
        }
    });

    it('extractPdfjsAppendedPageTextBoxes resumes across byte-capped batches and skips only an oversized single page', async () => {
        const foreignRtlPath = resolve('tests/fixtures/browser/search/foreign-rtl.pdf');
        const expected = await extractPdfjsAppendedPageTextBoxes({
            pdfPath: foreignRtlPath,
            pdfjsAssetRoot: getBundledPdfjsSnapshot().assetRoot,
            increment: new Uint8Array(0),
            pageNumbers: [1, 2],
        });
        const page1Size = 4 + Buffer.byteLength(JSON.stringify({pageNumber: 1, boxes: expected.get(1)}), 'utf8');
        const page2Size = 4 + Buffer.byteLength(JSON.stringify({pageNumber: 2, boxes: expected.get(2)}), 'utf8');
        expect(page1Size).toBeGreaterThan(20);
        expect(page2Size).toBeGreaterThan(20);

        const batchCalls: number[][] = [];
        setPdfTextLaneFactoryForTests((start) => {
            const emitter = new EventEmitter();
            const exitDeferred = Promise.withResolvers<number>();
            let exited = false;
            const wd = start.workerData as {
                pdfPath: string;
                pdfjsAssetRoot: string;
                outputPath: string;
                maxResultBytes: number;
                pageNumbers: number[];
            };
            batchCalls.push([...wd.pageNumbers]);
            const lane: IDesktopEngineLane = Object.assign(emitter, {
                id: 1,
                family: 'search' as const,
                kind: 'pdf-text' as const,
                ready: Promise.resolve({}),
                failure: undefined,
                get exited() {
                    return exited;
                },
                exitProof: exitDeferred.promise,
                postMessage() {},
                cancel() {},
                terminate() {
                    if (!exited) {
                        exited = true;
                        exitDeferred.resolve(0);
                        emitter.emit('exit', 0);
                    }
                    return exitDeferred.promise;
                },
            });
            queueMicrotask(() => {
                void (async () => {
                    const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                    let nextPage: number | undefined;
                    try {
                        await extractPdfjsAppendedPageTextBoxes({
                            pdfPath: wd.pdfPath,
                            pdfjsAssetRoot: wd.pdfjsAssetRoot,
                            increment: new Uint8Array(0),
                            pageNumbers: wd.pageNumbers,
                            onPage(pageNumber, boxes) {
                                if (writer.tryWriteRecord({pageNumber, boxes})) {
                                    return true;
                                }
                                if (writer.getBytesWritten() > 0) {
                                    nextPage = pageNumber;
                                    return false;
                                }
                                return true;
                            },
                        });
                        const witness = writer.closeAndWitness();
                        emitter.emit(
                            'message',
                            {
                                type: 'result',
                                ok: true,
                                data: {
                                    resultPath: witness.resultPath,
                                    resultBytes: witness.resultBytes,
                                    resultIdentity: witness.resultIdentity,
                                    pageCount: witness.recordCount,
                                    ...(nextPage === undefined ? {} : {nextPage}),
                                },
                            },
                            {},
                        );
                    } catch (error) {
                        writer.abortAndCleanup();
                        emitter.emit('error', error instanceof Error ? error : new Error(String(error)));
                    }
                })();
            });
            return lane;
        });

        // Cap fits either page individually, but not both together -> resumes from page 2.
        const resumed = await extractPdfjsAppendedPageTextBoxesHosted({
            pdfPath: foreignRtlPath,
            increment: new Uint8Array(0),
            pageNumbers: [1, 2],
            maxResultBytes: Math.max(page1Size, page2Size),
        });
        expect(batchCalls).toEqual([[1, 2], [2]]);
        expect(resumed).toEqual(expected);

        // Cap smaller than the larger page skips only that page when the other still fits.
        if (page1Size !== page2Size) {
            const smallerPage = page1Size < page2Size ? 1 : 2;
            const largerPage = smallerPage === 1 ? 2 : 1;
            const partial = await extractPdfjsAppendedPageTextBoxesHosted({
                pdfPath: foreignRtlPath,
                increment: new Uint8Array(0),
                pageNumbers: [1, 2],
                maxResultBytes: Math.min(page1Size, page2Size),
            });
            expect(partial.get(smallerPage)).toEqual(expected.get(smallerPage));
            expect(partial.has(largerPage)).toBe(false);
        }
    });
});
