import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {afterEach, describe, expect, it} from 'vitest';
import {probePdfjsOcrPageBatches, streamPdfjsPageTexts} from '@electron/features/search/pdfPageTexts';
import {extractPdfjsPageTexts, probePdfjsOcrPageBatchInWorker} from '@electron/features/search/pdfjsPageTexts';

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

let tempDir: string | null = null;

async function ensureTempDir() {
    tempDir ??= await mkdtemp(join(tmpdir(), 'evb-pdf-text-worker-ocr-'));
    return tempDir;
}

afterEach(async () => {
    if (tempDir) {
        await rm(tempDir, {recursive: true, force: true});
        tempDir = null;
    }
});

describe('pdf-text worker OCR probe (S3 + S5)', () => {
    it('executes probe-ocr-batch off the main thread without blocking parent event-loop timers', async () => {
        const dir = await ensureTempDir();
        const workerPath = join(dir, 'busy-probe-worker.mjs');
        await writeFile(
            workerPath,
            `import {isMainThread, parentPort, threadId, workerData} from 'node:worker_threads';
// Burn CPU synchronously for ~120ms to prove the parent event loop stays responsive.
const start = performance.now();
while (performance.now() - start < 120) {
    // busy work in worker thread
}
const entries = [];
for (let p = workerData.firstPage; p <= workerData.lastPage; p += 1) {
    entries.push([p, {status: 'available', text: \`worker:\${threadId}:main=\${isMainThread}:op=\${workerData.op}:p=\${p}\`}]);
}
parentPort.postMessage({type: 'result', ok: true, data: {entries, warnings: []}});
`,
        );

        let ticks = 0;
        const interval = setInterval(() => {
            ticks += 1;
        }, 15);
        try {
            const results = await probePdfjsOcrPageBatches({
                pdfPath: '/fake/doc.pdf',
                batches: [{firstPage: 1, lastPage: 2}],
                timeoutMs: 10_000,
                maxOutputBytes: 64 * 1024 * 1024,
                signal: new AbortController().signal,
                onWarning: () => undefined,
                workerPath,
            });
            expect(ticks).toBeGreaterThanOrEqual(2);
            const page1 = results.get(1);
            expect(page1?.status).toBe('available');
            if (page1?.status === 'available') {
                expect(page1.text).toMatch(/^worker:[1-9]\d*:main=false:op=probe-ocr-batch:p=1$/u);
            }
        } finally {
            clearInterval(interval);
        }
    });

    it('terminates a CPU-bound worker immediately on parent cancellation', async () => {
        const dir = await ensureTempDir();
        const workerPath = join(dir, 'spin-cancel-worker.mjs');
        await writeFile(
            workerPath,
            `for (;;) {
    // Uncooperative CPU spin that only worker.terminate() can stop.
}
`,
        );

        const controller = new AbortController();
        const startedAt = performance.now();
        const timer = setTimeout(() => {
            controller.abort(new DOMException('canceled by parent', 'AbortError'));
        }, 80);

        try {
            await expect(
                probePdfjsOcrPageBatches({
                    pdfPath: '/fake/doc.pdf',
                    batches: [{firstPage: 1, lastPage: 1}],
                    timeoutMs: 30_000,
                    maxOutputBytes: 64 * 1024 * 1024,
                    signal: controller.signal,
                    onWarning: () => undefined,
                    workerPath,
                }),
            ).rejects.toMatchObject({name: 'AbortError'});
            expect(performance.now() - startedAt).toBeLessThan(5_000);
        } finally {
            clearTimeout(timer);
        }
    });

    it('terminates a CPU-bound worker when the per-batch deadline expires and fails closed only for that batch', async () => {
        const dir = await ensureTempDir();
        const workerPath = join(dir, 'spin-timeout-worker.mjs');
        await writeFile(
            workerPath,
            `import {parentPort, workerData} from 'node:worker_threads';
if (workerData.firstPage === 1) {
    for (;;) {
        // Hang batch 1 so parent deadline must terminate the worker.
    }
}
parentPort.postMessage({
    type: 'result',
    ok: true,
    data: {
        entries: [[workerData.firstPage, {status: 'available', text: 'batch two ok'}]],
        warnings: [],
    },
});
`,
        );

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
            workerPath,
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
});
