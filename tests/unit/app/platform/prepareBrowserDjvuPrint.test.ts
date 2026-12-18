import { PDFDocument } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IBrowserPageOpsWorkerRequestMap } from '@contracts/browserPageOpsWorker';
import type { TJobId } from '@contracts/shared';

const { NoWholeReadBlob } = vi.hoisted(() => {
    class NoWholeReadBlob extends Blob {
        public readonly content: Uint8Array;

        public constructor(content: Uint8Array) {
            super([content as BlobPart]);
            this.content = content;
        }

        public override slice(start = 0, end = this.size) {
            return new NoWholeReadBlob(this.content.subarray(start, end));
        }

        public override arrayBuffer(): Promise<ArrayBuffer> {
            throw new Error('Print layout must pass its source Blob without whole-file reads on the main thread');
        }
    }
    return { NoWholeReadBlob };
});
type NoWholeReadBlob = InstanceType<typeof NoWholeReadBlob>;

const state = vi.hoisted(() => ({
    opfs: true,
    documents: new Map<string, Uint8Array>(),
    storeFiles: new Map<string, Uint8Array>(),
    nextDocument: 0,
    convert: vi.fn(),
    create: vi.fn(),
}));

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

vi.mock('@app/platform/browserDocumentStore', () => {
    const contentOf = (ref: string) => {
        const bytes = state.documents.get(ref);
        if (!bytes) {
            throw new Error(`No document ${ref}`);
        }
        return bytes;
    };
    return {
        browserDocumentStore: {
            async createStoredDocument(fileName: string, data: Uint8Array) {
                await state.create();
                const ref = `browser://documents/${String(state.nextDocument++)}-${fileName}`;
                state.documents.set(ref, data.slice());
                return ref;
            },
            async rewrite(ref: string, _token: unknown, write: (source: Blob, output: string | null) => Promise<Uint8Array | undefined>) {
                const source = new NoWholeReadBlob(contentOf(ref));
                if (!state.opfs) {
                    const bytes = await write(source, null);
                    if (!bytes) {
                        throw new Error('The rewrite returned no bytes');
                    }
                    state.documents.set(ref, bytes.slice());
                    return;
                }
                const output = `documents/${String(state.nextDocument++)}`;
                await write(source, output);
                const file = state.storeFiles.get(output);
                state.documents.set(ref, file ? file.slice() : new Uint8Array());
            },
            async readableBlob(ref: string) {
                return new NoWholeReadBlob(contentOf(ref));
            },
            async remove(ref: string) {
                state.documents.delete(ref);
                return true;
            },
        },
    };
});

vi.mock('@app/platform/browser-api/browserDjvuConversion', () => ({
    runBrowserDjvuConversion: state.convert,
}));

async function createPdf(pageWidths: number[]) {
    const document = await PDFDocument.create();
    for (const [index, width] of pageWidths.entries()) {
        document.addPage([width, 100 + index * 20]);
    }
    return new Uint8Array(await document.save());
}

async function createSheetPdf(sheets: Array<[number, number]>) {
    const document = await PDFDocument.create();
    for (const [w, h] of sheets) {
        document.addPage([w, h]);
    }
    return new Uint8Array(await document.save());
}

async function sheetSizes(bytes: Uint8Array) {
    const document = await PDFDocument.load(bytes);
    return document.getPages().map((page) => [Math.round(page.getWidth()), Math.round(page.getHeight())]);
}

const JOB_ID = 'djvu-print-test' as TJobId;
const DJVU_REF = requireDocumentRef('browser://documents/book.djvu');

