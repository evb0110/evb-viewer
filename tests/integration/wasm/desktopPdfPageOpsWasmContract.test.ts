import {access, mkdtemp, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {afterAll, afterEach, describe, expect, it} from 'vitest';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {shutdownQpdfWasmWorkers} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {createMultiPagePdf, runQpdf, TIMEOUT_MS} from '../pdfPageOpsWasmFixture';
import {loadStagedWasmFixture, resolvePinnedWasmGlue} from '../stagedWasmFixture';

// Inputs: staged PageOps WASM and receipt, and pinned qpdf WASM and glue.
describe('desktop PageOps WASM contract', () => {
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

    it(
        'runs page-structure edits, queries, decrypt, print-layout, and text-box-appearance via WASM',
        async () => {
            tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-page-ops-wasm-'));
            const {path: wasmPath} = loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm');
            loadStagedWasmFixture('public/wasm/evb-qpdf.wasm');
            resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs');
            expect(resolveNativePageOpsPath()).toBe(wasmPath);

            const pdfA = join(tempRoot, 'a.pdf');
            const pdfB = join(tempRoot, 'b.pdf');
            await createMultiPagePdf(pdfA, 3, [
                [612, 792],
                [500, 700],
                [400, 600],
            ]);
            await createMultiPagePdf(pdfB, 2);

            // delete-pages with output aliasing input
            const pagesFile = join(tempRoot, 'delete.txt');
            await writeFile(pagesFile, '2\n', 'utf8');
            await runNativeToolCommand(wasmPath, ['delete-pages', '--input', pdfA, '--output', pdfA, '--pages-file', pagesFile]);
            expect((await PDFDocument.load(await readFile(pdfA))).getPageCount()).toBe(2);
            await runQpdf({command: 'check', inputPath: pdfA});

            // merge-pages
            const merged = join(tempRoot, 'merged.pdf');
            await runNativeToolCommand(wasmPath, ['merge-pages', '--input', pdfA, '--source', pdfB, '--output', merged]);
            expect((await PDFDocument.load(await readFile(merged))).getPageCount()).toBe(4);

            // page-geometry
            const geomRes = await runNativeToolCommand(wasmPath, ['page-geometry', '--input', merged, '--page', '2']);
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
            await runNativeToolCommand(wasmPath, ['page-sizes', '--input', merged, '--output', sizesPath, '--metadata-only']);
            const sizeLines = (await readFile(sizesPath, 'utf8'))
                .trim()
                .split('\n')
                .map((line) => JSON.parse(line));
            expect(sizeLines[0]).toMatchObject({
                format: 'evb-pdf-page-sizes',
                pageCount: 4,
                dominantImageAnalysis: 'unavailable',
            });

            // read-document-catalog & pdf-conformance & append-admission
            const catalogRes = await runNativeToolCommand(wasmPath, ['read-document-catalog', '--input', merged]);
            expect(JSON.parse(catalogRes.stdout)).toMatchObject({
                bookmarks: [],
                pageLabels: [],
            });

            const confRes = await runNativeToolCommand(wasmPath, ['pdf-conformance', '--input', merged]);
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

            const admRes = await runNativeToolCommand(wasmPath, ['append-admission', '--input', merged]);
            expect(JSON.parse(admRes.stdout)).toEqual({
                verdict: 'appendable',
                reason: null,
            });

            // parse-annotations & annotation-index & embedded-shape-index
            const parseOut = join(tempRoot, 'annots.jsonl');
            await runNativeToolCommand(wasmPath, [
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
            await runNativeToolCommand(wasmPath, ['annotation-index', '--input', merged, '--output', indexOut]);
            expect(JSON.parse((await readFile(indexOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

            const shapesOut = join(tempRoot, 'shapes.jsonl');
            await runNativeToolCommand(wasmPath, ['embedded-shape-index', '--input', merged, '--output', shapesOut]);
            expect(JSON.parse((await readFile(shapesOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

            // decrypt plain -> outcome 'opened', no output PDF created
            const plainDecrypted = join(tempRoot, 'plain-decrypted.pdf');
            await runNativeToolCommand(wasmPath, ['decrypt', '--input', merged, '--output', plainDecrypted]);
            await expect(access(plainDecrypted)).rejects.toMatchObject({code: 'ENOENT'});
            expect(JSON.parse(await readFile(`${plainDecrypted}.decrypt.json`, 'utf8'))).toMatchObject({
                outcome: 'opened',
                wasEncrypted: false,
            });

            // decrypt encrypted -> outcome 'rewritten' with valid decrypted PDF
            const encryptedPath = join(tempRoot, 'encrypted.pdf');
            await runQpdf({
                command: 'fixture-encrypt',
                userPassword: 'secret123',
                ownerPassword: 'owner456',
                revision: 6,
                inputPath: merged,
                outputPath: encryptedPath,
            });
            const passwordFile = join(tempRoot, 'pw.txt');
            await writeFile(passwordFile, 'secret123\n', 'utf8');
            const decryptedOut = join(tempRoot, 'decrypted.pdf');
            await runNativeToolCommand(wasmPath, [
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
            const autoRes = await runNativeToolCommand(wasmPath, [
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
            const facingRes = await runNativeToolCommand(wasmPath, [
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
            await writeFile(
                tbaReq,
                JSON.stringify({
                    page: {
                        view: [0, 0, 612, 792],
                        rotation: 0,
                        userUnit: 1,
                    },
                    textBoxes: [
                        {
                            textBox: {
                                pageIndex: 0,
                                stableKey: 'wasm-tba-1',
                                text: 'Hello WASM',
                                rect: [60, 680, 260, 740],
                                fontSize: 14,
                                color: [17, 34, 51],
                                rotation: 0,
                            },
                        },
                    ],
                }),
                'utf8',
            );
            await runNativeToolCommand(wasmPath, [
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
        },
        TIMEOUT_MS,
    );
});
