import {
    access,
    mkdir,
    mkdtemp,
    open,
    readFile,
    rm,
    stat,
    writeFile,
} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {
    PDFDocument,
    StandardFonts,
    rgb,
} from 'pdf-lib';
import {
    afterAll,
    afterEach,
    describe,
    expect,
    it,
} from 'vitest';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {analyzePdfConformancePath} from '@electron/features/documents/main/pdfConformancePathAnalysis';
import {createPdfConformanceProfile, scanPdfMarkerEvidence} from '@pdf-core/pdfConformanceHelpers';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {
    runDesktopQpdfWasm,
    shutdownQpdfWasmWorkers,
} from '@electron/native-tools/qpdfWasmWorkerClient';
import {cancelNativeCommandGroupAndWait} from '@electron/native-tools/runNativeCommand';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';

const TIMEOUT_MS = 120_000;

async function runQpdf(args: string[]) {
    return runDesktopQpdfWasm(args, {
        maxStdoutBytes: 512 * 1024,
        maxStderrBytes: 512 * 1024,
        timeoutMs: TIMEOUT_MS,
    });
}

async function createMultiPagePdf(filePath: string, pageCount: number, sizes?: Array<[number, number]>) {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    for (let i = 0; i < pageCount; i += 1) {
        const [
            width,
            height,
        ] = sizes?.[i] ?? [
            612,
            792,
        ];
        const page = document.addPage([
            width,
            height,
        ]);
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
 * Builds a valid >2.1 GiB sparse PDF whose large unreferenced stream body is a
 * zero-filled sparse hole so the test uses negligible disk blocks while still
 * forcing 64-bit offsets above 2^31.
 */
async function createSparseMultiGibPdf(filePath: string, payloadBytes: number) {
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

/**
 * Builds a valid >512 MiB sparse PDF with searchable text on page 1 and an
 * unreferenced sparse stream body so batched `overlay-text` exercises the
 * >512 MiB host-sink staging path without allocating physical disk blocks.
 */
async function createSparseLargeOverlaySourcePdf(filePath: string, payloadBytes: number, text: string) {
    const handle = await open(filePath, 'w');
    try {
        const enc = (textValue: string) => Buffer.from(textValue, 'latin1');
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
        await writeAtCursor(enc(
            '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792]'
            + ' /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n',
        ));

        const contentStream = `BT /F1 12 Tf 40 700 Td (${text}) Tj ET`;
        offsets[4] = pos;
        await writeAtCursor(enc(
            `4 0 obj\n<< /Length ${contentStream.length} >>\nstream\n${contentStream}\nendstream\nendobj\n`,
        ));

        offsets[5] = pos;
        await writeAtCursor(enc(
            '5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n',
        ));

        offsets[6] = pos;
        await writeAtCursor(enc(`6 0 obj\n<< /Length ${payloadBytes} >>\nstream\n`));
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

describe('desktop evb-pdf-page-ops.wasm host-file streaming integration', () => {
    let tempRoot = '';

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
            tempRoot = '';
        }
    });

    afterAll(() => {
        shutdownPdfPageOpsWorkers();
        shutdownQpdfWasmWorkers();
    });

    it('runs page-structure edits, queries, decrypt, print-layout, and text-box-appearance via WASM', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-wasm-'));
        const wasmPath = resolveNativePageOpsPath();
        expect(wasmPath).not.toBeNull();
        expect(wasmPath!.endsWith('evb-pdf-page-ops.wasm')).toBe(true);

        const pdfA = join(tempRoot, 'a.pdf');
        const pdfB = join(tempRoot, 'b.pdf');
        await createMultiPagePdf(pdfA, 3, [
            [
                612,
                792,
            ],
            [
                500,
                700,
            ],
            [
                400,
                600,
            ],
        ]);
        await createMultiPagePdf(pdfB, 2);

        // delete-pages with output aliasing input
        const pagesFile = join(tempRoot, 'delete.txt');
        await writeFile(pagesFile, '2\n', 'utf8');
        await runNativeToolCommand(wasmPath!, [
            'delete-pages',
            '--input',
            pdfA,
            '--output',
            pdfA,
            '--pages-file',
            pagesFile,
        ]);
        expect((await PDFDocument.load(await readFile(pdfA))).getPageCount()).toBe(2);
        await runQpdf([
            '--check',
            pdfA,
        ]);

        // merge-pages
        const merged = join(tempRoot, 'merged.pdf');
        await runNativeToolCommand(wasmPath!, [
            'merge-pages',
            '--input',
            pdfA,
            '--source',
            pdfB,
            '--output',
            merged,
        ]);
        expect((await PDFDocument.load(await readFile(merged))).getPageCount()).toBe(4);

        // page-geometry
        const geomRes = await runNativeToolCommand(wasmPath!, [
            'page-geometry',
            '--input',
            merged,
            '--page',
            '2',
        ]);
        const geom = JSON.parse(geomRes.stdout) as {
            mediaBox: {
                width: number;
                height: number;
            };
        };
        expect(geom.mediaBox.width).toBe(400);
        expect(geom.mediaBox.height).toBe(600);

        // page-sizes --metadata-only
        const sizesPath = join(tempRoot, 'sizes.jsonl');
        await runNativeToolCommand(wasmPath!, [
            'page-sizes',
            '--input',
            merged,
            '--output',
            sizesPath,
            '--metadata-only',
        ]);
        const sizeLines = (await readFile(sizesPath, 'utf8')).trim().split('\n').map(line => JSON.parse(line));
        expect(sizeLines[0]).toMatchObject({
            format: 'evb-pdf-page-sizes',
            pageCount: 4,
            dominantImageAnalysis: 'unavailable',
        });

        // read-document-catalog & pdf-conformance & append-admission
        const catalogRes = await runNativeToolCommand(wasmPath!, [
            'read-document-catalog',
            '--input',
            merged,
        ]);
        expect(JSON.parse(catalogRes.stdout)).toMatchObject({
            bookmarks: [],
            pageLabels: [],
        });

        const confRes = await runNativeToolCommand(wasmPath!, [
            'pdf-conformance',
            '--input',
            merged,
        ]);
        expect(JSON.parse(confRes.stdout)).toEqual({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            hasAcroForm: false,
            hasXfa: false,
            needsRendering: false,
            pdfaLevel: null,
            pdfaMetadataReason: 'absent',
        });

        const admRes = await runNativeToolCommand(wasmPath!, [
            'append-admission',
            '--input',
            merged,
        ]);
        expect(JSON.parse(admRes.stdout)).toEqual({
            verdict: 'appendable',
            reason: null,
        });

        // parse-annotations & annotation-index & embedded-shape-index
        const parseOut = join(tempRoot, 'annots.jsonl');
        await runNativeToolCommand(wasmPath!, [
            'parse-annotations',
            '--input',
            merged,
            '--output',
            parseOut,
            '--modified-at',
            'D:20260101000000Z',
        ]);
        expect(JSON.parse((await readFile(parseOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

        const indexOut = join(tempRoot, 'index.jsonl');
        await runNativeToolCommand(wasmPath!, [
            'annotation-index',
            '--input',
            merged,
            '--output',
            indexOut,
        ]);
        expect(JSON.parse((await readFile(indexOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

        const shapesOut = join(tempRoot, 'shapes.jsonl');
        await runNativeToolCommand(wasmPath!, [
            'embedded-shape-index',
            '--input',
            merged,
            '--output',
            shapesOut,
        ]);
        expect(JSON.parse((await readFile(shapesOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

        // decrypt plain -> outcome 'opened', no output PDF created
        const plainDecrypted = join(tempRoot, 'plain-decrypted.pdf');
        await runNativeToolCommand(wasmPath!, [
            'decrypt',
            '--input',
            merged,
            '--output',
            plainDecrypted,
        ]);
        await expect(access(plainDecrypted)).rejects.toMatchObject({code: 'ENOENT'});
        expect(JSON.parse(await readFile(`${plainDecrypted}.decrypt.json`, 'utf8'))).toMatchObject({
            outcome: 'opened',
            wasEncrypted: false,
        });

        // decrypt encrypted -> outcome 'rewritten' with valid decrypted PDF
        const encryptedPath = join(tempRoot, 'encrypted.pdf');
        await runQpdf([
            '--encrypt',
            'secret123',
            'owner456',
            '256',
            '--',
            merged,
            encryptedPath,
        ]);
        const passwordFile = join(tempRoot, 'pw.txt');
        await writeFile(passwordFile, 'secret123\n', 'utf8');
        const decryptedOut = join(tempRoot, 'decrypted.pdf');
        await runNativeToolCommand(wasmPath!, [
            'decrypt',
            '--input',
            encryptedPath,
            '--output',
            decryptedOut,
            '--password-file',
            passwordFile,
        ]);
        expect(JSON.parse(await readFile(`${decryptedOut}.decrypt.json`, 'utf8'))).toMatchObject({
            outcome: 'rewritten',
            wasEncrypted: true,
        });
        expect((await PDFDocument.load(await readFile(decryptedOut))).getPageCount()).toBe(4);

        // print-layout: single+auto on clean PDF writes no output and emits an empty JSON report;
        // facing writes 2 spread sheets and emits a valid JSON report
        const autoOut = join(tempRoot, 'print-auto.pdf');
        const autoRes = await runNativeToolCommand(wasmPath!, [
            'print-layout',
            '--input',
            merged,
            '--output',
            autoOut,
            '--view-mode',
            'single',
            '--orientation',
            'auto',
        ]);
        await expect(access(autoOut)).rejects.toMatchObject({code: 'ENOENT'});
        expect(JSON.parse(autoRes.stdout)).toEqual({
            omittedAnnotationCount: 0,
            warnings: [],
        });

        const facingOut = join(tempRoot, 'print-facing.pdf');
        const facingRes = await runNativeToolCommand(wasmPath!, [
            'print-layout',
            '--input',
            merged,
            '--output',
            facingOut,
            '--view-mode',
            'facing',
            '--orientation',
            'landscape',
        ]);
        expect((await PDFDocument.load(await readFile(facingOut))).getPageCount()).toBe(2);
        expect(JSON.parse(facingRes.stdout)).toEqual({
            omittedAnnotationCount: 0,
            warnings: [],
        });

        // text-box-appearance
        const tbaReq = join(tempRoot, 'tba-req.json');
        const tbaPdf = join(tempRoot, 'tba.pdf');
        const tbaMeta = join(tempRoot, 'tba-meta.json');
        await writeFile(tbaReq, JSON.stringify({
            page: {
                view: [
                    0,
                    0,
                    612,
                    792,
                ],
                rotation: 0,
                userUnit: 1,
            },
            textBoxes: [{
                textBox: {
                    pageIndex: 0,
                    stableKey: 'wasm-tba-1',
                    text: 'Hello WASM',
                    rect: [
                        60,
                        680,
                        260,
                        740,
                    ],
                    fontSize: 14,
                    color: [
                        17,
                        34,
                        51,
                    ],
                    rotation: 0,
                },
            }],
        }), 'utf8');
        await runNativeToolCommand(wasmPath!, [
            'text-box-appearance',
            '--input',
            tbaReq,
            '--output',
            tbaPdf,
            '--metadata-file',
            tbaMeta,
        ]);
        expect((await stat(tbaPdf)).size).toBeGreaterThan(0);
        const meta = JSON.parse(await readFile(tbaMeta, 'utf8')) as {
            textBoxes: unknown[];
        };
        expect(meta.textBoxes).toHaveLength(1);
    }, TIMEOUT_MS);

    it('streams a >2.1 GiB sparse PDF through WASM with bounded RSS and in-place incremental save', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-sparse-'));
        const wasmPath = resolveNativePageOpsPath()!;
        const sparsePdf = join(tempRoot, 'sparse-2.1gib.pdf');
        const payloadBytes = 2_200_000_000;
        const initialSize = await createSparseMultiGibPdf(sparsePdf, payloadBytes);
        expect(initialSize).toBeGreaterThan(2_147_483_648);

        const rssBefore = process.memoryUsage().rss;

        const admRes = await runNativeToolCommand(wasmPath, [
            'append-admission',
            '--input',
            sparsePdf,
        ]);
        expect(JSON.parse(admRes.stdout)).toMatchObject({
            verdict: 'unverified',
            reason: expect.any(String),
        });

        const geomRes = await runNativeToolCommand(wasmPath, [
            'page-geometry',
            '--input',
            sparsePdf,
            '--page',
            '1',
        ]);
        expect(JSON.parse(geomRes.stdout)).toMatchObject({
            mediaBox: {
                width: 612,
                height: 792,
            },
        });

        const mutationsPath = join(tempRoot, 'note.json');
        const bindingsPath = join(tempRoot, 'bindings.json');
        await writeFile(mutationsPath, JSON.stringify({notes: [{
            author: 'sparse-test',
            color: '#ffff00',
            createdAt: 1,
            markerRect: {
                left: 0.1,
                top: 0.1,
                width: 0.1,
                height: 0.1,
            },
            open: false,
            pageIndex: 0,
            stableKey: 'sparse-2gib-note',
            text: 'Appended past 2.1 GiB via WASM',
        }]}), 'utf8');

        await runNativeToolCommand(wasmPath, [
            'save-mutations',
            '--input',
            sparsePdf,
            '--output',
            sparsePdf,
            '--mutations-file',
            mutationsPath,
            '--identity-bindings-file',
            bindingsPath,
            '--modified-at',
            'D:20260829120000Z',
            '--append',
            '--append-in-place',
        ]);

        const finalSize = (await stat(sparsePdf)).size;
        expect(finalSize).toBeGreaterThan(initialSize);
        const report = JSON.parse(await readFile(bindingsPath, 'utf8')) as {identityBindings: Array<{annotationId: string}>};
        expect(report.identityBindings.length).toBeGreaterThanOrEqual(1);

        // Re-verify append-admission and parse-annotations on the >2.1 GiB mutated file.
        const parseOut = join(tempRoot, 'sparse-annots.jsonl');
        await runNativeToolCommand(wasmPath, [
            'parse-annotations',
            '--input',
            sparsePdf,
            '--output',
            parseOut,
            '--modified-at',
            'D:20260829120000Z',
        ]);
        const parsedContent = await readFile(parseOut, 'utf8');
        expect(parsedContent).toContain('Appended past 2.1 GiB via WASM');

        const rssDeltaBytes = process.memoryUsage().rss - rssBefore;
        // Must stay orders of magnitude below the 2.1 GiB file size.
        expect(rssDeltaBytes).toBeLessThan(256 * 1024 * 1024);

        // Separate-output (non-in-place) append on >2.1 GiB sparse PDF must preserve holes.
        const separateOut = join(tempRoot, 'sparse-2.1gib-separate-out.pdf');
        await runNativeToolCommand(wasmPath, [
            'save-mutations',
            '--input',
            sparsePdf,
            '--output',
            separateOut,
            '--mutations-file',
            mutationsPath,
            '--modified-at',
            'D:20260829120001Z',
            '--append',
        ]);
        const separateStat = await stat(separateOut);
        expect(separateStat.size).toBeGreaterThan(finalSize);
        if (process.platform !== 'win32' && typeof separateStat.blocks === 'number') {
            // Physical allocated bytes (512B blocks) must remain orders of magnitude below 2.1 GiB.
            expect(separateStat.blocks * 512).toBeLessThan(64 * 1024 * 1024);
        }
    }, TIMEOUT_MS);

    it('streams overlay-text when the original source PDF exceeds 512 MiB', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-large-overlay-'));
        const wasmPath = resolveNativePageOpsPath()!;
        const targetPdf = join(tempRoot, 'target.pdf');
        const largeSourcePdf = join(tempRoot, 'source-513mib.pdf');
        const overlaidOut = join(tempRoot, 'overlaid.pdf');
        const instructionsPath = join(tempRoot, 'overlay-instructions.json');

        const targetDoc = await PDFDocument.create();
        targetDoc.addPage([
            612,
            792,
        ]);
        await writeFile(targetPdf, await targetDoc.save());

        const sentinel = 'Large source overlay sentinel';
        const sourceLen = await createSparseLargeOverlaySourcePdf(largeSourcePdf, 513 * 1024 * 1024, sentinel);
        expect(sourceLen).toBeGreaterThan(512 * 1024 * 1024);

        await writeFile(instructionsPath, JSON.stringify({
            pages: [{
                sourcePageIndex: 0,
                outputPageIndex: 0,
                matrix: [
                    1,
                    0,
                    0,
                    1,
                    0,
                    0,
                ],
            }],
        }), 'utf8');

        await runNativeToolCommand(wasmPath, [
            'overlay-text',
            '--input',
            targetPdf,
            '--source',
            largeSourcePdf,
            '--output',
            overlaidOut,
            '--instructions-file',
            instructionsPath,
        ]);

        const overlaidBytes = await readFile(overlaidOut);
        expect((await PDFDocument.load(overlaidBytes)).getPageCount()).toBe(1);
        await runQpdf([
            '--check',
            overlaidOut,
        ]);

        // Verify the overlaid text stream from the >512 MiB source landed on page 1.
        const qdfOut = join(tempRoot, 'overlaid-qdf.pdf');
        await runQpdf([
            '--qdf',
            '--object-streams=disable',
            overlaidOut,
            qdfOut,
        ]);
        const qdfText = await readFile(qdfOut, 'latin1');
        expect(qdfText).toContain(sentinel);

        // No-op save-mutations --append must still copy 0 bytes and leave --output untouched.
        const noopMutationsPath = join(tempRoot, 'noop-shapes.json');
        const noopOut = join(tempRoot, 'noop-out.pdf');
        await writeFile(noopMutationsPath, JSON.stringify({
            shapes: {
                totalPages: 1,
                shapes: [],
            },
        }), 'utf8');
        await runNativeToolCommand(wasmPath, [
            'save-mutations',
            '--input',
            targetPdf,
            '--output',
            noopOut,
            '--mutations-file',
            noopMutationsPath,
            '--modified-at',
            'D:20260829120000Z',
            '--append',
        ]);
        await expect(access(noopOut)).rejects.toMatchObject({code: 'ENOENT'});
    }, TIMEOUT_MS);

    it('enforces read-only alias refusal, u32 bounds, crop parity, and immediate group cancellation', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-guards-'));
        const wasmPath = resolveNativePageOpsPath()!;
        const inputPdf = join(tempRoot, 'input.pdf');
        await createMultiPagePdf(inputPdf, 2);
        const originalBytes = await readFile(inputPdf);

        // Read-only sidecar commands must refuse overwriting their input PDF.
        for (const args of [
            ['parse-annotations', '--input', inputPdf, '--output', inputPdf, '--modified-at', 'D:20260829120000Z'],
            ['annotation-index', '--input', inputPdf, '--output', inputPdf],
            ['shape-index', '--input', inputPdf, '--output', inputPdf],
            ['page-sizes', '--input', inputPdf, '--output', inputPdf],
        ]) {
            await expect(runNativeToolCommand(wasmPath, args)).rejects.toThrow(/must not overwrite/u);
        }
        expect(await readFile(inputPdf)).toEqual(Buffer.from(originalBytes));

        // --append-in-place must reject distinct --input and --output paths.
        const mutPath = join(tempRoot, 'empty-muts.json');
        await writeFile(mutPath, JSON.stringify({}), 'utf8');
        await expect(runNativeToolCommand(wasmPath, [
            'save-mutations',
            '--input',
            inputPdf,
            '--output',
            join(tempRoot, 'other.pdf'),
            '--mutations-file',
            mutPath,
            '--modified-at',
            'D:20260829120000Z',
            '--append',
            '--append-in-place',
        ])).rejects.toThrow(/identical input and output paths/u);

        // --page must reject values above u32::MAX.
        await expect(runNativeToolCommand(wasmPath, [
            'page-geometry',
            '--input',
            inputPdf,
            '--page',
            '4294967297',
        ])).rejects.toThrow(/32-bit integer/u);

        // crop & remove-crop CLI parity.
        const cropPages = join(tempRoot, 'crop-pages.txt');
        const croppedPdf = join(tempRoot, 'cropped.pdf');
        const uncroppedPdf = join(tempRoot, 'uncropped.pdf');
        await writeFile(cropPages, '1\n', 'utf8');
        await runNativeToolCommand(wasmPath, [
            'crop',
            '--input',
            inputPdf,
            '--output',
            croppedPdf,
            '--pages-file',
            cropPages,
            '--top',
            '36',
            '--bottom',
            '36',
            '--left',
            '36',
            '--right',
            '36',
        ]);
        const croppedGeom = JSON.parse((await runNativeToolCommand(wasmPath, [
            'page-geometry',
            '--input',
            croppedPdf,
            '--page',
            '1',
        ])).stdout) as {cropBox: {width: number; height: number}};
        expect(croppedGeom.cropBox.width).toBeCloseTo(612 - 72, 1);
        expect(croppedGeom.cropBox.height).toBeCloseTo(792 - 72, 1);

        await runNativeToolCommand(wasmPath, [
            'remove-crop',
            '--input',
            croppedPdf,
            '--output',
            uncroppedPdf,
            '--pages-file',
            cropPages,
        ]);
        const uncroppedGeom = JSON.parse((await runNativeToolCommand(wasmPath, [
            'page-geometry',
            '--input',
            uncroppedPdf,
            '--page',
            '1',
        ])).stdout) as {
            cropBox: {width: number; height: number} | null;
            mediaBox: {width: number; height: number};
        };
        expect(uncroppedGeom.cropBox).toBeNull();
        expect(uncroppedGeom.mediaBox.width).toBeCloseTo(612, 1);
        expect(uncroppedGeom.mediaBox.height).toBeCloseTo(792, 1);

        // Cold-start group cancellation must cancel immediately and settle via cancelNativeCommandGroupAndWait.
        shutdownPdfPageOpsWorkers();
        const cancelGroup = `wasm-cancel-test-${Date.now()}`;
        const pending = runNativeToolCommand(wasmPath, [
            'page-geometry',
            '--input',
            inputPdf,
            '--page',
            '1',
        ], {cancelGroup});
        const canceled = await cancelNativeCommandGroupAndWait(cancelGroup);
        expect(canceled).toBe(true);
        await expect(pending).rejects.toThrow(/canceled|aborted/iu);
    }, TIMEOUT_MS);

    it('cleans up rewritten decrypt output on receipt write failure while preserving non-rewritten outputs', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-decrypt-receipt-'));
        const wasmPath = resolveNativePageOpsPath()!;
        const plainPdf = join(tempRoot, 'plain.pdf');
        await createMultiPagePdf(plainPdf, 2);

        const encryptedPdf = join(tempRoot, 'encrypted.pdf');
        await runQpdf([
            '--encrypt',
            'secret123',
            'owner456',
            '256',
            '--',
            plainPdf,
            encryptedPdf,
        ]);
        const passwordFile = join(tempRoot, 'pw.txt');
        await writeFile(passwordFile, 'secret123\n', 'utf8');

        // Blocking the receipt path with a directory forces atomicWriteFileSync's rename to fail.
        const rewrittenOut = join(tempRoot, 'rewritten-out.pdf');
        await mkdir(`${rewrittenOut}.decrypt.json`);
        await expect(runNativeToolCommand(wasmPath, [
            'decrypt',
            '--input',
            encryptedPdf,
            '--output',
            rewrittenOut,
            '--password-file',
            passwordFile,
        ])).rejects.toThrow(/(?:EISDIR|EPERM|EACCES|ENOTEMPTY|EEXIST).*rename.*rewritten-out\.pdf\.decrypt\.json/u);
        await expect(access(rewrittenOut)).rejects.toMatchObject({code: 'ENOENT'});

        // Non-rewritten decrypt leaves any pre-existing file at --output untouched when receipt publication fails.
        const preservedOut = join(tempRoot, 'preserved-out.pdf');
        await writeFile(preservedOut, 'pre-existing-content', 'utf8');
        await mkdir(`${preservedOut}.decrypt.json`);
        await expect(runNativeToolCommand(wasmPath, [
            'decrypt',
            '--input',
            plainPdf,
            '--output',
            preservedOut,
        ])).rejects.toThrow(/(?:EISDIR|EPERM|EACCES|ENOTEMPTY|EEXIST).*rename.*preserved-out\.pdf\.decrypt\.json/u);
        expect(await readFile(preservedOut, 'utf8')).toBe('pre-existing-content');
    }, TIMEOUT_MS);

    it('returns authoritative structural catalog XMP and trailer encryption facts and keeps --markers-only parity', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-conformance-diff-'));
        const wasmPath = resolveNativePageOpsPath()!;
        const {deflateSync} = await import('node:zlib');

        const writeCustomPdf = async (
            fileName: string,
            options: {
                catalogExtra?: string;
                streamDictExtra?: string;
                streamBytes: Buffer;
                extraObjects?: Array<[number, Buffer]>;
            },
        ) => {
            const filePath = join(tempRoot, fileName);
            const enc = (text: string) => Buffer.from(text, 'latin1');
            const parts: Buffer[] = [];
            let pos = 0;
            const offsets = new Map<number, number>();
            const push = (buf: Buffer) => {
                parts.push(buf);
                pos += buf.byteLength;
            };
            push(enc('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n'));
            offsets.set(1, pos);
            push(enc(`1 0 obj\n<< /Type /Catalog /Pages 2 0 R ${options.catalogExtra ?? '/Metadata 4 0 R'} >>\nendobj\n`));
            offsets.set(2, pos);
            push(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'));
            offsets.set(3, pos);
            push(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n'));
            offsets.set(4, pos);
            push(
                enc(
                    `4 0 obj\n<< /Type /Metadata /Subtype /XML /Length ${options.streamBytes.byteLength} ${options.streamDictExtra ?? ''} >>\nstream\n`,
                ),
            );
            push(options.streamBytes);
            push(enc('\nendstream\nendobj\n'));
            for (const [id, body] of options.extraObjects ?? []) {
                offsets.set(id, pos);
                push(enc(`${id} 0 obj\n`));
                push(body);
                push(enc('\nendobj\n'));
            }
            const maxId = Math.max(...offsets.keys());
            const xrefStart = pos;
            let xref = `xref\n0 ${maxId + 1}\n0000000000 65535 f \n`;
            for (let i = 1; i <= maxId; i += 1) {
                const off = offsets.get(i);
                xref += off === undefined ? '0000000000 65535 f \n' : `${String(off).padStart(10, '0')} 00000 n \n`;
            }
            xref += `trailer\n<< /Size ${maxId + 1} /Root 1 0 R >>\nstartxref\n${xrefStart}\n%%EOF\n`;
            push(enc(xref));
            const fullBytes = Buffer.concat(parts);
            await writeFile(filePath, fullBytes);
            return {filePath, fullBytes};
        };

        const plainPdf = join(tempRoot, 'plain.pdf');
        await createMultiPagePdf(plainPdf, 2);

        const encryptedPdf = join(tempRoot, 'encrypted.pdf');
        await runQpdf(['--object-streams=disable', '--encrypt', 'secret123', 'owner456', '256', '--', plainPdf, encryptedPdf]);

        const plainXmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const attrXmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2" pdfaid:conformance="b"/></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const altPrefixXmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pa="http://www.aiim.org/pdfa/ns/id/"><pa:part>3</pa:part><pa:conformance>u</pa:conformance></rdf:Description></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const pdfa4Xmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>4</pdfaid:part></rdf:Description></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const overCapXmp = Buffer.alloc(2 * 1024 * 1024 + 64, 0x20);
        plainXmp.copy(overCapXmp, 0);

        const fixtures: Array<{
            label: string;
            filePath: string;
            expectedPdfa: string | null;
            expectedReason: string;
            expectedEncrypted: boolean;
        }> = [
            {label: 'plain', filePath: plainPdf, expectedPdfa: null, expectedReason: 'absent', expectedEncrypted: false},
            {label: 'encrypted', filePath: encryptedPdf, expectedPdfa: null, expectedReason: 'absent', expectedEncrypted: true},
            {
                label: 'xmp-plain',
                filePath: (await writeCustomPdf('xmp-plain.pdf', {streamBytes: plainXmp})).filePath,
                expectedPdfa: 'PDF/A-2B',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-rdf-attributes',
                filePath: (await writeCustomPdf('xmp-rdf-attributes.pdf', {streamBytes: attrXmp})).filePath,
                expectedPdfa: 'PDF/A-2B',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-flate',
                filePath: (
                    await writeCustomPdf('xmp-flate.pdf', {
                        streamDictExtra: '/Filter /FlateDecode',
                        streamBytes: deflateSync(plainXmp),
                    })
                ).filePath,
                expectedPdfa: 'PDF/A-2B',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-alt-prefix',
                filePath: (await writeCustomPdf('xmp-alt-prefix.pdf', {streamBytes: altPrefixXmp})).filePath,
                expectedPdfa: 'PDF/A-3U',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-pdfa4',
                filePath: (await writeCustomPdf('xmp-pdfa4.pdf', {streamBytes: pdfa4Xmp})).filePath,
                expectedPdfa: 'PDF/A-4',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-orphan',
                filePath: (await writeCustomPdf('xmp-orphan.pdf', {catalogExtra: '', streamBytes: plainXmp})).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-over-2mib',
                filePath: (await writeCustomPdf('xmp-over-2mib.pdf', {streamBytes: overCapXmp})).filePath,
                expectedPdfa: null,
                expectedReason: 'too-large',
                expectedEncrypted: false,
            },
            {
                label: 'bad-acroform',
                filePath: (
                    await writeCustomPdf('bad-acroform.pdf', {
                        catalogExtra: '/AcroForm 17',
                        streamBytes: Buffer.from('', 'latin1'),
                    })
                ).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
            {
                label: 'unreachable-bad-object',
                filePath: (
                    await writeCustomPdf('unreachable-bad-object.pdf', {
                        catalogExtra: '',
                        streamBytes: Buffer.from('', 'latin1'),
                        extraObjects: [[5, Buffer.from('<< /Broken', 'latin1')]],
                    })
                ).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
            {
                label: 'encrypt-comment',
                filePath: (
                    await writeCustomPdf('encrypt-comment.pdf', {
                        catalogExtra: '',
                        streamBytes: Buffer.from('% /Encrypt 99 0 R\n', 'latin1'),
                    })
                ).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
        ];

        for (const fixture of fixtures) {
            const structuralRes = await runNativeToolCommand(wasmPath, ['pdf-conformance', '--input', fixture.filePath]);
            const structuralFacts = JSON.parse(structuralRes.stdout) as {
                isSigned: boolean;
                isEncrypted: boolean;
                isTagged: boolean;
                hasAcroForm: boolean;
                hasXfa: boolean;
                pdfaLevel: string | null;
                pdfaMetadataReason: string;
            };
            expect(structuralFacts.pdfaMetadataReason, `${fixture.label}: metadata reason`).toBe(fixture.expectedReason);

            const expectedProfile = createPdfConformanceProfile(structuralFacts);
            const rustProfile = await analyzePdfConformancePath(fixture.filePath);

            expect(rustProfile, `profile mismatch on ${fixture.label}`).toEqual(expectedProfile);
            expect(rustProfile.pdfaLevel, `pdfaLevel mismatch on ${fixture.label}`).toBe(fixture.expectedPdfa);
            expect(rustProfile.isEncrypted, `isEncrypted mismatch on ${fixture.label}`).toBe(fixture.expectedEncrypted);
        }

        // Markers-only explicit fallback keeps parity with JS scanPdfMarkerEvidence across chunk boundaries.
        const rustChunkBytes = 4 * 1024 * 1024;
        const markerBuf = Buffer.alloc(rustChunkBytes + 256, 0x20);
        markerBuf.write('<pdfaid:part>2</pdfaid:part>', rustChunkBytes - 10, 'latin1');
        markerBuf.write('<pdfaid:conformance>u</pdfaid:conformance> /Encrypt 99 0 R', rustChunkBytes + 64, 'latin1');
        const markerFixture = await writeCustomPdf('markers-only-boundary.pdf', {catalogExtra: '', streamBytes: markerBuf});
        const markersOnlyRes = await runNativeToolCommand(wasmPath, ['pdf-conformance', '--input', markerFixture.filePath, '--markers-only']);
        expect(JSON.parse(markersOnlyRes.stdout)).toEqual(scanPdfMarkerEvidence(markerFixture.fullBytes));

        // Corrupt-xref PDF whose /Encrypt and PDF/A markers sit only in a PDF comment:
        // after qpdf repairs xref, authoritative structural facts win (not raw comment markers).
        const corruptWithComment = join(tempRoot, 'corrupt-comment-markers.pdf');
        const corruptContent =
            '%PDF-1.7\n' +
            '% /Encrypt 4 0 R <pdfaid:part>2</pdfaid:part><pdfaid:conformance>b</pdfaid:conformance>\n' +
            '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n' +
            '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n' +
            '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n' +
            'xref\n0 4\n0000000000 65535 f \n0000000001 00000 n \n0000000002 00000 n \n0000000003 00000 n \n' +
            'trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n999999\n%%EOF\n';
        await writeFile(corruptWithComment, Buffer.from(corruptContent, 'latin1'));
        const corruptProfile = await analyzePdfConformancePath(corruptWithComment);
        expect(corruptProfile.isEncrypted).toBe(false);
        expect(corruptProfile.pdfaLevel).toBeNull();
    }, TIMEOUT_MS);

    it('runs P2-04 scan raster and decoded MRC commands through the worker with session reuse, 0o600 partials, and encrypted contract', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-p2-04-'));
        const wasmPath = resolveNativePageOpsPath()!;

        // Build a minimal single-image 4x2 RGB PDF for Op 47 exact raster + session reuse.
        const rgbSamples = Buffer.from([
            10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120,
            130, 140, 150, 160, 170, 180, 190, 200, 210, 220, 230, 240,
        ]);
        const buildSimpleImagePdf = (): Buffer => {
            const chunks: Buffer[] = [Buffer.from('%PDF-1.4\n', 'latin1')];
            const offsets: number[] = [0];
            let pos = chunks[0]!.length;
            const addObj = (body: Buffer) => {
                offsets.push(pos);
                const head = Buffer.from(`${offsets.length - 1} 0 obj\n`, 'latin1');
                const tail = Buffer.from('\nendobj\n', 'latin1');
                chunks.push(head, body, tail);
                pos += head.length + body.length + tail.length;
            };
            addObj(Buffer.from('<< /Type /Catalog /Pages 2 0 R >>', 'latin1'));
            addObj(Buffer.from('<< /Type /Pages /Kids [3 0 R] /Count 1 >>', 'latin1'));
            addObj(Buffer.from(
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4 2] /Resources << /XObject << /Im 4 0 R >> >> /Contents 5 0 R >>',
                'latin1',
            ));
            addObj(Buffer.concat([
                Buffer.from(
                    `<< /Type /XObject /Subtype /Image /Width 4 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length ${rgbSamples.length} >>\nstream\n`,
                    'latin1',
                ),
                rgbSamples,
                Buffer.from('\nendstream', 'latin1'),
            ]));
            const content = Buffer.from('q 4 0 0 2 0 0 cm /Im Do Q', 'latin1');
            addObj(Buffer.concat([
                Buffer.from(`<< /Length ${content.length} >>\nstream\n`, 'latin1'),
                content,
                Buffer.from('\nendstream', 'latin1'),
            ]));
            const xrefPos = pos;
            let xref = `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
            for (let i = 1; i < offsets.length; i += 1) {
                xref += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
            }
            xref += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefPos}\n%%EOF\n`;
            chunks.push(Buffer.from(xref, 'latin1'));
            return Buffer.concat(chunks);
        };

        const rasterPdf = join(tempRoot, 'raster-4x2.pdf');
        await writeFile(rasterPdf, buildSimpleImagePdf());

        const sessionId = 4204;
        const inspectRes = await runNativeToolCommand(wasmPath, [
            'inspect-scan-cleanup-pdf',
            '--input',
            rasterPdf,
            '--page',
            '1',
            '--session-id',
            String(sessionId),
        ]);
        const inspected = JSON.parse(inspectRes.stdout) as {pages: Array<{rasterUses: Array<{widthPx: number; heightPx: number}>}>};
        expect(inspected.pages[0]?.rasterUses[0]?.widthPx).toBe(4);
        expect(inspected.pages[0]?.rasterUses[0]?.heightPx).toBe(2);

        const rasterOut = join(tempRoot, 'raster-4x2.ppm');
        const rasterRes = await runNativeToolCommand(wasmPath, [
            'render-scan-cleanup-raster',
            '--input',
            rasterPdf,
            '--session-id',
            String(sessionId),
            '--keep-partials',
            '--request-json',
            JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000}),
            '--output',
            rasterOut,
        ]);
        const rasterReport = JSON.parse(rasterRes.stdout) as {
            status: string;
            width: number;
            height: number;
            compatibility: string;
            byteLength: number;
            partialPath?: string;
        };
        expect(rasterReport.status).toBe('rendered');
        expect(rasterReport.compatibility).toBe('exact');
        expect(rasterReport.width).toBe(4);
        expect(rasterReport.height).toBe(2);
        expect(rasterReport.partialPath).toBeTruthy();
        await expect(access(rasterOut)).rejects.toThrow();
        const partialStat = await stat(rasterReport.partialPath!);
        expect(partialStat.size).toBe(rasterReport.byteLength);
        if (process.platform !== 'win32') {
            expect(partialStat.mode & 0o777).toBe(0o600);
        }
        const partialBytes = await readFile(rasterReport.partialPath!);
        expect(partialBytes.subarray(0, 11).toString('latin1')).toBe('P6\n4 2\n255\n');
        expect(partialBytes.length).toBe(11 + rgbSamples.length);
        expect(Array.from(partialBytes.subarray(11, 14))).toEqual([10, 20, 30]);

        const closeRes = await runNativeToolCommand(wasmPath, [
            'render-scan-cleanup-raster',
            '--close-session',
            String(sessionId),
        ]);
        expect(JSON.parse(closeRes.stdout)).toEqual({});

        // Encrypted input contract: I1, I2, I3, and Op 47 return typed `encrypted` at the trailer
        // without creating any output file, while `decrypt` (Op 35) writes plaintext + receipt.
        const encryptedPdf = join(tempRoot, 'encrypted-empty-user.pdf');
        await runQpdf([
            '--encrypt',
            '',
            'owner456',
            '256',
            '--',
            rasterPdf,
            encryptedPdf,
        ]);

        const expectEncrypted = async (args: string[]) => {
            try {
                await runNativeToolCommand(wasmPath, args);
                throw new Error(`Expected encrypted error for ${args[0]}`);
            } catch (error) {
                expect(String((error as {code?: string}).code ?? '')).toBe('encrypted');
            }
        };

        await expectEncrypted(['inspect-scan-cleanup-pdf', '--input', encryptedPdf, '--page', '1']);
        const encI2Out = join(tempRoot, 'enc-i2.bin');
        await expectEncrypted([
            'extract-mrc-layer',
            '--input',
            encryptedPdf,
            '--request-json',
            JSON.stringify({
                pageNumber: 1,
                role: 'selectionMask',
                objectNumber: 4,
                generationNumber: 0,
                parentObjectNumber: 3,
                parentGenerationNumber: 0,
                expectedFilter: 'JBIG2Decode',
                expectedWidthPx: 4,
                expectedHeightPx: 2,
                expectedBitsPerComponent: 1,
                expectedStreamLength: 24,
            }),
            '--output',
            encI2Out,
        ]);
        await expect(access(encI2Out)).rejects.toThrow();

        const encBg = join(tempRoot, 'enc-bg.png');
        const encFg = join(tempRoot, 'enc-fg.jp2');
        const encMask = join(tempRoot, 'enc-mask.png');
        await expectEncrypted([
            'extract-mrc-decoded',
            '--input',
            encryptedPdf,
            '--page',
            '1',
            '--background-output',
            encBg,
            '--foreground-output',
            encFg,
            '--selection-mask-output',
            encMask,
        ]);
        await expect(access(encBg)).rejects.toThrow();
        await expect(access(encFg)).rejects.toThrow();
        await expect(access(encMask)).rejects.toThrow();

        const encOp47Out = join(tempRoot, 'enc-op47.ppm');
        await expectEncrypted([
            'render-scan-cleanup-raster',
            '--input',
            encryptedPdf,
            '--request-json',
            JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000}),
            '--output',
            encOp47Out,
        ]);
        await expect(access(encOp47Out)).rejects.toThrow();

        // Plaintext decrypt view (Op 35) allows Op 47 to render cleanly.
        const decryptedPdf = join(tempRoot, 'decrypted.pdf');
        await runNativeToolCommand(wasmPath, [
            'decrypt',
            '--input',
            encryptedPdf,
            '--output',
            decryptedPdf,
        ]);
        expect(JSON.parse(await readFile(`${decryptedPdf}.decrypt.json`, 'utf8'))).toMatchObject({
            outcome: 'rewritten',
            wasEncrypted: true,
        });
        const decryptedOut = join(tempRoot, 'decrypted-4x2.ppm');
        const decryptedRaster = JSON.parse((await runNativeToolCommand(wasmPath, [
            'render-scan-cleanup-raster',
            '--input',
            decryptedPdf,
            '--request-json',
            JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000}),
            '--output',
            decryptedOut,
        ])).stdout) as {status: string; compatibility: string};
        expect(decryptedRaster.status).toBe('rendered');
        expect(decryptedRaster.compatibility).toBe('exact');
        expect(await readFile(decryptedOut)).toEqual(partialBytes);
    }, TIMEOUT_MS);

    it('preserves and mints distinct 16-byte trailer IDs across desktop WASM instances and aborts on entropy failure', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-ids-'));
        const wasmPath = resolveNativePageOpsPath();
        expect(wasmPath).toBeTruthy();

        const readTrailerIds = async (filePath: string): Promise<[string, string]> => {
            const raw = (await readFile(filePath)).toString('latin1');
            const matches = [...raw.matchAll(/\/ID\s*\[\s*<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>\s*\]/gu)];
            const match = matches.at(-1);
            expect(match, `expected /ID in trailer of ${filePath}`).toBeTruthy();
            return [match![1]!.toLowerCase(), match![2]!.toLowerCase()];
        };

        const srcId0 = '00112233445566778899aabbccddeeff';
        const srcId1 = 'fedcba9876543210fedcba9876543210';
        const enc = (text: string) => Buffer.from(text, 'latin1');
        const parts: Buffer[] = [];
        const offsets = new Map<number, number>();
        let pos = 0;
        const push = (chunk: Buffer) => {
            parts.push(chunk);
            pos += chunk.byteLength;
        };
        push(enc('%PDF-1.4\n%\xE2\xE3\xCF\xD3\n'));
        offsets.set(1, pos);
        push(enc('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'));
        offsets.set(2, pos);
        push(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n'));
        offsets.set(3, pos);
        push(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>\nendobj\n'));
        offsets.set(4, pos);
        push(enc('4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 100] >>\nendobj\n'));
        const xrefStart = pos;
        let xref = 'xref\n0 5\n0000000000 65535 f \n';
        for (let i = 1; i <= 4; i += 1) {
            xref += `${String(offsets.get(i)!).padStart(10, '0')} 00000 n \n`;
        }
        xref += `trailer\n<< /Size 5 /Root 1 0 R /ID [<${srcId0.toUpperCase()}><${srcId1.toUpperCase()}>] >>\nstartxref\n${xrefStart}\n%%EOF\n`;
        push(enc(xref));
        const sourceBytes = Buffer.concat(parts);
        const sourcePath = join(tempRoot, 'id-source.pdf');
        const reversePagesPath = join(tempRoot, 'id-reverse.txt');
        const singlePagePath = join(tempRoot, 'id-page1.txt');
        await writeFile(sourcePath, sourceBytes);
        await writeFile(reversePagesPath, '2\n1\n', 'utf8');
        await writeFile(singlePagePath, '1\n', 'utf8');

        // Reorder preserves source ID[0] and mints a non-zero 16-byte ID[1].
        const reorderedPath = join(tempRoot, 'id-reordered.pdf');
        const reorderRes = await runNativeToolCommand(wasmPath!, [
            'reorder-pages',
            '--input',
            sourcePath,
            '--pages-file',
            reversePagesPath,
            '--output',
            reorderedPath,
        ]);
        expect(reorderRes.exitCode).toBe(0);
        const [reordId0, reordId1] = await readTrailerIds(reorderedPath);
        expect(reordId0).toBe(srcId0);
        expect(reordId1).toMatch(/^[0-9a-f]{32}$/u);
        expect(reordId1).not.toBe('0'.repeat(32));
        expect(reordId1).not.toBe(srcId1);

        // Repeated extracts across fresh worker/WASM instances yield distinct non-zero 16-byte equal pairs.
        const extract1Path = join(tempRoot, 'id-extract-1.pdf');
        const extract2Path = join(tempRoot, 'id-extract-2.pdf');
        const extract1Res = await runNativeToolCommand(wasmPath!, [
            'extract-pages',
            '--input',
            sourcePath,
            '--pages-file',
            singlePagePath,
            '--output',
            extract1Path,
        ]);
        expect(extract1Res.exitCode).toBe(0);
        await shutdownPdfPageOpsWorkers();
        const extract2Res = await runNativeToolCommand(wasmPath!, [
            'extract-pages',
            '--input',
            sourcePath,
            '--pages-file',
            singlePagePath,
            '--output',
            extract2Path,
        ]);
        expect(extract2Res.exitCode).toBe(0);
        const [ext1Id0, ext1Id1] = await readTrailerIds(extract1Path);
        const [ext2Id0, ext2Id1] = await readTrailerIds(extract2Path);
        expect(ext1Id0).toBe(ext1Id1);
        expect(ext2Id0).toBe(ext2Id1);
        expect(ext1Id0).toMatch(/^[0-9a-f]{32}$/u);
        expect(ext2Id0).toMatch(/^[0-9a-f]{32}$/u);
        expect(ext1Id0).not.toBe('0'.repeat(32));
        expect(ext2Id0).not.toBe('0'.repeat(32));
        expect(ext1Id0).not.toBe(srcId0);
        expect(ext2Id0).not.toBe(srcId0);
        expect(ext1Id0).not.toBe(ext2Id0);

        // Indirect /ID array and indirect first element preserve ID[0] across targeted crop & rotate WASM requests.
        const indId0 = '00ff01aa';
        const indId1 = '987654';
        const buildIndirectIdPdf = (indirectElement: boolean) => {
            const p: Buffer[] = [];
            const off = new Map<number, number>();
            let cur = 0;
            const add = (buf: Buffer) => {
                p.push(buf);
                cur += buf.byteLength;
            };
            add(enc('%PDF-1.4\n%\xE2\xE3\xCF\xD3\n'));
            off.set(1, cur);
            add(enc('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'));
            off.set(2, cur);
            add(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'));
            off.set(3, cur);
            add(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>\nendobj\n'));
            off.set(4, cur);
            const trailerId = indirectElement
                ? (add(enc(`4 0 obj\n<${indId0.toUpperCase()}>\nendobj\n`)), `[4 0 R <${indId1.toUpperCase()}>]`)
                : (add(enc(`4 0 obj\n[<${indId0.toUpperCase()}> <${indId1.toUpperCase()}>]\nendobj\n`)), '4 0 R');
            const xStart = cur;
            let x = 'xref\n0 5\n0000000000 65535 f \n';
            for (let i = 1; i <= 4; i += 1) {
                x += `${String(off.get(i)!).padStart(10, '0')} 00000 n \n`;
            }
            x += `trailer\n<< /Size 5 /Root 1 0 R /ID ${trailerId} >>\nstartxref\n${xStart}\n%%EOF\n`;
            add(enc(x));
            return Buffer.concat(p);
        };
        const rotateMutationsPath = join(tempRoot, 'id-rotate-90.json');
        await writeFile(rotateMutationsPath, JSON.stringify({pageRotations: [{pageIndex: 0, angle: 90}]}), 'utf8');
        for (const [label, indirectElement] of [
            ['indirect-array', false],
            ['indirect-elem', true],
        ] as const) {
            const indPath = join(tempRoot, `id-${label}.pdf`);
            const croppedPath = join(tempRoot, `id-${label}-crop.pdf`);
            const rotatedPath = join(tempRoot, `id-${label}-rotate.pdf`);
            await writeFile(indPath, buildIndirectIdPdf(indirectElement));
            const cropRes = await runNativeToolCommand(wasmPath!, [
                'crop',
                '--input',
                indPath,
                '--output',
                croppedPath,
                '--pages-file',
                singlePagePath,
                '--top',
                '10',
                '--bottom',
                '10',
                '--left',
                '10',
                '--right',
                '10',
            ]);
            expect(cropRes.exitCode).toBe(0);
            const [cId0, cId1] = await readTrailerIds(croppedPath);
            expect(cId0).toBe(indId0);
            expect(cId1).toMatch(/^[0-9a-f]{32}$/u);
            expect(cId1).not.toBe(indId1);

            const rotRes = await runNativeToolCommand(wasmPath!, [
                'save-mutations',
                '--input',
                indPath,
                '--output',
                rotatedPath,
                '--mutations-file',
                rotateMutationsPath,
                '--modified-at',
                'D:20261203000000Z',
                '--append',
            ]);
            expect(rotRes.exitCode).toBe(0);
            const [rId0, rId1] = await readTrailerIds(rotatedPath);
            expect(rId0).toBe(indId0);
            expect(rId1).toMatch(/^[0-9a-f]{32}$/u);
            expect(rId1).not.toBe(indId1);
        }

        // Failing host entropy aborts before publishing any output bytes.
        const wasmModule = new WebAssembly.Module(await readFile(wasmPath!));
        let sinkWrites = 0;
        let memory: WebAssembly.Memory | null = null;
        const instance = new WebAssembly.Instance(wasmModule, {
            evb_host: {
                evb_host_source_len: (idx: number) => (idx === 0 ? sourceBytes.byteLength : -1),
                evb_host_source_read: (_idx: number, offset: number, pointer: number, len: number) => {
                    new Uint8Array(memory!.buffer, pointer >>> 0, len >>> 0).set(sourceBytes.subarray(offset, offset + len));
                    return 0;
                },
                evb_host_source_copy: () => {
                    sinkWrites += 1;
                    return 0;
                },
                evb_host_sink_write: () => {
                    sinkWrites += 1;
                    return 0;
                },
                evb_host_sink_read: () => -1,
                evb_host_random_fill: () => -1,
            },
        });
        memory = instance.exports.memory as WebAssembly.Memory;
        const alloc = instance.exports.evb_pdf_page_ops_alloc as (len: number) => number;
        const free = instance.exports.evb_pdf_page_ops_free as (ptr: number, len: number) => void;
        const run = instance.exports.evb_pdf_page_ops_run as (ptr: number, len: number) => number;
        const errorPtr = instance.exports.evb_pdf_page_ops_error_ptr as () => number;
        const errorLen = instance.exports.evb_pdf_page_ops_error_len as () => number;
        const {FILE_REQUEST_HEADER, OPERATION_CODES, REQUEST_MAGIC, REQUEST_VERSION_FILES, U32_BYTES} = await import(
            '@contracts/browserPageOpsWasm.generated'
        );
        const req = new Uint8Array(FILE_REQUEST_HEADER.bytes + U32_BYTES);
        req.set(new TextEncoder().encode(REQUEST_MAGIC), FILE_REQUEST_HEADER.magic);
        const view = new DataView(req.buffer);
        view.setUint32(FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES, true);
        view.setUint32(FILE_REQUEST_HEADER.operation, OPERATION_CODES.extractPages, true);
        view.setUint32(FILE_REQUEST_HEADER.sourceCount, 1, true);
        view.setUint32(FILE_REQUEST_HEADER.afterPage, 0, true);
        view.setUint32(FILE_REQUEST_HEADER.pageCount, 1, true);
        view.setUint32(FILE_REQUEST_HEADER.bytes, 1, true);
        const ptr = alloc(req.byteLength);
        new Uint8Array(memory.buffer, ptr >>> 0, req.byteLength).set(req);
        const code = run(ptr, req.byteLength);
        const errText = new TextDecoder().decode(new Uint8Array(memory.buffer, errorPtr() >>> 0, errorLen() >>> 0));
        free(ptr, req.byteLength);
        expect(code).not.toBe(0);
        expect(sinkWrites).toBe(0);
        expect(JSON.parse(errText)).toMatchObject({code: 'native-failure'});
    }, TIMEOUT_MS);
});
