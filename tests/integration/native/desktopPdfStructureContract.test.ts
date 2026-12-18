import { execFileSync, spawnSync } from 'node:child_process';
import { access, mkdtemp, readFile, readdir, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { decodePDFRawStream, PDFArray, PDFDocument, PDFRawStream, StandardFonts, rgb } from 'pdf-lib';
import { afterAll, afterEach, describe, expect, it } from 'vitest';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { verifyPdfStructureStrict } from '@electron/features/page-ops/main/pdfStructure';
import { getPdfPageCount } from '@electron/pdf/pdfPageCount';

const TIMEOUT_MS = 120_000;

async function createMultiPagePdf(filePath: string, pageCount: number, sizes?: Array<[number, number]>) {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    for (let i = 0; i < pageCount; i += 1) {
        const [width, height] = sizes?.[i] ?? [612, 792];
        const page = document.addPage([width, height]);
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

async function readPages(filePath: string) {
    const pdf = await PDFDocument.load(await readFile(filePath));
    return pdf.getPages().map((page) => {
        const contents = page.node.Contents();
        const streams = contents instanceof PDFArray ? contents.asArray().map((ref) => pdf.context.lookup(ref)) : [contents];
        const content = streams
            .map((stream) => {
                if (!(stream instanceof PDFRawStream)) {
                    throw new Error('Expected a page content stream in the PDF fixture');
                }
                return Buffer.from(decodePDFRawStream(stream).decode()).toString('latin1');
            })
            .join(' ')
            .trim()
            .replace(/\s+/gu, ' ');
        return { size: page.getSize(), content };
    });
}

function hasExternalQpdf() {
    const probe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    return probe.error === undefined && probe.status === 0;
}

function checkWithExternalQpdf(filePath: string) {
    if (!hasExternalQpdf()) {
        return;
    }
    const check = spawnSync('qpdf', ['--check', filePath], { encoding: 'utf8' });
    expect(check.status, check.stderr + check.stdout).toBe(0);
}

describe('desktop evb-engine PDF structure contract', () => {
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
        await shutdownDesktopEngine();
    });

    it(
        'enforces object inspection, strict duplicate-key refusal, corrupt-input recovery, and damaged-xref warnings',
        async () => {
            tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-structure-contract-'));
            const unicodeInput = join(tempRoot, '日本語 файл with spaces.pdf');
            await createMultiPagePdf(unicodeInput, 3);

            // Object inspection resolves valid indirect refs and rejects missing refs.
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
            const inspectValid = await runDesktopEngine(
                { kind: 'pdf-structure', options: { kind: 'inspect', objects: ['1 0 R', '4 0 R'] } },
                [binaryStreamPdf],
            );
            expect(inspectValid.report).toEqual({ pageCount: 1, warnings: [] });
            await expect(
                runDesktopEngine(
                    { kind: 'pdf-structure', options: { kind: 'inspect', objects: ['99 0 R'] } },
                    [binaryStreamPdf],
                ),
            ).rejects.toThrow(/missing/iu);

            // Strict conformance rejects duplicate dictionary keys.
            const duplicateDatesFixture = resolve('native/pdf-page-ops/tests/fixtures/page-engine/duplicate-info-dates.pdf');
            await expect(
                runDesktopEngine(
                    { kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 1 } },
                    [duplicateDatesFixture],
                ),
            ).rejects.toThrow(/duplicate dictionary key/u);

            // Corrupt input triggers a clean error without writing output or poisoning the warm engine process.
            const corruptPath = join(tempRoot, 'corrupt.pdf');
            const refusedOutput = join(tempRoot, 'refused.pdf');
            await writeFile(corruptPath, Buffer.from('%PDF-1.4\nnot-a-valid-pdf\n', 'ascii'));
            await expect(
                runDesktopEngine(
                    { kind: 'pdf-structure', options: { kind: 'rewrite' } },
                    [corruptPath],
                    { outputPath: refusedOutput },
                ),
            ).rejects.toThrow();
            await expect(access(refusedOutput)).rejects.toMatchObject({ code: 'ENOENT' });
            expect((await readdir(tempRoot)).sort()).toEqual(['binary-stream.pdf', 'corrupt.pdf', '日本語 файл with spaces.pdf'].sort());

            // Subsequent command on the warm engine process succeeds cleanly.
            expect(await getPdfPageCount(unicodeInput)).toBe(3);

            // Preserve damaged-xref recovery warnings and produce a clean repaired PDF.
            const rawBytes = await readFile(unicodeInput);
            const damagedPath = join(tempRoot, 'damaged-xref.pdf');
            const repairedPath = join(tempRoot, 'repaired.pdf');
            const damagedBytes = Buffer.from(rawBytes.toString('latin1').replace(/startxref\s+\d+/u, 'startxref\n1'), 'latin1');
            await writeFile(damagedPath, damagedBytes);
            const repairedResult = await runDesktopEngine(
                { kind: 'pdf-structure', options: { kind: 'rewrite' } },
                [damagedPath],
                { outputPath: repairedPath },
            );
            expect(repairedResult.output).toBe(repairedPath);
            expect(repairedResult.report.pageCount).toBe(3);
            expect(repairedResult.report.warnings).toEqual(expect.arrayContaining([expect.stringMatching(/damaged/iu)]));
            expect(await getPdfPageCount(repairedPath)).toBe(3);
            await expect(verifyPdfStructureStrict(repairedPath)).resolves.toBeUndefined();
            checkWithExternalQpdf(repairedPath);

            // Canceling a rewrite leaves an existing destination intact and subsequent rewrites succeed cleanly.
            const destinationPath = join(tempRoot, 'existing-destination.pdf');
            await writeFile(destinationPath, 'Previously published PDF');
            const controller = new AbortController();
            const cancelReason = new Error('Canceled rewrite before publish');
            controller.abort(cancelReason);
            await expect(
                runDesktopEngine(
                    { kind: 'pdf-structure', options: { kind: 'rewrite' } },
                    [unicodeInput],
                    { outputPath: destinationPath, signal: controller.signal },
                ),
            ).rejects.toBe(cancelReason);
            expect(await readFile(destinationPath, 'utf8')).toBe('Previously published PDF');
            await runDesktopEngine(
                { kind: 'pdf-structure', options: { kind: 'rewrite' } },
                [unicodeInput],
                { outputPath: destinationPath },
            );
            expect(await getPdfPageCount(destinationPath)).toBe(3);
        },
        TIMEOUT_MS,
    );

    it.runIf(process.platform !== 'win32')('preserves line breaks in a source path and its symlink without opening a space-named sibling', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-structure-path-'));
        const input = join(tempRoot, 'source\nname.pdf');
        const link = join(tempRoot, 'link\nsource.pdf');
        await createMultiPagePdf(input, 1, [[410, 592]]);
        await createMultiPagePdf(join(tempRoot, 'source name.pdf'), 2);
        await symlink(input, link);
        const expected = await readPages(input);
        for (const [index, source] of [input, link].entries()) {
            const outputPath = join(tempRoot, `output-${index}.pdf`);
            await runDesktopEngine(
                {
                    kind: 'pdf-structure',
                    options: { kind: 'assemble-pages', primary: 0, selections: [{ input: 0, range: null }], coalesce: false },
                },
                [source],
                { outputPath },
            );
            expect(await readPages(outputPath)).toEqual(expected);
            checkWithExternalQpdf(outputPath);
        }
    });

    it(
        'matches external qpdf page-subset oracle on Unicode paths and preserves multi-file assembly ordering',
        async () => {
            tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-structure-pages-'));
            const inputPath = join(tempRoot, '日本語 файл with spaces.pdf');
            const outputPath = join(tempRoot, 'out 子セット.pdf');
            const oraclePath = join(tempRoot, 'oracle-subset.pdf');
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

            await runDesktopEngine(
                {
                    kind: 'pdf-structure',
                    options: {
                        kind: 'assemble-pages',
                        primary: 0,
                        selections: [{ input: 0, range: '3,1' }],
                        coalesce: false,
                    },
                },
                [inputPath],
                { outputPath },
            );

            const primaryPages = await readPages(inputPath);
            const secondaryPages = await readPages(otherPath);
            const outputPages = await readPages(outputPath);
            expect(outputPages).toEqual([primaryPages[2], primaryPages[0]]);
            await expect(verifyPdfStructureStrict(outputPath)).resolves.toBeUndefined();
            checkWithExternalQpdf(outputPath);

            if (hasExternalQpdf()) {
                execFileSync('qpdf', [inputPath, '--pages', inputPath, '3,1', '--', oraclePath], { encoding: 'utf8' });
                expect(outputPages).toEqual(await readPages(oraclePath));
            }

            await runDesktopEngine(
                {
                    kind: 'pdf-structure',
                    options: {
                        kind: 'assemble-pages',
                        primary: 0,
                        selections: [
                            { input: 1, range: '2' },
                            { input: 0, range: '2' },
                            { input: 1, range: '1' },
                        ],
                        coalesce: true,
                    },
                },
                [inputPath, otherPath],
                { outputPath: assembledPath },
            );
            expect(await readPages(assembledPath)).toEqual([secondaryPages[1], primaryPages[1], secondaryPages[0]]);
            await expect(verifyPdfStructureStrict(assembledPath)).resolves.toBeUndefined();
            checkWithExternalQpdf(assembledPath);
        },
        TIMEOUT_MS,
    );
});
