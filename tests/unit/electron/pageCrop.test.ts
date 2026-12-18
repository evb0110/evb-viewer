import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument, PDFName } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    runDesktopEngine: vi.fn(),
}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));
vi.mock('@electron/engine', () => ({
    runDesktopEngine: (...args: unknown[]) => mocks.runDesktopEngine(...args),
}));

const { cropPages, removeCropFromPages } = await import('@electron/features/page-ops/main/crop');

async function createPdf(path: string, options?: { inheritedCropBox?: [number, number, number, number] }) {
    const pdfDoc = await PDFDocument.create();
    const page = pdfDoc.addPage([200, 100]);

    if (options?.inheritedCropBox) {
        page.node.Parent()?.set(PDFName.of('CropBox'), pdfDoc.context.obj(options.inheritedCropBox));
    }

    await writeFile(path, await pdfDoc.save());
}

describe('page crop operations', () => {
    let tempDir = '';
    let pdfPath = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        tempDir = await mkdtemp(join(tmpdir(), 'page-crop-test-'));
        pdfPath = join(tempDir, 'sample.pdf');
    });

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('runs native crop through runDesktopEngine without parsing the document in JavaScript', async () => {
        await createPdf(pdfPath);
        let capturedJob: unknown;
        let capturedInputs: unknown;
        mocks.runDesktopEngine.mockImplementation(async (job: unknown, inputs: readonly string[], options?: { outputPath?: string }) => {
            capturedJob = job;
            capturedInputs = inputs;
            await writeFile(options!.outputPath!, '%PDF-1.7\nnative crop');
            return { output: options!.outputPath!, report: { pageCount: 1, bytes: 20, appended: true, data: {} } };
        });
        const loadSpy = vi.spyOn(PDFDocument, 'load');
        let javaScriptParseCount = 0;

        try {
            await cropPages(pdfPath, [1], {
                top: 10,
                bottom: 10,
                left: 10,
                right: 10,
            });
        } finally {
            javaScriptParseCount = loadSpy.mock.calls.length;
            loadSpy.mockRestore();
        }

        expect(javaScriptParseCount).toBe(0);
        expect(capturedInputs).toEqual([pdfPath]);
        expect(capturedJob).toMatchObject({
            kind: 'pdf-operation',
            options: {
                operation: 'saveMutationsReported',
                afterPage: 0,
                payload: {
                    pageCrops: [
                        {
                            pageIndex: 0,
                            top: 10,
                            bottom: 10,
                            left: 10,
                            right: 10,
                        },
                    ],
                },
            },
        });
        await expect(readFile(pdfPath, 'utf8')).resolves.toBe('%PDF-1.7\nnative crop');
    });

    it.each([
        [
            'crop',
            () =>
                cropPages(
                    pdfPath,
                    [1],
                    {
                        top: 1,
                        bottom: 1,
                        left: 1,
                        right: 1,
                    },
                    9,
                ),
        ],
        ['removeCrop', () => removeCropFromPages(pdfPath, [1], 9)],
    ])('wraps engine failures in PdfPageOpsCapabilityError for %s', async (_kind, runOp) => {
        await createPdf(pdfPath);
        const failure = Object.assign(new Error('crop exceeded limit'), { code: 'too-large' });
        mocks.runDesktopEngine.mockRejectedValueOnce(failure);

        await expect(runOp()).rejects.toMatchObject({
            name: 'PdfPageOpsCapabilityError',
            code: 'too-large',
            cause: failure,
        });
    });
});
