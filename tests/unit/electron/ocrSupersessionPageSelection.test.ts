import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { EventEmitter } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TOcrTextSupersessionPolicy } from '@contracts/electronApiOcr';
import type { IOcrPdfPageRequest } from '@electron/features/ocr/pipeline/types';
import {
    createPdfTextBatchWriter,
    type TPdfTextAppendedBoxesBatchRecord,
    type TPdfTextOcrProbeBatchRecord,
} from '@electron/features/search/pdfTextWorkerProtocol';
import type { IDesktopEngineLane } from '@electron/utils/desktopEngineHostClient';
import { getErrorMessage } from '@electron/utils/error';
import { createWorkerTaskErrorFrame } from '@electron/utils/workerTask';

const probe = vi.hoisted(() => {
    const state = {
        workerTaskCalls: [] as Array<Record<string, unknown>>,
        openDocumentCalls: [] as Array<Record<string, unknown>>,
        getPageCalls: [] as number[],
        bboxGetPageCalls: [] as number[],
        getTextContentCalls: [] as Array<{ pageNumber: number; options: Record<string, unknown> | undefined }>,
        cleanupCalls: [] as number[],
        destroyCount: 0,
        numPages: 2_000,
        visibilityInvocations: [] as Array<TDesktopPageOpsRequest<'ocrTextVisibility' | 'closeOcrTextVisibilitySession'>>,
        visibilityMaxResponseBytes: 0,
        textByPage: new Map<number, string>(),
        unsupportedActualTextPages: new Set<number>(),
        unsupportedAnnotationPages: new Set<number>(),
        failOpen: null as string | null,
        failPages: new Map<number, string>(),
        visibilityByPage: new Map<number, Record<string, unknown>>(),
        stripIncrementBase64: null as string | null,
        visibilityFailure: null as string | null,
        failBbox: false,
    };
    const runDesktopPageOpsWasm = async (
        _command: string,
        request: TDesktopPageOpsRequest<'ocrTextVisibility' | 'closeOcrTextVisibilitySession'>,
        options?: { maxResponseBytes?: number },
    ) => {
        state.visibilityInvocations.push(request);
        if (request.kind === 'closeOcrTextVisibilitySession') {
            return { closed: true };
        }
        if (state.visibilityFailure !== null) {
            throw new Error(state.visibilityFailure);
        }
        if (request.stripEvbOcrIncrement) {
            if (state.stripIncrementBase64 === null) {
                throw new Error('strip increment unavailable');
            }
            return { format: 'evb-pdf-ocr-text-visibility', schemaVersion: 5, pages: [], stripIncrementBase64: state.stripIncrementBase64 };
        }
        const report = {
            format: 'evb-pdf-ocr-text-visibility',
            schemaVersion: 5,
            pages: request.pages.map((pageNumber) => ({
                pageNumber,
                evbOcrLayer: false,
                paintedText: false,
                hiddenText: false,
                uncertain: null,
                unsupported: null,
                evbOcrLines: null,
                imageCoverage: 0,
                bitonalImageCoverage: 0,
                rotation: 0,
                ...state.visibilityByPage.get(pageNumber),
            })),
        };
        const responseBytes = Buffer.byteLength(JSON.stringify(report));
        state.visibilityMaxResponseBytes = Math.max(state.visibilityMaxResponseBytes, responseBytes);
        const limit = options?.maxResponseBytes ?? Infinity;
        if (responseBytes > limit) {
            throw new Error(`response exceeded ${limit} bytes`);
        }
        return report;
    };
    const openRustPdfViewerDocument = async (params: { pdfPath: string; increment?: Uint8Array; signal?: AbortSignal }) => {
        if (params.signal?.aborted) {
            throw params.signal.reason instanceof Error ? params.signal.reason : new DOMException('aborted', 'AbortError');
        }
        state.openDocumentCalls.push(params as unknown as Record<string, unknown>);
        const isBoxProbe = params.increment !== undefined;
        if (state.failOpen !== null) {
            throw new Error(state.failOpen);
        }
        if (isBoxProbe && state.failBbox) {
            throw new Error('rust bbox probe exploded');
        }
        return {
            numPages: state.numPages,
            hasLabels: false,
            hasDestinations: false,
            // A text page reads like a full page here.
            get getTextPage() {
                return this.getPage;
            },
            getPage: async (pageNumber: number) => {
                if (isBoxProbe) {
                    state.bboxGetPageCalls.push(pageNumber);
                } else {
                    state.getPageCalls.push(pageNumber);
                }
                const pageFailure = state.failPages.get(pageNumber);
                if (pageFailure !== undefined) {
                    throw new Error(pageFailure);
                }
                return {
                    pageNumber,
                    view: [0, 0, 100, 200] as const,
                    rotate: 0 as const,
                    userUnit: 1,
                    hasAnnotations: state.unsupportedAnnotationPages.has(pageNumber),
                    hasStructure: false,
                    getViewport: () => ({
                        width: 100,
                        height: 200,
                        transform: [1, 0, 0, -1, 0, 200] as const,
                    }),
                    getTextContent: async (options?: Record<string, unknown>) => {
                        if (!isBoxProbe) {
                            state.getTextContentCalls.push({ pageNumber, options });
                        }
                        if (options?.includeAnnotationText === true && state.unsupportedAnnotationPages.has(pageNumber)) {
                            throw new Error(
                                `Rust viewer text query is unsupported for page ${pageNumber}: annotation text extraction is not supported when page has annotations`,
                            );
                        }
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
                            items:
                                text.length > 0
                                    ? [
                                          {
                                              str: text,
                                              dir: 'ltr',
                                              hasEOL: false,
                                              fontName: 'F1',
                                              transform: [10, 0, 0, 10, 10, 180],
                                              width: 10,
                                              height: 10,
                                          },
                                      ]
                                    : [],
                            styles: {
                                F1: {
                                    fontFamily: 'sans-serif',
                                    ascent: 1,
                                    descent: 0,
                                },
                            },
                            lang: null,
                        };
                    },
                    getStructTree: async () => null,
                    getOperatorList: async () => {
                        throw new Error('operator list unsupported');
                    },
                    cleanup: () => {
                        state.cleanupCalls.push(pageNumber);
                    },
                };
            },
            cleanup: async () => {},
            destroy: async () => {
                state.destroyCount += 1;
            },
            memoryBytes: () => 0,
        };
    };
    return {
        state,
        runDesktopPageOpsWasm,
        openRustPdfViewerDocument,
    };
});

vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({ runDesktopPageOpsWasm: probe.runDesktopPageOpsWasm }));
vi.mock('@electron/features/search/rustPdfViewerSource', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/features/search/rustPdfViewerSource')>();
    return {
        ...actual,
        openRustPdfViewerDocument: probe.openRustPdfViewerDocument,
    };
});
const { setPdfTextLaneFactoryForTests } = await import('@electron/features/search/pdfPageTexts');
const { extractPdfAppendedPageTextBoxes, probePdfOcrPageBatchInWorker } = await import('@electron/features/search/pdfTextExtraction');
const { selectOcrPagesForSupersession } = await import('@electron/features/ocr/pipeline/selectOcrPagesForSupersession');
const { validateCreateSearchablePdfPayload } = await import('@electron/features/ocr/contracts');

function installNodePdfTextProbeLane() {
    setPdfTextLaneFactoryForTests((start, options) => {
        const emitter = new EventEmitter();
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;
        const wd = (start.workerData ?? {}) as {
            op?: string;
            pdfPath?: string;
            pageOpsWasmPath?: string;
            outputPath?: string;
            incrementPath?: string;
            maxResultBytes?: number;
            firstPage?: number;
            lastPage?: number;
            pageNumbers?: number[];
            maxOutputBytes?: number;
        };
        probe.state.workerTaskCalls.push({
            kind: start.kind,
            workerData: wd,
            timeoutMs: options?.startupTimeoutMs,
        });
        const lane: IDesktopEngineLane = Object.assign(emitter, {
            id: 1,
            family: 'page-ops' as const,
            kind: 'pdf-text' as const,
            ready: Promise.resolve({}),
            failure: undefined,
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage() {},
            cancel() {},
            terminate() {
                if (!exited) {
                    exited = true;
                    exitDeferred.resolve(0);
                    emitter.emit('exit', 0);
                }
                return exitDeferred.promise;
            },
        });
        queueMicrotask(() => {
            void (async () => {
                if (exited || options?.signal?.aborted) {
                    return;
                }
                try {
                    if (typeof wd.outputPath !== 'string' || wd.outputPath.length === 0) {
                        throw new Error('PDF text worker payload has no outputPath');
                    }
                    if (wd.op === 'extract-appended-text-boxes') {
                        const increment = wd.incrementPath ? new Uint8Array(await readFile(wd.incrementPath)) : new Uint8Array(0);
                        const boxesByPage = await extractPdfAppendedPageTextBoxes({
                            pdfPath: wd.pdfPath!,
                            ...(wd.pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath: wd.pageOpsWasmPath }),
                            increment,
                            pageNumbers: wd.pageNumbers ?? [],
                            ...(options?.signal === undefined ? {} : { signal: options.signal }),
                        });
                        if (exited || options?.signal?.aborted) {
                            return;
                        }
                        const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes ?? 32 * 1024 * 1024);
                        try {
                            for (const [pageNumber, boxes] of boxesByPage) {
                                const record: TPdfTextAppendedBoxesBatchRecord = {
                                    pageNumber,
                                    boxes,
                                };
                                writer.writeRecord(record);
                            }
                            const witness = writer.closeAndWitness();
                            emitter.emit('message', {
                                type: 'result',
                                ok: true,
                                data: {
                                    resultPath: witness.resultPath,
                                    resultBytes: witness.resultBytes,
                                    resultIdentity: witness.resultIdentity,
                                    pageCount: witness.recordCount,
                                },
                            });
                        } catch (writeError) {
                            writer.abortAndCleanup();
                            throw writeError;
                        }
                        return;
                    }
                    if (wd.op !== 'probe-ocr-batch') {
                        throw new Error(`Unexpected worker op: ${String(wd.op)}`);
                    }
                    const data = await probePdfOcrPageBatchInWorker({
                        pdfPath: wd.pdfPath!,
                        ...(wd.pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath: wd.pageOpsWasmPath }),
                        firstPage: wd.firstPage!,
                        lastPage: wd.lastPage!,
                        maxOutputBytes: wd.maxOutputBytes!,
                        ...(options?.signal === undefined ? {} : { signal: options.signal }),
                    });
                    if (exited || options?.signal?.aborted) {
                        return;
                    }
                    const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes ?? 128 * 1024 * 1024);
                    try {
                        for (const [pageNumber, result] of data.entries) {
                            const record: TPdfTextOcrProbeBatchRecord = {
                                kind: 'entry',
                                pageNumber,
                                result,
                            };
                            writer.writeRecord(record);
                        }
                        for (const message of data.warnings) {
                            const record: TPdfTextOcrProbeBatchRecord = {
                                kind: 'warning',
                                message,
                            };
                            writer.writeRecord(record);
                        }
                        const witness = writer.closeAndWitness();
                        emitter.emit('message', {
                            type: 'result',
                            ok: true,
                            data: {
                                resultPath: witness.resultPath,
                                resultBytes: witness.resultBytes,
                                resultIdentity: witness.resultIdentity,
                                entryCount: data.entries.length,
                                warningCount: data.warnings.length,
                            },
                        });
                    } catch (writeError) {
                        writer.abortAndCleanup();
                        throw writeError;
                    }
                } catch (error) {
                    if (exited) {
                        return;
                    }
                    emitter.emit('message', {
                        type: 'result',
                        ok: false,
                        error: getErrorMessage(error),
                        errorFrame: createWorkerTaskErrorFrame(error, { source: 'search:pdf-text-worker' }),
                    });
                }
            })();
        });
        return lane;
    });
}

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
        log: (level, message) => {
            logs.push([level, message]);
        },
        signal,
    });
}

