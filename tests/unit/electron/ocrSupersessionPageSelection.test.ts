import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {afterEach, describe, expect, it, vi} from 'vitest';
import type {TOcrTextSupersessionPolicy} from '@contracts/electronApiOcr';
import type {IOcrPdfPageRequest} from '@electron/features/ocr/pipeline/types';

const probe = vi.hoisted(() => {
    const state = {
        workerTaskCalls: [] as Array<Record<string, unknown>>,
        getDocumentCalls: [] as Array<Record<string, unknown>>,
        getPageCalls: [] as number[],
        getTextContentCalls: [] as Array<{pageNumber: number; options: Record<string, unknown> | undefined}>,
        cleanupCalls: [] as number[],
        destroyCount: 0,
        numPages: 2_000,
        textByPage: new Map<number, string>(),
        unsupportedActualTextPages: new Set<number>(),
        failOpen: null as string | null,
        failPages: new Map<number, string>(),
        visibilityByPage: new Map<number, Record<string, unknown>>(),
        visibilityFailure: null as string | null,
    };
    const runNativeToolCommand = async (_command: string, args: string[]) => {
        if (args[0] === 'ocr-text-visibility') {
            if (state.visibilityFailure !== null) {
                throw new Error(state.visibilityFailure);
            }
            const {readFile} = await import('node:fs/promises');
            const pagesFile = await readFile(args[args.indexOf('--pages-file') + 1]!, 'utf8');
            return {
                stdout: JSON.stringify({
                    format: 'evb-pdf-ocr-text-visibility',
                    schemaVersion: 3,
                    pages: pagesFile
                        .trim()
                        .split('\n')
                        .map(Number)
                        .map((pageNumber) => ({
                            pageNumber,
                            evbOcrLayer: false,
                            paintedText: false,
                            hiddenText: false,
                            uncertain: null,
                            unsupported: null,
                            evbOcrLines: null,
                            ...state.visibilityByPage.get(pageNumber),
                        })),
                }),
                stderr: '',
                exitCode: 0,
            };
        }
        throw new Error(`Unexpected native tool invocation: ${args.join(' ')}`);
    };
    const getDocument = (params: Record<string, unknown>) => {
        state.getDocumentCalls.push(params);
        const promise =
            state.failOpen !== null
                ? Promise.reject(new Error(state.failOpen))
                : Promise.resolve({
                      numPages: state.numPages,
                      getPage: async (pageNumber: number) => {
                          state.getPageCalls.push(pageNumber);
                          const pageFailure = state.failPages.get(pageNumber);
                          if (pageFailure !== undefined) {
                              throw new Error(pageFailure);
                          }
                          return {
                              getTextContent: async (options?: Record<string, unknown>) => {
                                  state.getTextContentCalls.push({pageNumber, options});
                                  if (state.unsupportedActualTextPages.has(pageNumber)) {
                                      return {
                                          items: [],
                                          styles: {},
                                          lang: null,
                                          hasUnsupportedActualText: true,
                                      };
                                  }
                                  const text = state.textByPage.get(pageNumber) ?? '';
                                  return {
                                      items: text.length > 0 ? [{str: text, dir: 'ltr', hasEOL: false}] : [],
                                      styles: {},
                                      lang: null,
                                  };
                              },
                              cleanup: () => {
                                  state.cleanupCalls.push(pageNumber);
                              },
                          };
                      },
                  });
        return {
            promise,
            destroy: async () => {
                state.destroyCount += 1;
            },
        };
    };
    return {
        state,
        runNativeToolCommand,
        getDocument,
    };
});

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({runNativeToolCommand: probe.runNativeToolCommand}));
vi.mock('pdfjs-dist/legacy/build/pdf.mjs', async (importOriginal) => {
    const actual = await importOriginal<typeof import('pdfjs-dist/legacy/build/pdf.mjs')>();
    return {
        ...actual,
        getDocument: probe.getDocument,
    };
});
vi.mock('@electron/utils/workerTask', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/utils/workerTask')>();
    return {
        ...actual,
        resolveUnpackedWorkerPath: () => '/fake/pdf-text-worker.js',
        runResultWorkerTask: async (options: {
            workerPath: string;
            workerData: {
                op?: string;
                pdfPath: string;
                firstPage: number;
                lastPage: number;
                maxOutputBytes: number;
            };
            timeoutMs?: number;
            signal?: AbortSignal;
            decodeResult?: (data: unknown) => unknown;
        }) => {
            probe.state.workerTaskCalls.push({
                workerPath: options.workerPath,
                workerData: options.workerData,
                timeoutMs: options.timeoutMs,
            });
            if (options.workerData.op !== 'probe-ocr-batch') {
                throw new Error(`Unexpected worker op: ${String(options.workerData.op)}`);
            }
            const {probePdfjsOcrPageBatchInWorker} = await import('@electron/features/search/pdfjsPageTexts');
            const data = await probePdfjsOcrPageBatchInWorker({
                pdfPath: options.workerData.pdfPath,
                firstPage: options.workerData.firstPage,
                lastPage: options.workerData.lastPage,
                maxOutputBytes: options.workerData.maxOutputBytes,
                ...(options.signal === undefined ? {} : {signal: options.signal}),
            });
            return options.decodeResult ? options.decodeResult(data) : data;
        },
    };
});

