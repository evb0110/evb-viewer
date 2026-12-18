import {
    access,
    mkdtemp,
    open,
    readdir,
    readFile,
    rm,
    stat,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
    afterAll,
    afterEach,
    describe,
    expect,
    it,
} from 'vitest';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { requirePageIndex } from '@contracts/pageNumbers';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import {
    validatePdfFile,
    validatePdfFileForOpening,
    validatePdfFileForSave,
} from '@electron/features/documents/main/pdfConformance';
import { analyzePdfConformancePath } from '@electron/features/documents/main/pdfConformancePathAnalysis';
import { optimizePdfForSave } from '@electron/features/documents/main/pdfSaveAsOptimization';
import { verifyPdfStructureStrict } from '@electron/features/page-ops/main/pdfStructure';
import { rewritePdf } from '@electron/pdf/pdfAppendBase';
import { getPdfPageCount } from '@electron/pdf/pdfPageCount';

const SINGLE_STREAM_OVER_2GIB_BYTES = 2_254_857_830; // ~2.1 GiB (> 2^31 - 1)

/**
 * Creates a sparse PDF containing a single stream larger than 2 GiB (> 2^31 - 1).
 * Uses a sparse hole so negligible disk blocks are allocated while exercising
 * real 64-bit file offsets and range-backed structural checks vs oversized rewrite refusals.
 */