describe('browser composed print through evb-engine printLayoutFile', () => {
    beforeEach(() => {
        vi.resetModules();
        state.opfs = true;
        state.documents.clear();
        state.storeFiles.clear();
        state.convert.mockReset();
        state.create.mockReset();
        engineRun.mockReset();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    function convertSelectedPages(widthsByPage: Record<number, number>) {
        state.convert.mockImplementation(
            async (_djvu: TDocumentRef, output: TDocumentRef, _options: unknown, pageNumbers?: readonly number[]) => {
                const pages = pageNumbers ?? Object.keys(widthsByPage).map(Number);
                state.documents.set(output, await createPdf(pages.map((page) => widthsByPage[page]!)));
                return { success: true };
            },
        );
    }

    it.each([
        ['an OPFS store file', true],
        ['memory bytes without OPFS', false],
    ])('lays out the converted DjVu pages once, writing %s', async (_label, opfs) => {
        state.opfs = opfs;
        convertSelectedPages({ 1: 200, 2: 300, 3: 400 });
        const sheetBytes = await createSheetPdf([
            [595, 842],
            [595, 842],
        ]);
        engineRun.mockImplementationOnce(async (_job: unknown, _inputs: readonly Blob[], options?: { outputPath?: string }) => {
            if (options?.outputPath) {
                state.storeFiles.set(options.outputPath, sheetBytes);
                return {
                    output: null,
                    report: {
                        pageCount: 2,
                        bytes: sheetBytes.byteLength,
                        data: { omittedAnnotationCount: 0, warnings: [] },
                        appended: false,
                    },
                };
            }
            return {
                output: new Blob([sheetBytes], { type: 'application/pdf' }),
                report: {
                    pageCount: 2,
                    bytes: sheetBytes.byteLength,
                    data: { omittedAnnotationCount: 0, warnings: [] },
                    appended: false,
                },
            };
        });

        const { prepareBrowserDjvuPrint } = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');
        const result = await prepareBrowserDjvuPrint(
            DJVU_REF,
            { pageNumbers: [3, 1], viewMode: 'single', orientation: 'portrait' } as never,
            JOB_ID,
        );

        expect(result).toMatchObject({ success: true, jobId: JOB_ID });
        const printable = (result as { printablePdfPath: string }).printablePdfPath;
        expect(state.convert.mock.calls[0]?.[3]).toEqual([3, 1]);
        expect(engineRun).toHaveBeenCalledTimes(1);
        expect(engineRun.mock.calls[0]![0]).toEqual({
            kind: 'pdf-operation',
            options: {
                operation: 'printLayoutFile',
                pages: [],
                payload: 'single portrait',
            },
        });
        expect((engineRun.mock.calls[0]![1] as Blob[])[0]).toBeInstanceOf(NoWholeReadBlob);
        if (opfs) {
            expect(engineRun.mock.calls[0]![2]).toMatchObject({ outputPath: expect.stringMatching(/^documents\//u) });
        }
        expect(await sheetSizes(state.documents.get(printable)!)).toEqual([
            [595, 842],
            [595, 842],
        ]);
        expect([...state.documents.keys()]).toEqual([printable]);
    });

    it('prints original-size single DjVu pages from the converted document without a layout pass', async () => {
        convertSelectedPages({ 1: 200, 2: 300 });
        const { prepareBrowserDjvuPrint } = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');

        const result = await prepareBrowserDjvuPrint(
            DJVU_REF,
            { pageNumbers: [2], viewMode: 'single', orientation: 'auto' } as never,
            JOB_ID,
        );

        const printable = (result as { printablePdfPath: string }).printablePdfPath;
        expect(engineRun).not.toHaveBeenCalled();
        expect(await sheetSizes(state.documents.get(printable)!)).toEqual([[300, 100]]);
    });

    it('unregisters print cancellation when creating the conversion output fails', async () => {
        const { cancelBrowserDjvuPrint, prepareBrowserDjvuPrint } = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');
        const failure = new Error('Cannot create print output');
        state.create.mockRejectedValueOnce(failure);

        await expect(prepareBrowserDjvuPrint(DJVU_REF, { viewMode: 'single', orientation: 'auto' } as never, JOB_ID)).rejects.toBe(failure);
        expect(cancelBrowserDjvuPrint(JOB_ID)).toBe(false);
        expect(state.convert).not.toHaveBeenCalled();
        expect(state.documents.size).toBe(0);
    });

    it('removes a partially written conversion output that fails before publication', async () => {
        const { cancelBrowserDjvuPrint, prepareBrowserDjvuPrint } = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');
        state.convert.mockImplementationOnce(async (_source, output: string) => {
            state.documents.set(output, new Uint8Array(10));
            return { success: false, error: 'Conversion stopped' };
        });

        await expect(prepareBrowserDjvuPrint(DJVU_REF, { viewMode: 'single', orientation: 'auto' } as never, JOB_ID)).resolves.toEqual({
            success: false,
            jobId: JOB_ID,
            error: 'Conversion stopped',
        });
        expect(cancelBrowserDjvuPrint(JOB_ID)).toBe(false);
        expect(state.documents.size).toBe(0);
    });

    it('removes every print document when layout fails', async () => {
        state.convert.mockImplementation(async (_djvu: TDocumentRef, output: TDocumentRef) => {
            state.documents.set(output, new TextEncoder().encode('not a pdf'));
            return { success: true };
        });
        engineRun.mockRejectedValueOnce(Object.assign(new Error('not a valid PDF'), { code: 'invalid-request' }));
        const { prepareBrowserDjvuPrint } = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');

        await expect(prepareBrowserDjvuPrint(DJVU_REF, { viewMode: 'facing', orientation: 'auto' } as never, JOB_ID)).rejects.toThrow();
        expect(state.documents.size).toBe(0);
    });

    it('composes noncontiguous PDF pages with omitted-annotation report and cleans up on release', async () => {
        const pdf = await createPdf([200, 300, 400]);
        const sheetBytes = await createSheetPdf([
            [842, 595],
            [842, 595],
        ]);
        const expectedReport = {
            omittedAnnotationCount: 1,
            warnings: [
                {
                    code: 'annotation-appearance-omitted',
                    pageNumber: 3,
                    annotationIndex: 1,
                    reason: 'unsupported-widget',
                },
            ],
        };
        engineRun.mockImplementation(async (_job: unknown, _inputs: readonly Blob[], options?: { outputPath?: string }) => {
            if (options?.outputPath) {
                state.storeFiles.set(options.outputPath, sheetBytes);
                return {
                    output: null,
                    report: { pageCount: 2, bytes: sheetBytes.byteLength, data: expectedReport, appended: false },
                };
            }
            return {
                output: new Blob([sheetBytes], { type: 'application/pdf' }),
                report: { pageCount: 2, bytes: sheetBytes.byteLength, data: expectedReport, appended: false },
            };
        });

        const { prepareBrowserPdfForPrint } = await import('@app/platform/browser-api/browserPrintLayout');
        const prepared = await prepareBrowserPdfForPrint({
            mode: 'composed',
            source: new NoWholeReadBlob(pdf),
            pageNumbers: [1, 3],
            viewMode: 'single',
            orientation: 'auto',
        });
        if (prepared.kind !== 'composed') {
            throw new Error('Expected a composed print');
        }
        const laidOut = (prepared.blob as NoWholeReadBlob).content;
        expect(await sheetSizes(laidOut)).toEqual([
            [842, 595],
            [842, 595],
        ]);
        expect(prepared.pageCount).toBe(2);
        expect(prepared.report).toEqual(expectedReport);

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const buffered = (await tryRunBrowserPageOpsWithWasm('printLayout', {
            data: pdf,
            pageNumbers: [1, 3],
            viewMode: 'single',
            orientation: 'auto',
        } satisfies IBrowserPageOpsWorkerRequestMap['printLayout'])) as { data: Uint8Array; report: unknown; pageCount: number };
        expect(prepared.pageCount).toBe(buffered.pageCount);
        expect(prepared.report).toEqual(buffered.report);
        expect(await sheetSizes(laidOut)).toEqual(await sheetSizes(buffered.data));

        expect(state.documents.size).toBe(1);
        await prepared.release();
        expect(state.documents.size).toBe(0);
    });
});
