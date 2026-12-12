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
import {
    join,
} from 'node:path';
import {
    afterAll,
    afterEach,
    beforeAll,
    describe,
    expect,
    it,
} from 'vitest';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import {
    QPDF_SUCCESS_EXIT_CODES,
} from '@pdf-core/qpdfCommands';
import { validateDocumentSaveStagingFile } from '@electron/features/documents/main/fingerprintFileWithUtilityProcess';
import {
    validatePdfFile,
    validatePdfFileForOpening,
    validatePdfFileForSave,
} from '@electron/features/documents/main/pdfConformance';
import { analyzePdfConformancePath } from '@electron/features/documents/main/pdfConformancePathAnalysis';
import { optimizePdfForSave } from '@electron/features/documents/main/pdfSaveAsOptimization';
import {
    verifyPdfStructureStrict,
} from '@electron/features/page-ops/main/qpdf';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import type { TDesktopPageOpsMutations } from '@contracts/desktopPdfPageOps';
import {
    resolveDesktopQpdfPath,
    runDesktopQpdfWasm,
    shutdownQpdfWasmWorkers,
} from '@electron/native-tools/qpdfWasmWorkerClient';
import { rewritePdfWithQpdf } from '@electron/pdf/pdfAppendBase';
import { getPdfPageCount } from '@electron/pdf/pdfPageCount';

const TIMEOUT_MS = 120_000;
const SINGLE_STREAM_OVER_2GIB_BYTES = 2_254_857_830; // ~2.1 GiB (> 2^31 - 1)
let uninstallPageOpsQpdfLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
});

afterAll(async () => {
    await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});

/**
 * Creates a sparse PDF containing a single stream larger than 2 GiB (> 2^31 - 1).
 * Uses a sparse hole so negligible disk blocks are allocated while exercising
 * real 64-bit file offsets and wasm32's 32-bit `std::string` stream limit.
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

describe('desktop evb-qpdf.wasm integration', () => {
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
        shutdownQpdfWasmWorkers();
        shutdownPdfPageOpsWorkers();
    });

    it('passes open, annotate, save (with all verification gates), and reopen on a 2.1 GiB single-stream PDF while failing closed on optimize/repair without truncation', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-qpdf-2gib-stream-'));
        const pdfPath = join(tempRoot, 'single-stream-2.1gib.pdf');
        const originalBytes = await createSparseSingleStreamOver2GibPdf(pdfPath, SINGLE_STREAM_OVER_2GIB_BYTES);
        expect(originalBytes).toBeGreaterThan(2_147_483_647);

        const pageOpsPath = resolveNativePageOpsPath();
        expect(pageOpsPath).not.toBeNull();

        // 1. Open gate: validatePdfFileForOpening succeeds cleanly.
        const openValidation = await validatePdfFileForOpening(pdfPath);
        expect(openValidation.isValid).toBe(true);
        expect(await getPdfPageCount(pdfPath)).toBe(1);

        // 2. Annotate & Save: append a FreeText annotation via evb-pdf-page-ops.wasm.
        const expectedAnnotationText = 'Saved annotation on 2.1 GiB single-stream PDF';
        const mutations = { freeTextNotes: [{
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
        }] } as TDesktopPageOpsMutations;

        await runDesktopPageOpsWasm(pageOpsPath!, {
            kind: 'saveMutations',
            inputPath: pdfPath,
            outputPath: pdfPath,
            mutations,
            modifiedAt: 'D:20261127120000Z',
            mode: 'in-place',
        }, { timeoutMs: TIMEOUT_MS });

        const savedStat = await stat(pdfPath);
        expect(savedStat.size).toBeGreaterThan(originalBytes);

        // 3. ALL Save verification gates MUST pass cleanly (routing cleanly to
        //    evb-pdf-page-ops.wasm structural verification where evb-qpdf.wasm
        //    hits wasm32's 32-bit single-stream limit), and reopen parse must read
        //    back the persisted annotation with zero truncation.
        const parsedSidecarPath = join(tempRoot, 'parsed-annotations.ndjson');
        const [saveValidation, fullValidation, , stagingValidation] = await Promise.all([
            validatePdfFileForSave(pdfPath),
            validatePdfFile(pdfPath),
            verifyPdfStructureStrict(pdfPath),
            validateDocumentSaveStagingFile(
                {
                    type: 'validate',
                    sourcePath: pdfPath,
                    expectedBytes: savedStat.size,
                    validationBinary: resolveDesktopQpdfPath(),
                    changedObjectRefs: ['1 0 R'],
                },
                { timeoutMs: TIMEOUT_MS },
            ),
            runDesktopPageOpsWasm(
                pageOpsPath!,
                {
                    kind: 'parseAnnotations',
                    inputPath: pdfPath,
                    outputPath: parsedSidecarPath,
                    modifiedAt: 'D:20261127120000Z',
                },
                { timeoutMs: TIMEOUT_MS },
            ),
        ]);
        expect(saveValidation.isValid).toBe(true);
        expect(fullValidation.isValid).toBe(true);
        expect(stagingValidation.bytes).toBe(savedStat.size);

        const parsedText = await readFile(parsedSidecarPath, 'utf8');
        expect(parsedText).toContain(expectedAnnotationText);
        expect((await stat(pdfPath)).size).toBe(savedStat.size);

        // 5-7. Independent fail-closed repair, capped-stderr, optimize, and
        //      corrupt-xref conformance checks run concurrently against read-only
        //      inputs and disjoint non-published output paths.
        const repairOutputPath = join(tempRoot, 'repaired-should-not-exist.pdf');
        const cappedRepairOutputPath = join(tempRoot, 'repaired-capped-stderr.pdf');
        const corrupt2GibPath = join(tempRoot, 'corrupt-2.1gib.pdf');
        const captureError = async (operation: () => Promise<unknown>): Promise<unknown> => {
            try {
                await operation();
                return undefined;
            } catch (error) {
                return error;
            }
        };
        const [repairError, cappedError, optimizeError, conformanceError] = await Promise.all([
            captureError(() => rewritePdfWithQpdf(pdfPath, repairOutputPath)),
            captureError(() =>
                runDesktopQpdfWasm(
                    {
                        command: 'default-rewrite',
                        warningExitZero: true,
                        inputPath: pdfPath,
                        outputPath: cappedRepairOutputPath,
                    },
                    {
                        timeoutMs: TIMEOUT_MS,
                        allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                        maxStderrBytes: 16,
                        commandLabel: 'qpdf(test-capped-stderr-too-large)',
                    },
                ),
            ),
            captureError(() =>
                optimizePdfForSave(pdfPath, {
                    force: true,
                    skipSemanticPreflight: true,
                    label: 'qpdf(test-optimize-2gib)',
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
        expect((repairError as { code: string }).code).toBe('too-large');
        await expect(access(repairOutputPath)).rejects.toMatchObject({ code: 'ENOENT' });

        expect(hasNativeErrorCode(cappedError)).toBe(true);
        expect((cappedError as { code: string }).code).toBe('too-large');
        await expect(access(cappedRepairOutputPath)).rejects.toMatchObject({ code: 'ENOENT' });

        expect(hasNativeErrorCode(optimizeError)).toBe(true);
        expect((optimizeError as { code: string }).code).toBe('too-large');
        expect((await stat(pdfPath)).size).toBe(savedStat.size);

        expect(conformanceError).toMatchObject({ code: 'structural-output-too-large' });

        // Confirm no orphan staging temp files remain in tempRoot.
        const leftovers = (await readdir(tempRoot)).filter(name => name.includes('.evb-wasm-'));
        expect(leftovers).toEqual([]);
    }, 180_000);
});