async function createSparseSingleStreamOver2GibPdf(
    filePath: string,
    payloadBytes: number,
    options: { corruptXref?: boolean } = {},
) {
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
        await writeAtCursor(
            enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>\nendobj\n'),
        );

        offsets[4] = pos;
        await writeAtCursor(enc(`4 0 obj\n<< /Length ${payloadBytes} >>\nstream\n`));
        pos += payloadBytes - 1;
        await writeAtCursor(Buffer.from([0x20]));
        await writeAtCursor(enc('\nendstream\nendobj\n'));

        const xrefStart = options.corruptXref ? 1 : pos;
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
 * Builds a PDF with unreferenced sparse streams, each under 1 GiB, to exercise
 * 2/4/10 GiB file offsets and 64-bit `/Type /XRef` streams independently of any single stream limit.
 */
async function createMultiStreamSparsePdf(filePath: string, payloadBytes: number) {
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
        await writeAtCursor(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>\nendobj\n'));

        for (let remaining = payloadBytes; remaining > 0;) {
            const length = Math.min(remaining, 900 * 1024 * 1024);
            const object = offsets.length;
            offsets.push(pos);
            await writeAtCursor(enc(`${object} 0 obj\n<< /Length ${length} >>\nstream\n`));
            pos += length;
            await writeAtCursor(enc('\nendstream\nendobj\n'));
            remaining -= length;
        }

        const xrefStart = pos;
        if (xrefStart >= 10_000_000_000) {
            const object = offsets.length;
            offsets.push(xrefStart);
            const entries = Buffer.alloc(offsets.length * 11);
            entries.writeUInt16BE(65535, 9);
            for (const [index, offset] of offsets.entries()) {
                if (index > 0) {
                    entries[index * 11] = 1;
                    entries.writeBigUInt64BE(BigInt(offset), index * 11 + 1);
                }
            }
            await writeAtCursor(
                enc(
                    `${object} 0 obj\n<< /Type /XRef /Size ${offsets.length} /Root 1 0 R /W [1 8 2] /Length ${entries.length} >>\nstream\n`,
                ),
            );
            await writeAtCursor(entries);
            await writeAtCursor(enc(`\nendstream\nendobj\nstartxref\n${xrefStart}\n%%EOF\n`));
            return pos;
        }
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

describe('desktop evb-engine large sparse PDF integration', () => {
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

    it('passes open, annotate, save (with all verification and inspect gates), and reopen on a 2.1 GiB single-stream PDF while failing closed on optimize/repair without truncation', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-engine-2gib-stream-'));
        const pdfPath = join(tempRoot, 'single-stream-2.1gib.pdf');
        const originalBytes = await createSparseSingleStreamOver2GibPdf(pdfPath, SINGLE_STREAM_OVER_2GIB_BYTES);
        expect(originalBytes).toBeGreaterThan(2_147_483_647);

        // 1. Open gate: range-backed validation and page count succeed cleanly.
        const openValidation = await validatePdfFileForOpening(pdfPath);
        expect(openValidation.isValid).toBe(true);
        expect(await getPdfPageCount(pdfPath)).toBe(1);

        // 2. Annotate & Save: append a FreeText annotation via evb-engine.
        const expectedAnnotationText = 'Saved annotation on 2.1 GiB single-stream PDF';
        const mutations = {
            freeTextNotes: [{
                author: 'integration-test',
                color: null,
                createdAt: 1,
                markerRect: {
                    height: 0.08,
                    left: 0.2,
                    top: 0.2,
                    width: 0.3,
                },
                pageIndex: 0,
                stableKey: 'single-stream-2gib:note-1',
                text: expectedAnnotationText,
            }],
        };

        const saved = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'saveMutations',
                    payload: {
                        modifiedAt: 'D:20261127120000Z',
                        mutations,
                    },
                },
            },
            [pdfPath],
            { outputPath: pdfPath },
        );
        expect(saved.output).toBe(pdfPath);
        expect(saved.report.appended).toBe(true);

        const savedStat = await stat(pdfPath);
        expect(savedStat.size).toBeGreaterThan(originalBytes);

        // 3. ALL save verification and object-inspection gates pass via range-backed
        //    validation, and reopen parse reads back the persisted annotation with zero truncation.
        const parsedSidecarPath = join(tempRoot, 'parsed-annotations.ndjson');
        const [saveValidation, fullValidation, inspectValidation, , inspectEngine] = await Promise.all([
            validatePdfFileForSave(pdfPath),
            validatePdfFile(pdfPath),
            validatePdfFile(pdfPath, {}, ['1 0 R']),
            verifyPdfStructureStrict(pdfPath),
            runDesktopEngine(
                { kind: 'pdf-structure', options: { kind: 'inspect', objects: ['1 0 R'] } },
                [pdfPath],
            ),
            runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'parseAnnotationsToSink',
                        payload: 'D:20261127120000Z',
                    },
                },
                [pdfPath],
                { outputPath: parsedSidecarPath },
            ),
        ]);
        expect(saveValidation.isValid).toBe(true);
        expect(fullValidation.isValid).toBe(true);
        expect(inspectValidation.isValid).toBe(true);
        expect(inspectEngine.report).toEqual({ pageCount: 1, warnings: [] });

        const parsedText = await readFile(parsedSidecarPath, 'utf8');
        expect(parsedText).toContain(expectedAnnotationText);
        expect((await stat(pdfPath)).size).toBe(savedStat.size);

        // 4. Independent fail-closed repair, direct rewrite, lossless optimize, and
        //    corrupt-xref conformance checks fail closed with too-large and leave no truncation.
        const repairOutputPath = join(tempRoot, 'repaired-should-not-exist.pdf');
        const directRewriteOutputPath = join(tempRoot, 'direct-rewrite-should-not-exist.pdf');
        const corrupt2GibPath = join(tempRoot, 'corrupt-2.1gib.pdf');
        const captureError = async (operation: () => Promise<unknown>): Promise<unknown> => {
            try {
                await operation();
                return undefined;
            } catch (error) {
                return error;
            }
        };
        const [repairError, directRewriteError, optimizeError, conformanceError] = await Promise.all([
            captureError(() => rewritePdf(pdfPath, repairOutputPath)),
            captureError(() =>
                runDesktopEngine(
                    { kind: 'pdf-structure', options: { kind: 'rewrite' } },
                    [pdfPath],
                    { outputPath: directRewriteOutputPath },
                ),
            ),
            captureError(() =>
                optimizePdfForSave(pdfPath, {
                    force: true,
                    skipSemanticPreflight: true,
                }),
            ),
            captureError(async () => {
                await createSparseSingleStreamOver2GibPdf(corrupt2GibPath, SINGLE_STREAM_OVER_2GIB_BYTES, {
                    corruptXref: true,
                });
                await analyzePdfConformancePath(corrupt2GibPath, {
                    markerEvidence: 'structural-only',
                });
            }),
        ]);

        expect(hasNativeErrorCode(repairError)).toBe(true);
        expect(repairError).toMatchObject({ code: 'too-large' });
        await expect(access(repairOutputPath)).rejects.toMatchObject({ code: 'ENOENT' });

        expect(hasNativeErrorCode(directRewriteError)).toBe(true);
        expect(directRewriteError).toMatchObject({ code: 'too-large' });
        await expect(access(directRewriteOutputPath)).rejects.toMatchObject({ code: 'ENOENT' });

        expect(hasNativeErrorCode(optimizeError)).toBe(true);
        expect(optimizeError).toMatchObject({ code: 'too-large' });
        expect((await stat(pdfPath)).size).toBe(savedStat.size);

        expect(conformanceError).toMatchObject({ code: 'structural-output-too-large' });

        // Confirm no orphan staging temp files remain in tempRoot.
        const leftovers = (await readdir(tempRoot)).filter((name) => name.startsWith('engine-') || name.includes('.evb-'));
        expect(leftovers).toEqual([]);
    }, 180_000);

    it.each([2, 4, 10])('appends and reads a revision beyond %i GiB through evb-engine', async (gib) => {
        tempRoot = await mkdtemp(join(tmpdir(), `evb-engine-${gib}gib-append-`));
        const inputPath = join(tempRoot, `sparse-${gib}gib.pdf`);
        const boundary = gib * 1024 ** 3;
        const length = await createMultiStreamSparsePdf(inputPath, boundary + 64 * 1024);
        expect(length).toBeGreaterThan(boundary);

        const admission = await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'appendAdmission', afterPage: 1 } },
            [inputPath],
        );
        expect(admission.report.data).toMatchObject({
            verdict: 'unverified',
            reason: expect.stringContaining('verified through indexed reader'),
        });

        const title = `Bookmark beyond ${gib} GiB`;
        const reply = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'saveMutationsReported',
                    afterPage: 0,
                    payload: {
                        modifiedAt: 'D:20261001000000Z',
                        mutations: {
                            bookmarks: {
                                totalPages: 1,
                                untitledLabel: 'Untitled',
                                items: [
                                    {
                                        title,
                                        pageIndex: requirePageIndex(0),
                                        pageYRatio: 0.5,
                                        namedDest: null,
                                        bold: false,
                                        italic: false,
                                        color: null,
                                        items: [],
                                    },
                                ],
                            },
                        },
                    },
                },
            },
            [inputPath],
            { outputPath: inputPath },
        );
        expect(reply.output).toBe(inputPath);
        expect(reply.report.appended).toBe(true);
        expect(reply.report.data).toBeDefined();

        const appended = (await stat(inputPath)).size - length;
        expect(appended).toBeGreaterThan(0);
        expect(appended).toBeLessThan(64 * 1024);
        const file = await open(inputPath, 'r');
        try {
            const tail = Buffer.alloc(appended);
            expect((await file.read(tail, 0, appended, length)).bytesRead).toBe(appended);
            expect(tail.toString('latin1')).toMatch(gib === 10 ? /\/Type\s*\/XRef/u : /\nxref\b/u);
        } finally {
            await file.close();
        }

        const catalog = await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'readCatalog' } },
            [inputPath],
        );
        expect(catalog.report.data).toMatchObject({
            bookmarks: [expect.objectContaining({ title })],
        });

        const structure = await runDesktopEngine(
            { kind: 'pdf-structure', options: { kind: 'check' } },
            [inputPath],
        );
        expect(structure.report).toEqual({ pageCount: 1, warnings: [] });
    }, 180_000);
});