beforeEach(() => {
    installNodePdfTextProbeLane();
});

afterEach(async () => {
    setPdfTextLaneFactoryForTests(null);
    probe.state.workerTaskCalls = [];
    probe.state.openDocumentCalls = [];
    probe.state.getPageCalls = [];
    probe.state.bboxGetPageCalls = [];
    probe.state.getTextContentCalls = [];
    probe.state.cleanupCalls = [];
    probe.state.destroyCount = 0;
    probe.state.numPages = 2_000;
    probe.state.visibilityInvocations = [];
    probe.state.visibilityMaxResponseBytes = 0;
    probe.state.textByPage = new Map();
    probe.state.unsupportedActualTextPages = new Set();
    probe.state.unsupportedAnnotationPages = new Set();
    probe.state.failOpen = null;
    probe.state.failPages = new Map();
    probe.state.visibilityByPage = new Map();
    probe.state.stripIncrementBase64 = null;
    probe.state.visibilityFailure = null;
    probe.state.failBbox = false;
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
        ).toMatchObject({ languages: ['heb', 'eng', 'ell', 'rus'] });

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

    // The reported run: a 500-page scan under replace-all whose text probe failed still OCRs every page.
    it('reports a failed probe under replace-all once per page span without claiming the pages were left untouched', async () => {
        const sourcePdfPath = await createSourcePdf(500);
        probe.state.numPages = 500;
        probe.state.failOpen = 'probe-ocr-batch failed';
        const logs: Array<[string, string]> = [];
        const pageNumbers = Array.from({ length: 500 }, (_, index) => index + 1);

        const selection = await runSelection(sourcePdfPath, pageNumbers, logs, 'replace-all');

        expect(selection.pages).toHaveLength(500);
        expect(selection.diagnostics).toEqual([]);
        expect(selection.warnings).toEqual([
            'Existing-text probe failed for pages 1-256: probe-ocr-batch failed',
            'Existing-text probe failed for pages 257-500: probe-ocr-batch failed',
            'Scheduled pages 1-500: existing-text probe was unavailable under replace-all policy',
        ]);
        expect(logs.filter(([level]) => level === 'warn').map(([, message]) => message)).toEqual(selection.warnings);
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
        expect(logs.some(([level, message]) => level === 'warn' && message.includes('Existing-text probe failed for page 1:'))).toBe(true);
    });

    it('preserves known native and uncertain text when extraction fails', async () => {
        const sourcePdfPath = await createSourcePdf(3);
        probe.state.failOpen = 'corrupt xref';
        probe.state.visibilityByPage = new Map([
            [1, { paintedText: true }],
            [2, { uncertain: 'hidden text in a Form cannot be removed' }],
            [3, { hiddenText: true }],
        ]);

        const selection = await runSelection(sourcePdfPath, [1, 2, 3], [], 'replace-all');
        expect(selection.pages.map((page) => page.pageNumber)).toEqual([3]);
        expect(selection.diagnostics.map((diagnostic) => diagnostic.pageNumber)).toEqual([1, 2]);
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
            [2, { hiddenText: true }],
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
            [2, { unsupported: 'text clipping rendering modes cannot be replaced safely' }],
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

    it('skips hybrid pages when the desktop bbox probe fails', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.textByPage = new Map([
            [1, '8'],
            [2, '22\nLegacy EVB body'],
        ]);
        probe.state.visibilityByPage = new Map([
            [1, { paintedText: true, imageCoverage: 0.64 }],
            [
                2,
                {
                    evbOcrLayer: true,
                    paintedText: true,
                    hiddenText: true,
                    imageCoverage: 0.64,
                },
            ],
        ]);
        probe.state.failBbox = true;

        const failedSelection = await runSelection(sourcePdfPath, [1, 2], [], 'missing-only');
        expect(failedSelection.pages).toEqual([]);
        expect(failedSelection.diagnostics).toEqual([
            expect.objectContaining({ pageNumber: 1, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning' }),
            expect.objectContaining({ pageNumber: 2, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning' }),
        ]);
    });

    it('fails closed on annotation-bearing pages when Rust viewer annotation text is unsupported without affecting sibling pages', async () => {
        const sourcePdfPath = await createSourcePdf(2);
        probe.state.numPages = 2;
        probe.state.unsupportedAnnotationPages = new Set([1]);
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
        expect(logs.some(([level, message]) => level === 'warn' && /annotation text/iu.test(message))).toBe(true);
    });
});