const {selectOcrPagesForSupersession} = await import('@electron/features/ocr/pipeline/selectOcrPagesForSupersession');
const {validateCreateSearchablePdfPayload} = await import('@electron/features/ocr/contracts');
const {getOcrPageSelectionCount, iterateOcrPageRequestBatches} = await import('@ocr-core/ocrPageSelection');

let tempDir: string | null = null;

async function createSourcePdf(pageCount: number) {
    tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-supersession-'));
    const pdf = await PDFDocument.create();
    for (let page = 1; page <= pageCount; page += 1) {
        pdf.addPage([200, 300]);
    }
    const path = join(tempDir, 'source.pdf');
    await writeFile(path, await pdf.save());
    return path;
}

function pageRequests(pageNumbers: readonly number[]): IOcrPdfPageRequest[] {
    return pageNumbers.map((pageNumber) => ({
        pageNumber,
        languages: ['eng'],
    }));
}

function runSelection(
    sourcePdfPath: string,
    pageNumbers: readonly number[],
    logs: Array<[string, string]>,
    supersessionPolicy: TOcrTextSupersessionPolicy = 'missing-only',
    signal = new AbortController().signal,
) {
    return selectOcrPagesForSupersession({
        sourcePdfPath,
        pages: pageRequests(pageNumbers),
        supersessionPolicy,
        pdfPageOpsBinary: '/fake/evb-pdf-page-ops',
        tempDir: tempDir!,
        log: (level, message) => {
            logs.push([level, message]);
        },
        signal,
    });
}

afterEach(async () => {
    probe.state.workerTaskCalls = [];
    probe.state.getDocumentCalls = [];
    probe.state.getPageCalls = [];
    probe.state.getTextContentCalls = [];
    probe.state.cleanupCalls = [];
    probe.state.destroyCount = 0;
    probe.state.numPages = 2_000;
    probe.state.textByPage = new Map();
    probe.state.unsupportedActualTextPages = new Set();
    probe.state.failOpen = null;
    probe.state.failPages = new Map();
    probe.state.visibilityByPage = new Map();
    probe.state.visibilityFailure = null;
    if (tempDir) {
        await rm(tempDir, {
            recursive: true,
            force: true,
        });
        tempDir = null;
    }
});

