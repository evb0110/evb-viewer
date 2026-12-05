import {execFileSync} from 'node:child_process';
import {access, mkdtemp, readFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {requirePageIndex} from '@contracts/pageNumbers';
import {afterAll, afterEach, describe, expect, it} from 'vitest';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {shutdownQpdfWasmWorkers} from '@electron/native-tools/qpdfWasmWorkerClient';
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
            await runDesktopPageOpsWasm(wasmPath, {kind: 'deletePages', inputPath: pdfA, outputPath: pdfA, pages: [2]});
            expect((await PDFDocument.load(await readFile(pdfA))).getPageCount()).toBe(2);
            await runQpdf({command: 'check', inputPath: pdfA});

            // merge-pages
            const merged = join(tempRoot, 'merged.pdf');
            await runDesktopPageOpsWasm(wasmPath, {kind: 'mergePages', inputPath: pdfA, sourcePaths: [pdfB], outputPath: merged});
            expect((await PDFDocument.load(await readFile(merged))).getPageCount()).toBe(4);

            // page-geometry
            const geom = await runDesktopPageOpsWasm(wasmPath, {kind: 'pageGeometry', inputPath: merged, pageNumber: 2});
            expect(geom.mediaBox.width).toBe(400);
            expect(geom.mediaBox.height).toBe(600);

            // page-sizes --metadata-only
            const sizesPath = join(tempRoot, 'sizes.jsonl');
            await runDesktopPageOpsWasm(wasmPath, {kind: 'pageSizes', inputPath: merged, outputPath: sizesPath, metadataOnly: true});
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
            const catalogRes = await runDesktopPageOpsWasm(wasmPath, {kind: 'readCatalog', inputPath: merged});
            expect(catalogRes).toMatchObject({
                bookmarks: [],
                pageLabels: [],
            });

            const confRes = await runDesktopPageOpsWasm(wasmPath, {kind: 'conformance', inputPath: merged});
            expect(confRes).toEqual({
                isSigned: false,
                isEncrypted: false,
                isTagged: false,
                hasAcroForm: false,
                hasXfa: false,
                needsRendering: false,
                pdfaLevel: null,
                pdfaMetadataReason: 'absent',
            });

            const admRes = await runDesktopPageOpsWasm(wasmPath, {kind: 'appendAdmission', inputPath: merged});
            expect(admRes).toEqual({
                verdict: 'appendable',
                reason: null,
            });

            // parse-annotations & annotation-index & embedded-shape-index
            const parseOut = join(tempRoot, 'annots.jsonl');
            await runDesktopPageOpsWasm(wasmPath, {
                kind: 'parseAnnotations',
                inputPath: merged,
                outputPath: parseOut,
                modifiedAt: 'D:20260101000000Z',
            });
            expect(JSON.parse((await readFile(parseOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

            const indexOut = join(tempRoot, 'index.jsonl');
            await runDesktopPageOpsWasm(wasmPath, {kind: 'annotationNameIndex', inputPath: merged, outputPath: indexOut});
            expect(JSON.parse((await readFile(indexOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

            const shapesOut = join(tempRoot, 'shapes.jsonl');
            await runDesktopPageOpsWasm(wasmPath, {kind: 'embeddedShapeIndex', inputPath: merged, outputPath: shapesOut});
            expect(JSON.parse((await readFile(shapesOut, 'utf8')).split('\n')[0]!)).toMatchObject({pageCount: 4});

            // decrypt plain -> outcome 'opened', no output PDF created
            const plainDecrypted = join(tempRoot, 'plain-decrypted.pdf');
            const plain = await runDesktopPageOpsWasm(wasmPath, {kind: 'decrypt', inputPath: merged, outputPath: plainDecrypted});
            await expect(access(plainDecrypted)).rejects.toMatchObject({code: 'ENOENT'});
            expect(plain).toMatchObject({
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
            const decryptedOut = join(tempRoot, 'decrypted.pdf');
            const encryptedBytes = await readFile(encryptedPath);
            await expect(
                runDesktopPageOpsWasm(wasmPath, {
                    kind: 'decrypt',
                    inputPath: encryptedPath,
                    outputPath: decryptedOut,
                    passwordBytes: new TextEncoder().encode('wrong'),
                }),
            ).rejects.toMatchObject({code: 'needs-password'});
            await expect(access(decryptedOut)).rejects.toMatchObject({code: 'ENOENT'});
            const rewritten = await runDesktopPageOpsWasm(wasmPath, {
                kind: 'decrypt',
                inputPath: encryptedPath,
                outputPath: decryptedOut,
                passwordBytes: new TextEncoder().encode('secret123'),
            });
            await expect(readFile(encryptedPath)).resolves.toEqual(encryptedBytes);
            expect(rewritten).toMatchObject({
                outcome: 'rewritten',
                wasEncrypted: true,
            });
            expect((await PDFDocument.load(await readFile(decryptedOut))).getPageCount()).toBe(4);
            const oracle = join(tempRoot, 'native-qpdf-decrypted.pdf');
            execFileSync('qpdf', ['--password=secret123', '--decrypt', encryptedPath, oracle]);
            execFileSync('qpdf', ['--check', decryptedOut]);
            expect(execFileSync('pdftotext', [decryptedOut, '-'])).toEqual(execFileSync('pdftotext', [oracle, '-']));
            const sizesOf = async (path: string) => (await PDFDocument.load(await readFile(path))).getPages().map((page) => page.getSize());
            await expect(sizesOf(decryptedOut)).resolves.toEqual(await sizesOf(oracle));

            // print-layout: single+auto on clean PDF writes no output and emits an empty JSON report;
            // facing writes 2 spread sheets and emits a valid JSON report
            const autoOut = join(tempRoot, 'print-auto.pdf');
            const autoRes = await runDesktopPageOpsWasm(wasmPath, {
                kind: 'printLayout',
                inputPath: merged,
                outputPath: autoOut,
                viewMode: 'single',
                orientation: 'auto',
            });
            expect(autoRes.written).toBe(false);
            await expect(access(autoOut)).rejects.toMatchObject({code: 'ENOENT'});
            expect(autoRes.report).toEqual({
                omittedAnnotationCount: 0,
                warnings: [],
            });

            const facingOut = join(tempRoot, 'print-facing.pdf');
            const facingRes = await runDesktopPageOpsWasm(wasmPath, {
                kind: 'printLayout',
                inputPath: merged,
                outputPath: facingOut,
                viewMode: 'facing',
                orientation: 'landscape',
            });
            expect(facingRes.written).toBe(true);
            expect((await PDFDocument.load(await readFile(facingOut))).getPageCount()).toBe(2);
            expect(facingRes.report).toEqual({
                omittedAnnotationCount: 0,
                warnings: [],
            });

            // text-box-appearance
            const {pdfBytes, metadata} = await runDesktopPageOpsWasm(wasmPath, {
                kind: 'textBoxAppearance',
                request: {
                    page: {
                        view: [0, 0, 612, 792],
                        rotation: 0,
                        userUnit: 1,
                    },
                    textBoxes: [
                        {
                            textBox: {
                                pageIndex: requirePageIndex(0),
                                stableKey: 'wasm-tba-1',
                                text: 'Hello WASM',
                                rect: [60, 680, 260, 740],
                                fontSize: 14,
                                color: [17, 34, 51],
                                rotation: 0,
                            },
                        },
                    ],
                },
            });
            expect((await PDFDocument.load(pdfBytes)).getPageCount()).toBe(1);
            expect(metadata.textBoxes).toHaveLength(1);
        },
        TIMEOUT_MS,
    );
});
