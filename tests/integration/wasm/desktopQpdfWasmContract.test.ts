import {wasmJobTelemetryRing} from '@wasm-runtime/wasmJobTelemetry';
import {access, mkdtemp, readFile, readdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {decodePDFRawStream, PDFArray, PDFDocument, PDFRawStream} from 'pdf-lib';
import {afterAll, afterEach, describe, expect, it} from 'vitest';
import {executeDesktopQpdfCommand, loadQpdfModuleFactory, loadQpdfWasmModule} from '@node-runtime/qpdfWasmRunner';
import {extractQpdfWarnings, QPDF_SUCCESS_EXIT_CODES, type TQpdfCommand} from '@pdf-core/qpdfCommands';
import {runQpdfCommand, verifyPdfStructureStrict} from '@electron/features/page-ops/main/qpdf';
import {runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runDesktopQpdfWasm, shutdownQpdfWasmWorkers} from '@electron/native-tools/qpdfWasmWorkerClient';
import {getPdfPageCount} from '@electron/pdf/pdfPageCount';
import {createMultiPagePdf} from '../pdfPageOpsWasmFixture';
import {loadStagedWasmFixture, resolvePinnedWasmGlue} from '../stagedWasmFixture';

const TIMEOUT_MS = 120_000;

async function readPages(filePath: string) {
    const pdf = await PDFDocument.load(await readFile(filePath));
    return pdf.getPages().map((page) => {
        const contents = page.node.Contents();
        const streams = contents instanceof PDFArray ? contents.asArray().map((ref) => pdf.context.lookup(ref)) : [contents];
        const content = streams
            .map((stream) => {
                if (!(stream instanceof PDFRawStream)) {
                    throw new Error('Expected a page content stream in the qpdf fixture');
                }
                return Buffer.from(decodePDFRawStream(stream).decode()).toString('latin1');
            })
            .join(' ')
            .trim()
            .replace(/\s+/gu, ' ');
        return {size: page.getSize(), content};
    });
}

// Inputs: pinned qpdf WASM and glue, staged PageOps WASM and receipt, and a checked-in PDF.
describe('desktop qpdf WASM contract', () => {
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

    afterAll(async () => {
        await Promise.all([shutdownQpdfWasmWorkers(), shutdownPdfPageOpsWorkers()]);
    });

    it('records qpdf positional reads and writes around a successful rewrite', async () => {
        wasmJobTelemetryRing.clear();
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-qpdf-telemetry-'));
        const inputPath = join(tempRoot, 'PW02b-private.pdf');
        const outputPath = join(tempRoot, 'output.pdf');
        await createMultiPagePdf(inputPath, 2);
        const result = await runDesktopQpdfWasm({command: 'rewrite', inputPath, outputPath});
        expect(result.exitCode).toBe(0);
        expect(result).not.toHaveProperty('telemetry');
        expect(await readPages(outputPath)).toHaveLength(2);
        const [record] = wasmJobTelemetryRing.snapshot();
        // The unbuilt integration lane executes inline without a worker release.
        expect(record).toMatchObject({
            engine: 'qpdf',
            host: 'desktop',
            outcome: 'ok',
            trap: null,
            phases: {
                queueMs: expect.any(Number),
                downloadMs: null,
                compileReadyMs: expect.any(Number),
                instantiateMs: expect.any(Number),
                executeMs: expect.any(Number),
            },
        });
        expect(record?.io?.hostReadCalls).toBeGreaterThan(0);
        expect(record?.io?.hostWriteCalls).toBeGreaterThan(0);
        expect(record?.io?.physicalWriteBytes).toBeGreaterThanOrEqual((await readFile(outputPath)).byteLength);
        expect(JSON.stringify(record)).not.toContain('PW02b-private');
    });

    it(
        'preserves binary inspection output, strict validation and warning exit 3',
        async () => {
            loadStagedWasmFixture('public/wasm/evb-qpdf.wasm');
            resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs');
            const {path: pageOpsPath} = loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm');
            tempRoot = await mkdtemp(join(tmpdir(), 'evb-qpdf-wasm-'));
            const unicodeInput = join(tempRoot, '日本語 файл with spaces.pdf');
            await createMultiPagePdf(unicodeInput, 3);

            // Preserve embedded NULs and exact UTF-8 newlines (matching runNativeCommand's
            // UTF-8 stdout contract without Emscripten line-splitting artifacts).
            const binaryStreamPdf = join(tempRoot, 'binary-stream.pdf');
            const payload = Buffer.from([0x41, 0x00, 0x42, 0x0a, 0x00, 0x43]);
            {
                const enc = (text: string) => Buffer.from(text, 'latin1');
                const chunks: Buffer[] = [];
                let offset = 0;
                const offsets: number[] = [0];
                const push = (chunk: Buffer) => {
                    chunks.push(chunk);
                    offset += chunk.byteLength;
                };
                push(enc('%PDF-1.7\n'));
                offsets[1] = offset;
                push(enc('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'));
                offsets[2] = offset;
                push(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'));
                offsets[3] = offset;
                push(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>\nendobj\n'));
                offsets[4] = offset;
                push(enc(`4 0 obj\n<< /Length ${payload.byteLength} >>\nstream\n`));
                push(payload);
                push(enc('\nendstream\nendobj\n'));
                const xrefPos = offset;
                let xref = `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
                for (let i = 1; i < offsets.length; i += 1) {
                    xref += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
                }
                xref += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefPos}\n%%EOF\n`;
                push(enc(xref));
                await writeFile(binaryStreamPdf, Buffer.concat(chunks));
            }
            const rawStreamResult = await runDesktopQpdfWasm(
                {
                    command: 'inspect',
                    inspect: {kind: 'object', inputPath: binaryStreamPdf, objectNumber: '4', stream: 'raw'},
                },
                {
                    timeoutMs: TIMEOUT_MS,
                    allowedExitCodes: [0],
                    commandLabel: 'qpdf(test-raw-stream-nul)',
                },
            );
            expect(Buffer.from(rawStreamResult.stdout, 'utf8')).toEqual(payload);

            // Strict verification rejects duplicate dictionary keys via both qpdf and page-ops --strict.
            const duplicateDatesFixture = resolve('native/pdf-page-ops/tests/fixtures/page-engine/duplicate-info-dates.pdf');
            await expect(verifyPdfStructureStrict(duplicateDatesFixture)).rejects.toThrow();
            await expect(
                runDesktopPageOpsWasm(
                    pageOpsPath,
                    {kind: 'conformance', inputPath: duplicateDatesFixture, strict: true},
                    {
                        timeoutMs: TIMEOUT_MS,
                    },
                ),
            ).rejects.toThrow(/duplicate dictionary key/u);

            // Corrupt input triggers a clean error without poisoning subsequent commands
            // (fresh Emscripten instance per command).
            const corruptPath = join(tempRoot, 'corrupt.pdf');
            const refusedOutput = join(tempRoot, 'refused.pdf');
            await writeFile(corruptPath, Buffer.from('%PDF-1.4\nnot-a-valid-pdf\n', 'ascii'));
            await expect(
                runDesktopQpdfWasm(
                    {command: 'rewrite', inputPath: corruptPath, outputPath: refusedOutput},
                    {
                        timeoutMs: TIMEOUT_MS,
                        allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                    },
                ),
            ).rejects.toMatchObject({exitCode: 2});
            await expect(access(refusedOutput)).rejects.toMatchObject({code: 'ENOENT'});
            expect((await readdir(tempRoot)).sort()).toEqual(['binary-stream.pdf', 'corrupt.pdf', '日本語 файл with spaces.pdf'].sort());

            // Subsequent command on the same worker pool succeeds cleanly.
            expect(await getPdfPageCount(unicodeInput)).toBe(3);

            // Preserve exit code 3 + warnings when qpdf repairs a damaged xref.
            const rawBytes = await readFile(unicodeInput);
            const damagedPath = join(tempRoot, 'damaged-xref.pdf');
            const repairedPath = join(tempRoot, 'repaired.pdf');
            const damagedBytes = Buffer.from(rawBytes.toString('latin1').replace(/startxref\s+\d+/u, 'startxref\n1'), 'latin1');
            await writeFile(damagedPath, damagedBytes);
            const repairedResult = await runDesktopQpdfWasm(
                {command: 'default-rewrite', inputPath: damagedPath, outputPath: repairedPath},
                {
                    timeoutMs: TIMEOUT_MS,
                    allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                    commandLabel: 'qpdf(test-warning-exit)',
                },
            );
            expect(repairedResult.exitCode).toBe(3);
            expect(extractQpdfWarnings(repairedResult.stderr)).toEqual(expect.arrayContaining([expect.stringMatching(/damaged/u)]));
            expect(await getPdfPageCount(repairedPath)).toBe(3);
        },
        TIMEOUT_MS,
    );

    it(
        'matches incumbent page-subset argv on Unicode paths and preserves ordering across files',
        async () => {
            const {path: wasmPath} = loadStagedWasmFixture('public/wasm/evb-qpdf.wasm');
            const gluePath = resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs');
            tempRoot = await mkdtemp(join(tmpdir(), 'evb-qpdf-page-selection-'));
            const inputPath = join(tempRoot, '日本語 файл with spaces.pdf');
            const outputPath = join(tempRoot, 'out 子セット.pdf');
            const incumbentPath = join(tempRoot, 'incumbent.pdf');
            const otherPath = join(tempRoot, 'other.pdf');
            const assembledPath = join(tempRoot, 'assembled.pdf');
            await createMultiPagePdf(inputPath, 3, [
                [610, 790],
                [620, 790],
                [630, 790],
            ]);
            await createMultiPagePdf(otherPath, 2, [
                [410, 590],
                [420, 590],
            ]);
            const options = {timeoutMs: TIMEOUT_MS, allowedExitCodes: QPDF_SUCCESS_EXIT_CODES};
            const subset = {command: 'page-subset', inputPath, outputPath, range: '3,1'} as const;
            await runQpdfCommand(subset, options);

            const [wasmModule, factory] = await Promise.all([loadQpdfWasmModule(wasmPath), loadQpdfModuleFactory(gluePath)]);
            await executeDesktopQpdfCommand(
                wasmModule,
                async (factoryOptions) => {
                    const instance = await factory(factoryOptions);
                    return {
                        FS: instance.FS,
                        callMain: () => instance.callMain(['/in/0.pdf', '--pages', '/in/0.pdf', '3,1', '--', '/out/0.pdf']),
                    };
                },
                {command: 'default-rewrite', inputPath, outputPath: incumbentPath},
            );
            const primaryPages = await readPages(inputPath);
            const secondaryPages = await readPages(otherPath);
            const outputPages = await readPages(outputPath);
            expect(outputPages).toEqual(await readPages(incumbentPath));
            expect(outputPages).toEqual([primaryPages[2], primaryPages[0]]);
            await expect(verifyPdfStructureStrict(outputPath)).resolves.toBeUndefined();

            await runDesktopQpdfWasm(
                {
                    command: 'assemble-pages',
                    primaryInputPath: inputPath,
                    coalesceContents: true,
                    pages: [
                        {source: 'file', inputPath: otherPath, range: '2'},
                        {source: 'primary', range: '2'},
                        {source: 'file', inputPath: otherPath, range: '1'},
                    ],
                    outputPath: assembledPath,
                },
                options,
            );
            expect(await readPages(assembledPath)).toEqual([secondaryPages[1], primaryPages[1], secondaryPages[0]]);
        },
        TIMEOUT_MS,
    );

    it(
        'returns fresh qpdf memory samples and leaves read-only commands without host outputs',
        async () => {
            loadStagedWasmFixture('public/wasm/evb-qpdf.wasm');
            resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs');
            tempRoot = await mkdtemp(join(tmpdir(), 'evb-qpdf-readonly-'));
            const inputPath = join(tempRoot, 'input.pdf');
            await createMultiPagePdf(inputPath, 1);
            const samples = [
                [{command: 'inspect', inspect: {kind: 'version'}}, /qpdf version/u],
                [{command: 'inspect', inspect: {kind: 'pages', inputPath}}, /page 1:/u],
                [{command: 'inspect', inspect: {kind: 'json', key: 'outlines', inputPath}}, /"outlines"/u],
                [{command: 'inspect', inspect: {kind: 'object', inputPath, objectNumber: '2', generation: '0'}}, /\/Type \/Catalog/u],
                [{command: 'discard', inputPath}, /^$/u],
            ] satisfies Array<[TQpdfCommand, RegExp]>;
            let previousGeneration = 0;
            for (const [command, stdout] of samples) {
                const result = await runDesktopQpdfWasm(command, {cwd: tempRoot, timeoutMs: TIMEOUT_MS});
                expect(result).toMatchObject({exitCode: 0, stdout: expect.stringMatching(stdout), retainedLinearBytes: 0, scope: 'qpdf'});
                expect(result.peakLinearBytes).toBeGreaterThan(0);
                expect(result.generation).toBeGreaterThan(previousGeneration);
                previousGeneration = result.generation;
                expect(await readdir(tempRoot)).toEqual(['input.pdf']);
            }
        },
        TIMEOUT_MS,
    );
});