describe('OCR supersession page selection', () => {
    it('accepts up to 4 request languages and rejects more than 4 languages across pages', () => {
        expect(
            validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                {
                    kind: 'all',
                    pageCount: 2,
                    languages: ['heb', 'eng', 'ell', 'rus'],
                },
                'four-languages',
            ).pages,
        ).toMatchObject({languages: ['heb', 'eng', 'ell', 'rus']});

        expect(() =>
            validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                {
                    kind: 'all',
                    pageCount: 2,
                    languages: ['eng', 'rus', 'ell', 'heb', 'deu'],
                },
                'five-languages',
            ),
        ).toThrow('OCR recognition accepts at most 4 languages per request');

        expect(() =>
            validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                [
                    {
                        pageNumber: 1,
                        languages: ['eng', 'rus'],
                    },
                    {
                        pageNumber: 2,
                        languages: ['ell', 'heb'],
                    },
                    {
                        pageNumber: 3,
                        languages: ['deu'],
                    },
                ],
                'per-page-languages',
            ),
        ).toThrow('OCR recognition accepts at most 4 languages per request');
    });

    it('keeps million-page selections scalar and expands only bounded worker batches', () => {
        for (const pageCount of [100_001, 1_000_001]) {
            const validated = validateCreateSearchablePdfPayload(
                '/tmp/source.pdf',
                {
                    kind: 'all',
                    pageCount,
                    languages: ['eng'],
                },
                'request-1',
            );
            expect(validated.pages).toEqual({
                kind: 'all',
                pageCount,
                languages: ['eng'],
            });
            expect(getOcrPageSelectionCount(validated.pages)).toBe(pageCount);

            let batchCount = 0;
            let coveredPages = 0;
            let previousLastPage = 0;
            for (const pageBatch of iterateOcrPageRequestBatches(validated.pages)) {
                expect(pageBatch.length).toBeLessThanOrEqual(5_000);
                expect(pageBatch[0]?.pageNumber).toBe(previousLastPage + 1);
                previousLastPage = pageBatch.at(-1)?.pageNumber ?? previousLastPage;
                coveredPages += pageBatch.length;
                batchCount += 1;
            }

            expect(coveredPages).toBe(pageCount);
            expect(previousLastPage).toBe(pageCount);
            expect(batchCount).toBe(Math.ceil(pageCount / 5_000));

            const earlyIterator = iterateOcrPageRequestBatches(validated.pages);
            const firstBatch = earlyIterator.next();
            expect(firstBatch.done).toBe(false);
            expect(firstBatch.value).toHaveLength(5_000);
            expect(earlyIterator.return?.(undefined).done).toBe(true);

            expect(() =>
                validateCreateSearchablePdfPayload(
                    '/tmp/source.pdf',
                    Array.from({length: 100_001}, () => ({
                        pageNumber: 1,
                        languages: ['eng'],
                    })),
                    'request-2',
                ),
            ).toThrow(/maximum size/u);
        }
    });

    it('probes existing text through range-backed PDF.js in MediaBox + ActualText mode', async () => {
        const sourcePdfPath = await createSourcePdf(6);
        probe.state.numPages = 6;
        probe.state.textByPage = new Map([
            [1, 'chapter one'],
            [2, 'chapter two'],
            [4, 'chapter four'],
            [5, 'chapter five'],
            [6, 'chapter six'],
        ]);

        const contiguous = await runSelection(sourcePdfPath, [6, 1, 2, 3, 4, 5, 2], []);
        expect(probe.state.workerTaskCalls).toEqual([
            {
                workerPath: '/fake/pdf-text-worker.js',
                timeoutMs: 120_000,
                workerData: {
                    op: 'probe-ocr-batch',
                    pdfPath: sourcePdfPath,
                    firstPage: 1,
                    lastPage: 6,
                    maxOutputBytes: 64 * 1024 * 1024,
                },
            },
        ]);
        expect(probe.state.getDocumentCalls).toHaveLength(1);
        expect(probe.state.getDocumentCalls[0]).toMatchObject({
            url: sourcePdfPath,
            disableAutoFetch: true,
            disableStream: true,
            rangeChunkSize: 1024 * 1024,
            stopAtErrors: true,
        });
        expect(probe.state.getPageCalls).toEqual([1, 2, 3, 4, 5, 6]);
        expect(probe.state.cleanupCalls).toEqual([1, 2, 3, 4, 5, 6]);
        expect(probe.state.destroyCount).toBe(1);
        expect(
            probe.state.getTextContentCalls.every(
                (call) =>
                    call.options?.textBox === 'media' &&
                    call.options?.applyActualText === true &&
                    call.options?.includeAnnotationText === true &&
                    call.options?.disableNormalization === true,
            ),
        ).toBe(true);
        expect(contiguous.pages.map((page) => page.pageNumber)).toEqual([3]);

        probe.state.getPageCalls = [];
        const sparse = await runSelection(sourcePdfPath, [5, 1, 2, 6], []);
        expect(probe.state.getPageCalls).toEqual([1, 2, 5, 6]);
        expect(sparse.pages).toEqual([]);
    });

    it('enforces 256-page windows and 64 MiB output ceiling per window', async () => {
        const sourcePdfPath = await createSourcePdf(1);
        probe.state.numPages = 2_000;
        for (let pageNumber = 1; pageNumber <= 1_960; pageNumber += 1) {
            probe.state.textByPage.set(pageNumber, `existing page ${pageNumber}`);
        }

        const selection = await runSelection(
            sourcePdfPath,
            Array.from({length: 2_000}, (_unused, index) => index + 1),
            [],
        );

        expect(probe.state.getPageCalls).toHaveLength(2_000);
        expect(probe.state.cleanupCalls).toHaveLength(2_000);
        expect(selection.pages.map((page) => page.pageNumber)).toEqual(Array.from({length: 40}, (_unused, index) => 1_961 + index));

        // Now trigger the 64 MiB ceiling in the first 256-page window only:
        // pages 1-256 fail closed while the second window (257-260) still succeeds.
        probe.state.textByPage = new Map([
            [1, 'a'.repeat(33 * 1024 * 1024)],
            [2, 'b'.repeat(32 * 1024 * 1024)],
            [257, 'second window text'],
        ]);
        const logs: Array<[string, string]> = [];
        const overflow = await runSelection(
            sourcePdfPath,
            Array.from({length: 260}, (_unused, index) => index + 1),
            logs,
        );
        expect(overflow.warnings.some((warning) => warning.includes('pages 1-256') && warning.includes('67108864 bytes'))).toBe(true);
        expect(overflow.pages.map((page) => page.pageNumber)).toEqual([258, 259, 260]);
    });

    it('keeps the page to text mapping aligned across a batched probe', async () => {
        const sourcePdfPath = await createSourcePdf(5);
        probe.state.numPages = 5;
        probe.state.textByPage = new Map([[2, 'only page two carries text']]);

        const selection = await runSelection(sourcePdfPath, [1, 2, 3, 4, 5], []);

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([1, 3, 4, 5]);
        expect(selection.diagnostics).toEqual([
            {
                code: 'OCR_EXISTING_TEXT_SKIPPED',
                severity: 'info',
                pageNumber: 2,
                message: expect.stringContaining('native-text'),
            },
        ]);
        expect(selection.warnings.filter((warning) => warning.includes('Skipped page'))).toEqual([]);
    });

    it('reports a failed text probe instead of silently treating pages as text bearing', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.failOpen = 'PDF.js open failed';
        const logs: Array<[string, string]> = [];

        const selection = await runSelection(sourcePdfPath, [1, 2, 3], logs);

        expect(selection.pages).toEqual([]);
        expect(selection.diagnostics).toHaveLength(3);
        expect(selection.diagnostics.every((diagnostic) => diagnostic.severity === 'warning')).toBe(true);
        expect(logs.some(([level, message]) => level === 'warn' && message.includes('PDF.js open failed'))).toBe(true);
        expect(selection.warnings.some((warning) => warning.includes('PDF.js open failed'))).toBe(true);
    });

    it('fails closed on unsupported ActualText without affecting sibling pages', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.numPages = 2;
        probe.state.unsupportedActualTextPages = new Set([1]);
        const logs: Array<[string, string]> = [];

        const selection = await runSelection(sourcePdfPath, [1, 2], logs);

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([2]);
        expect(selection.diagnostics).toEqual([
            expect.objectContaining({
                pageNumber: 1,
                severity: 'warning',
                code: 'OCR_EXISTING_TEXT_SKIPPED',
            }),
        ]);
        expect(logs.some(([level, message]) => level === 'warn' && message.includes('pages 1-1'))).toBe(true);
    });

    it('lets replace-all continue when the text probe fails', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.failOpen = 'password required';

        const replaceEvb = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-evb');
        expect(replaceEvb.pages).toEqual([]);

        const replaceAll = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-all');
        expect(replaceAll.pages.map((page) => page.pageNumber)).toEqual([1, 2, 3]);
    });

    it('preserves known native and uncertain text when extraction fails', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.failOpen = 'corrupt xref';
        probe.state.visibilityByPage = new Map([
            [1, {paintedText: true}],
            [2, {uncertain: 'hidden text in a Form cannot be removed'}],
            [3, {hiddenText: true}],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-all');
        expect(selection.pages.map((page) => page.pageNumber)).toEqual([3]);
        expect(selection.diagnostics.map((diagnostic) => diagnostic.pageNumber)).toEqual([1, 2]);
    });

    it('reports degraded text visibility analysis instead of swallowing it', async () => {
        const sourcePdfPath = await createSourcePdf(1);
        probe.state.numPages = 1;
        probe.state.textByPage = new Map([[1, 'existing text']]);
        probe.state.visibilityByPage = new Map([[1, {hiddenText: true}]]);
        probe.state.visibilityFailure = 'evb-pdf-page-ops exploded';
        const logs: Array<[string, string]> = [];

        const selection = await runSelection(sourcePdfPath, [1], logs);

        expect(selection.pages).toEqual([]);
        expect(logs.some(([level, message]) => level === 'warn' && message.includes('evb-pdf-page-ops exploded'))).toBe(true);
        expect(selection.warnings.some((warning) => warning.includes('could not be inspected'))).toBe(true);
    });

    it('keeps a page whose visible text follows a hidden layer and repairs a hidden-only page', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.numPages = 2;
        probe.state.textByPage = new Map([
            [1, 'stale hidden note Harbor lantern signal'],
            [2, 'Qu1et rneadow'],
        ]);
        probe.state.visibilityByPage = new Map([
            [
                1,
                {
                    paintedText: true,
                    hiddenText: true,
                },
            ],
            [2, {hiddenText: true}],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2], []);

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([2]);
        expect(selection.diagnostics).toEqual([
            expect.objectContaining({
                pageNumber: 1,
                severity: 'info',
            }),
        ]);
        expect(selection.warnings).toEqual([]);
    });

    it('skips a page the writer cannot replace instead of failing the run after recognition', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.numPages = 2;
        probe.state.textByPage = new Map([[1, 'hidden words']]);
        probe.state.visibilityByPage = new Map([
            [
                1,
                {
                    hiddenText: true,
                    unsupported: 'hidden text shares a content stream with an inline image',
                },
            ],
            [2, {unsupported: 'text clipping rendering modes cannot be replaced safely'}],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2], []);

        expect(selection.pages).toEqual([]);
        expect(selection.diagnostics).toEqual([
            expect.objectContaining({
                pageNumber: 1,
                severity: 'warning',
                message: expect.stringContaining('inline image'),
            }),
            expect.objectContaining({
                pageNumber: 2,
                severity: 'warning',
                message: expect.stringContaining('clipping'),
            }),
        ]);
    });

    it('propagates caller abort instead of treating it as a probe failure', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        const controller = new AbortController();
        controller.abort(new DOMException('canceled', 'AbortError'));

        await expect(runSelection(sourcePdfPath, [1, 2], [], 'missing-only', controller.signal)).rejects.toMatchObject({
            name: 'AbortError',
        });
    });
});
