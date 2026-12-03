import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireRequestId} from '@contracts/shared';
import {MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH} from '@contracts/documentTextCatalog';
import {OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256, type TOcrModelCode} from '@contracts/ocrLanguages';
import type {IOcrModelDownloadProgress} from '@contracts/electronApiOcr';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';

const MOCKED_MODULES = [
    '@app/platform/browser-api/browserOcrEngineClient',
    '@app/platform/browser-api/browserOcrJob',
    '@app/platform/browser-api/browserOcrModels',
    '@app/platform/browser-api/browserOcrRaster',
    '@app/platform/browser-api/browserPageOpsWorkerClient',
    '@app/platform/browser-api/loadBrowserPdfjsDocument',
    '@app/platform/browserDocumentStore',
    '@app/platform/browser/browserStorePort',
    '@app/platform/browser/browserStagedArtifact',
    '@ocr-core/recognizeOcrPages',
] as const;

const TESSERACT_PAGE = {
    passes: [
        {
            stderr: '',
            outputs: [
                new TextEncoder().encode(
                    tesseractHocr(100, 100, [{lines: [{box: [10, 10, 30, 22], words: [{text: 'ok', box: [10, 10, 30, 22]}]}]}]),
                ),
            ],
        },
    ],
};

interface IFakePage {
    pageNumber: number;
    getTextContent(): Promise<{items: never[]}>;
    getViewport(): {width: number; height: number; userUnit: number};
    /** `sourceDpi` stands for the scan the page's operators draw. */
    getOperatorList(): Promise<{fnArray: never[]; argsArray: never[]; sourceDpi?: number}>;
    cleanup(): void;
}

/**
 * Mocks a browser OCR job's ports: PDF.js pages from `getPage`, a renderer
 * that records each page's DPI, an engine that reads one word, and a store
 * that records the appended page numbers.
 */
function mockBrowserOcrJobPorts(getPage: (pageNumber: number) => Promise<IFakePage>, renderImage?: () => unknown) {
    const rendered: Array<{pageNumber: number; dpi: number; image: unknown}> = [];
    const appended: number[][] = [];
    const engineImages: unknown[] = [];
    const laneRequests: Array<[number?, number?, unknown?]> = [];
    const ensureModel = vi.fn(async (_code: string) => undefined);
    vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
        resolveBrowserOcrLanes: (...args: [number?, number?, unknown?]) => {
            laneRequests.push(args);
            return {lanes: 1, preprocessLanes: 0};
        },
        preprocessBrowserOcrRaster: vi.fn(),
        runBrowserOcrEngine: vi.fn(async (payload: {image: unknown}) => {
            engineImages.push(payload.image);
            return TESSERACT_PAGE;
        }),
    }));
    vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
        ensureBrowserOcrModel: ensureModel,
        readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
    }));
    vi.doMock('@app/platform/browser-api/browserOcrRaster', () => {
        const readPageSourceDpi = (operators: {sourceDpi?: number}, userUnit = 1) =>
            (operators.sourceDpi ?? 200) / (userUnit > 0 ? userUnit : 1);
        return {
            BROWSER_OCR_ANNOTATION_MODE: 1,
            getBrowserOcrRasterSize: () => ({width: 100, height: 100}),
            // Every page that lists its operators holds a 200 DPI scan, unless it says otherwise.
            readPageSourceDpi,
            readBrowserOcrPageSourceDpi: async (page: IFakePage, userUnit?: number) =>
                readPageSourceDpi(await page.getOperatorList(), userUnit),
            renderBrowserOcrRaster: vi.fn(async (page: IFakePage, dpi: number) => {
                const image = renderImage?.() ?? new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0]);
                rendered.push({pageNumber: page.pageNumber, dpi, image});
                return {image};
            }),
        };
    });
    vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
        runBrowserPageOpsWorkerRequest: vi.fn(async () => ({format: 'evb-pdf-ocr-text-visibility', schemaVersion: 4, pages: []})),
    }));
    vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
        loadBrowserPdfjsDocument: vi.fn(async () => ({getPage, loadingTask: {destroy: vi.fn(async () => undefined)}})),
    }));
    vi.doMock('@app/platform/browserDocumentStore', () => ({
        browserDocumentStore: {
            stores: async () => ({durable: null, memory: null}),
            getDocumentRevision: async () => ({token: 'drt1:browser:doc:1'}),
            readableBlob: async () => new Blob([new Uint8Array(100)]),
            stageAppend: async (_ref: string, _token: string, append: (file: unknown, base: number) => Promise<number | null>) =>
                (await append({}, 100)) === null ? null : 'lease-1',
            discardAppend: vi.fn(async () => undefined),
        },
    }));
    vi.doMock('@app/platform/browser/browserStorePort', () => ({
        appendPdfMutationsToStoreFile: vi.fn(
            async (_file: unknown, base: number, request: {instructions: {pages: Array<{pageNumber: number}>}}) => {
                appended.push(request.instructions.pages.map((page) => page.pageNumber));
                return {pageCount: request.instructions.pages.length, length: base + 50, identityBindings: [], sha256: 'a'.repeat(64)};
            },
        ),
    }));
    return {rendered, appended, engineImages, laneRequests, ensureModel};
}

function fakePage(pageNumber: number, overrides: Partial<IFakePage> = {}): IFakePage {
    return {
        pageNumber,
        getTextContent: async () => ({items: []}),
        getViewport: () => ({width: 612, height: 792, userUnit: 1}),
        getOperatorList: async () => ({fnArray: [], argsArray: []}),
        cleanup: vi.fn(),
        ...overrides,
    };
}

function jobPages(count: number) {
    return Array.from({length: count}, (_, index) => ({pageNumber: requirePageNumber(index + 1), languages: ['eng']}));
}

describe('browser OCR job recovery', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('navigator', {deviceMemory: 4, hardwareConcurrency: 4});
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    it('recognizes a page whose operators PDF.js cannot list at the job resolution instead of failing the job', async () => {
        const {rendered, appended} = mockBrowserOcrJobPorts(async (pageNumber) =>
            fakePage(pageNumber, {
                getOperatorList: async () => {
                    if (pageNumber === 2) {
                        throw new Error('Operator list exploded');
                    }
                    return {fnArray: [], argsArray: []};
                },
            }),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/operators.pdf'),
            selection: jobPages(3),
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        expect(appended).toEqual([[1, 2, 3]]);
        // Page 2, whose scan is unknown, renders at the job's resolution, set by its siblings' 200 DPI scans.
        expect(rendered.map(({pageNumber, dpi}) => ({pageNumber, dpi}))).toEqual([
            {pageNumber: 1, dpi: 200},
            {pageNumber: 2, dpi: 200},
            {pageNumber: 3, dpi: 200},
        ]);
    });

    it('stops at once when canceled while PDF.js opens a page to render, and cleans up the page it opens later', async () => {
        const late = Promise.withResolvers<IFakePage>();
        const latePage = fakePage(1);
        const renderOpened = Promise.withResolvers<void>();
        let opened = 0;
        mockBrowserOcrJobPorts((pageNumber) => {
            opened += 1;
            // Open 1 is strict text probing, open 2 is tolerant DPI inspection,
            // and open 3 is the render open that never answers until after cancel.
            if (opened === 3) {
                renderOpened.resolve();
                return late.promise;
            }
            return Promise.resolve(fakePage(pageNumber));
        });
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
        const controller = new AbortController();

        const job = runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/late-page.pdf'),
            selection: jobPages(1),
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: controller.signal,
            emit: () => undefined,
        });
        void job.catch(() => undefined);
        await renderOpened.promise;
        controller.abort(new DOMException('OCR was canceled', 'AbortError'));
        await expect(job).rejects.toMatchObject({name: 'AbortError'});
        expect(latePage.cleanup).not.toHaveBeenCalled();

        late.resolve(latePage);
        await vi.waitFor(() => expect(latePage.cleanup).toHaveBeenCalledOnce());
    });
    it('reports zero pages to recognize when every selected page keeps its own text, and downloads no model', async () => {
        const text = 'This page already carries a readable text layer that OCR keeps as it is.';
        const {ensureModel} = mockBrowserOcrJobPorts(async (pageNumber) =>
            fakePage(pageNumber, {getTextContent: async () => ({items: [{str: text, hasEOL: false}] as never[]})}),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
        const totals: number[] = [];

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/all-kept.pdf'),
            selection: jobPages(3),
            options: {},
            signal: new AbortController().signal,
            emit: (progress) => totals.push(progress.totalPages),
        });

        expect(outcome.kind).toBe('nothing-written');
        expect(totals[0]).toBe(3);
        // The capability ends the run with the last counts it saw.
        expect(totals.at(-1)).toBe(0);
        expect(ensureModel).not.toHaveBeenCalled();
    });

    it('probes browser OCR pages in MediaBox + ActualText mode so cropped-only authored text keeps pages out of OCR across all policies', async () => {
        const requestedOptions: Array<Record<string, unknown> | undefined> = [];
        for (const supersessionPolicy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            const {ensureModel} = mockBrowserOcrJobPorts(async (pageNumber) =>
                fakePage(pageNumber, {
                    getTextContent: async (options?: Record<string, unknown>) => {
                        requestedOptions.push(options);
                        // Simulate a cropped-only authored page: visible view is empty, MediaBox has native text.
                        return {
                            items:
                                options?.textBox === 'media'
                                    ? ([{str: 'HIDDEN NATIVE', dir: 'ltr', hasEOL: false}] as never[])
                                    : ([] as never[]),
                        };
                    },
                }),
            );
            const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef(`browser://documents/recovery/cropped-${supersessionPolicy}.pdf`),
                selection: jobPages(1),
                options: {
                    supersessionPolicy,
                    ...(supersessionPolicy === 'replace-all' ? {replaceAllAcknowledged: true} : {}),
                },
                signal: new AbortController().signal,
                emit: () => undefined,
            });
            expect(outcome.kind).toBe('nothing-written');
            expect(ensureModel).not.toHaveBeenCalled();
        }
        expect(requestedOptions).toHaveLength(3);
        expect(
            requestedOptions.every(
                (options) =>
                    options?.textBox === 'media' &&
                    options?.applyActualText === true &&
                    options?.includeAnnotationText === true &&
                    options?.disableNormalization === true,
            ),
        ).toBe(true);
    });

    it('scopes stopAtErrors to text probing, uses tolerant loading for DPI inspection and rendering, and preserves literal [text-probe-unavailable] hidden-only text (S5 + S6 + S7)', async () => {
        const loadCalls: Array<unknown[]> = [];
        const destroyedDocRoles: string[] = [];
        const operatorListDocRoles: string[] = [];
        for (const supersessionPolicy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            vi.resetModules();
            const {appended, rendered} = mockBrowserOcrJobPorts(async (pageNumber) =>
                fakePage(pageNumber, {
                    getTextContent: async () => ({
                        items: [{str: '[text-probe-unavailable]', dir: 'ltr', hasEOL: false}] as never[],
                    }),
                }),
            );
            const {loadBrowserPdfjsDocument} = await import('@app/platform/browser-api/loadBrowserPdfjsDocument');
            vi.mocked(loadBrowserPdfjsDocument).mockImplementation(async (...args: unknown[]) => {
                loadCalls.push(args);
                const isStrict = (args[1] as {stopAtErrors?: boolean} | undefined)?.stopAtErrors === true;
                return {
                    numPages: 1,
                    getPage: async (pageNumber: number) =>
                        fakePage(pageNumber, {
                            getTextContent: async () => ({
                                items: [{str: '[text-probe-unavailable]', dir: 'ltr', hasEOL: false}] as never[],
                            }),
                            getOperatorList: async () => {
                                operatorListDocRoles.push(isStrict ? 'probe' : 'render');
                                if (isStrict) {
                                    throw new Error('Missing shading resource under stopAtErrors');
                                }
                                return {fnArray: [], argsArray: [], sourceDpi: 600};
                            },
                        }),
                    loadingTask: {
                        destroy: vi.fn(async () => {
                            destroyedDocRoles.push(isStrict ? 'probe' : 'render');
                        }),
                    },
                } as never;
            });
            const {runBrowserPageOpsWorkerRequest} = await import('@app/platform/browser-api/browserPageOpsWorkerClient');
            vi.mocked(runBrowserPageOpsWorkerRequest).mockResolvedValue({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 3,
                pages: [
                    {
                        pageNumber: 1,
                        evbOcrLayer: false,
                        paintedText: false,
                        hiddenText: true,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: null,
                    },
                ],
            } as never);
            const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef(`browser://documents/recovery/literal-sentinel-${supersessionPolicy}.pdf`),
                selection: jobPages(1),
                options: {
                    supersessionPolicy,
                    ...(supersessionPolicy === 'replace-all' ? {replaceAllAcknowledged: true} : {}),
                },
                signal: new AbortController().signal,
                emit: () => undefined,
            });
            expect(outcome.kind, supersessionPolicy).toBe('written');
            expect(appended, supersessionPolicy).toEqual([[1]]);
            // Tolerant DPI inspection preserved the 600 DPI scan instead of falling back to 300 DPI.
            expect(rendered[0]?.dpi, supersessionPolicy).toBe(600);
        }
        // For each policy: 1st load is strict probing (`stopAtErrors: true`), 2nd load is tolerant DPI + rendering (default `stopAtErrors: false`).
        expect(loadCalls).toHaveLength(6);
        for (let i = 0; i < 3; i += 1) {
            expect((loadCalls[i * 2]![1] as {stopAtErrors?: boolean} | undefined)?.stopAtErrors).toBe(true);
            expect((loadCalls[i * 2 + 1]![1] as {stopAtErrors?: boolean} | undefined)?.stopAtErrors).toBeUndefined();
        }
        // Operator-list DPI inspection never touches the strict probe doc, and probe doc destroys before render doc finishes.
        expect(operatorListDocRoles).toEqual(['render', 'render', 'render']);
        expect(destroyedDocRoles).toEqual(['probe', 'render', 'probe', 'render', 'probe', 'render']);
    });

    it('downloads only the models of the pages left to recognize, after selection', async () => {
        const text = 'This page already carries a readable text layer that OCR keeps as it is.';
        const {ensureModel, appended} = mockBrowserOcrJobPorts(async (pageNumber) =>
            fakePage(pageNumber, pageNumber === 1 ? {getTextContent: async () => ({items: [{str: text, hasEOL: false}] as never[]})} : {}),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/one-kept.pdf'),
            selection: [
                {pageNumber: requirePageNumber(1), languages: ['rus']},
                {pageNumber: requirePageNumber(2), languages: ['ell']},
            ],
            options: {},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        expect(appended).toEqual([[2]]);
        // Greek reads with its Ancient Greek sub-language; the kept Russian page needs nothing.
        expect(ensureModel.mock.calls.map(([code]) => code).sort()).toEqual(['ell', 'grc']);
    });

    it('sizes lanes by the largest page at its own resolution and books the rereading models', async () => {
        const {laneRequests} = mockBrowserOcrJobPorts(async (pageNumber) =>
            fakePage(pageNumber, {
                // A large page scanned coarsely, then a letter page scanned finely.
                getViewport: () => (pageNumber === 1 ? {width: 1224, height: 1584, userUnit: 1} : {width: 612, height: 792, userUnit: 1}),
                getOperatorList: async () => ({fnArray: [], argsArray: [], sourceDpi: pageNumber === 1 ? 100 : 300}),
            }),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

        await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/mixed-dpi.pdf'),
            selection: jobPages(2),
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        const [pagePixels, modelBytes] = laneRequests[0]!;
        // The job renders at 300 DPI, but the large page renders at its own 100 DPI.
        expect(pagePixels).toBeCloseTo(612 * 792 * (300 / 72) ** 2, 0);
        expect(pagePixels).toBeLessThan(1224 * 1584 * (300 / 72) ** 2);
        // An English page may be reread as early print, so those models are booked with its own.
        expect(modelBytes).toBe(
            OCR_LANGUAGE_MODEL_BYTES.eng +
                OCR_LANGUAGE_MODEL_BYTES.ita_old +
                OCR_LANGUAGE_MODEL_BYTES.fra +
                OCR_LANGUAGE_MODEL_BYTES.lat_dictionary,
        );
    });

    it('keeps each page raster for the page and sends the engine a copy', async () => {
        const {rendered, engineImages} = mockBrowserOcrJobPorts(async (pageNumber) => fakePage(pageNumber));
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

        await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/owned-raster.pdf'),
            selection: jobPages(2),
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(rendered.map((render) => render.pageNumber)).toEqual([1, 2]);
        expect(engineImages).toHaveLength(2);
        engineImages.forEach((image, index) => {
            // The engine takes what it is sent; the page's own raster stays whole for its next pass.
            expect(image).not.toBe(rendered[index]!.image);
            expect(image).toEqual(rendered[index]!.image);
        });
    });

    it('reuses the browser page-scoped raster across base, ita_old, and fra passes without re-rendering', async () => {
        const {rendered, engineImages, ensureModel} = mockBrowserOcrJobPorts(async (pageNumber) => fakePage(pageNumber));
        const encoder = new TextEncoder();
        const buildLineHocr = (word: string, withCharBoxes: boolean) =>
            encoder.encode(
                `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 600 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 370 30; x_size 20">${Array.from(
                    {length: 18},
                    (_, index) => {
                        const left = 10 + index * 20;
                        const right = left + 18;
                        if (!withCharBoxes) {
                            return `<span class='ocrx_word' id='word_1_${index + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${word}</span>`;
                        }
                        const chars = [...word];
                        const step = Math.max(1, Math.floor((right - left) / chars.length));
                        const cSpans = chars
                            .map((ch, cIdx) => {
                                const cLeft = left + cIdx * step;
                                const cRight = cIdx === chars.length - 1 ? right : cLeft + step;
                                return `<span class='ocrx_cinfo' title='x_bboxes ${cLeft} 10 ${cRight} 30; x_conf 95'>${ch}</span>`;
                            })
                            .join('');
                        return `<span class='ocrx_word' id='word_1_${index + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${cSpans}</span>`;
                    },
                ).join(' ')}</span></div></body></html>`,
            );

        const basePlain = buildLineHocr('fefto', false);
        const baseChars = buildLineHocr('fefto', true);
        const itaOldChars = buildLineHocr('ſeſto', true);
        const fraPlain = buildLineHocr('fefto', false);
        const enginePasses: string[][] = [];

        const {runBrowserOcrEngine} = await import('@app/platform/browser-api/browserOcrEngineClient');
        vi.mocked(runBrowserOcrEngine).mockImplementation(async (payload) => {
            engineImages.push(payload.image);
            enginePasses.push(payload.passes.map((pass) => pass.languages.join('+')));
            return {
                passes: payload.passes.map((pass) => {
                    if (pass.languages[0] === 'ita_old') {
                        return {stderr: '', outputs: [itaOldChars]};
                    }
                    if (pass.languages[0] === 'fra') {
                        return {stderr: '', outputs: [fraPlain]};
                    }
                    return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseChars : basePlain]};
                }),
            };
        });

        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
        await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/early-print-raster.pdf'),
            selection: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        // Page 1 renders ONCE and serves all three engine requests (base, ita_old, base_chars + fra).
        expect(rendered.map((render) => render.pageNumber)).toEqual([1]);
        expect(enginePasses).toEqual([['eng'], ['ita_old'], ['eng', 'fra']]);
        expect(engineImages).toHaveLength(3);
        for (const image of engineImages) {
            expect(image).not.toBe(rendered[0]!.image);
            expect(image).toEqual(rendered[0]!.image);
        }
        expect(ensureModel.mock.calls.map(([code]) => code)).toEqual(['eng', 'ita_old', 'fra']);
    });

    it('shares model-prep focus and prepConcurrency across concurrent per-code early-print downloads', async () => {
        const {ensureModel} = mockBrowserOcrJobPorts(async (pageNumber) => fakePage(pageNumber));
        // navigator has deviceMemory=4, hardwareConcurrency=4 -> prepConcurrency = 2.
        let inFlight = 0;
        let maxInFlight = 0;
        const gates = new Map<string, ReturnType<typeof Promise.withResolvers<void>>>();
        const callbacks = new Map<string, (progress: IOcrModelDownloadProgress) => void>();
        const started: string[] = [];
        const modelProgress = (languageCode: TOcrModelCode, receivedBytes: number): IOcrModelDownloadProgress => ({
            languageCode,
            receivedBytes,
            totalBytes: 100,
            attempt: 1,
            maxAttempts: 3,
            retrying: false,
        });

        ensureModel.mockImplementation(async (code: string, options?: {onProgress?: (progress: IOcrModelDownloadProgress) => void}) => {
            if (code === 'eng') {
                return;
            }
            started.push(code);
            inFlight += 1;
            maxInFlight = Math.max(maxInFlight, inFlight);
            const gate = Promise.withResolvers<void>();
            gates.set(code, gate);
            if (options?.onProgress) {
                callbacks.set(code, options.onProgress);
            }
            try {
                await gate.promise;
            } finally {
                inFlight -= 1;
            }
        });

        // Drive three concurrent per-code early-print preparations through runBrowserOcrJob's coordinator.
        vi.doMock('@ocr-core/recognizeOcrPages', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@ocr-core/recognizeOcrPages')>();
            return {
                ...actual,
                recognizeOcrPages: async (input: Parameters<typeof actual.recognizeOcrPages>[0]) => {
                    const itaPrep = input.prepareEarlyPrintModels(['ita_old'], input.signal);
                    const fraPrep = input.prepareEarlyPrintModels(['fra'], input.signal);
                    const latPrep = input.prepareEarlyPrintModels(['lat_dictionary'], input.signal);
                    await vi.waitFor(() => expect(started).toEqual(['ita_old', 'fra']));
                    // Third early-print download stays queued until one of the two prepConcurrency slots frees.
                    expect(maxInFlight).toBe(2);

                    callbacks.get('ita_old')!(modelProgress('ita_old', 20));
                    callbacks.get('fra')!(modelProgress('fra', 10));
                    callbacks.get('fra')!(modelProgress('fra', 50));
                    callbacks.get('ita_old')!(modelProgress('ita_old', 80));
                    gates.get('ita_old')!.resolve();
                    await itaPrep;

                    await vi.waitFor(() => expect(started).toEqual(['ita_old', 'fra', 'lat_dictionary']));
                    expect(maxInFlight).toBe(2);

                    callbacks.get('lat_dictionary')!(modelProgress('lat_dictionary', 30));
                    callbacks.get('fra')!(modelProgress('fra', 90));
                    gates.get('fra')!.resolve();
                    await fraPrep;
                    callbacks.get('lat_dictionary')!(modelProgress('lat_dictionary', 100));
                    gates.get('lat_dictionary')!.resolve();
                    await latPrep;
                    return {
                        acceptedPages: [],
                        errors: new actual.OcrJobMessages<string>(),
                        diagnostics: new actual.OcrJobMessages(),
                    };
                },
            };
        });

        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
        const modelPrepEvents: Array<{languageCode: string | undefined; receivedBytes: number}> = [];
        const phases: string[] = [];

        await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/shared-early-print-prep.pdf'),
            selection: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: (progress) => {
                phases.push(progress.phase ?? '');
                if (progress.phase === 'model-prep' && progress.modelDownload) {
                    modelPrepEvents.push({
                        languageCode: progress.languageCode,
                        receivedBytes: progress.modelDownload.receivedBytes,
                    });
                }
            },
        });

        expect(maxInFlight).toBe(2);
        // Progress never interleaves: ita_old completes focus, hands off to fra's latest (50 -> 90), then lat_dictionary (30 -> 100).
        expect(modelPrepEvents).toEqual([
            {languageCode: 'ita_old', receivedBytes: 20},
            {languageCode: 'ita_old', receivedBytes: 80},
            {languageCode: 'fra', receivedBytes: 50},
            {languageCode: 'fra', receivedBytes: 90},
            {languageCode: 'lat_dictionary', receivedBytes: 30},
            {languageCode: 'lat_dictionary', receivedBytes: 100},
        ]);
        expect(phases.at(-1)).toBe('processing');
    });

    it('reuses browser page-scoped rasters across multi-script passes, reserves model closures and chunk rasters, and releases tiles on finish or cancel', async () => {
        const closedTiles: Array<{pageNumber: number; closed: number}> = [];
        let renderCounter = 0;
        const {rendered, appended, laneRequests, ensureModel} = mockBrowserOcrJobPorts(
            async (pageNumber) => fakePage(pageNumber),
            () => {
                renderCounter += 1;
                const tracker = {pageNumber: renderCounter, closed: 0};
                closedTiles.push(tracker);
                return {
                    width: 100,
                    height: 100,
                    tiles: [
                        {
                            pageNumber: tracker.pageNumber,
                            close: () => {
                                tracker.closed += 1;
                            },
                        },
                    ],
                };
            },
        );
        vi.stubGlobal('createImageBitmap', async (tile: {pageNumber: number}) => ({
            copyOf: tile.pageNumber,
            close: vi.fn(),
        }));
        const encoder = new TextEncoder();
        const hocr = (text: string, lang: string, dir: 'ltr' | 'rtl', left: number, right: number) =>
            encoder.encode(
                `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 800 100'><div class='ocr_carea' title='bbox 10 20 780 60'><p class='ocr_par' dir='${dir}' lang='${lang}' title='bbox 10 20 780 60'><span class='ocr_line' id='line_1_1' title='bbox 10 20 780 60'><span class='ocrx_word' id='word_1_1' lang='${lang}' dir='${dir}' title='bbox ${left} 20 ${right} 60; x_wconf 95'>${text}</span></span></p></div></div></body></html>`,
            );
        const enginePasses: string[] = [];
        const {runBrowserOcrEngine} = await import('@app/platform/browser-api/browserOcrEngineClient');
        vi.mocked(runBrowserOcrEngine).mockImplementation(async (payload) => {
            const tile = (payload.image as unknown as {tiles: Array<{copyOf: number}>}).tiles[0]!;
            const lang = payload.passes[0]!.languages[0]!;
            enginePasses.push(`${tile.copyOf}:${lang}`);
            return {
                passes: [
                    {
                        stderr: '',
                        outputs: [
                            lang === 'eng' ? hocr(`Page${tile.copyOf}`, 'eng', 'ltr', 20, 140) : hocr('Ελλάδα', 'ell', 'ltr', 200, 340),
                        ],
                    },
                ],
            };
        });

        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/multilingual-rasters.pdf'),
            selection: [
                {pageNumber: requirePageNumber(1), languages: ['eng', 'ell']},
                {pageNumber: requirePageNumber(2), languages: ['eng', 'ell']},
                {pageNumber: requirePageNumber(3), languages: ['eng', 'ell']},
            ],
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        // Each page renders ONCE and streams in warm-engine ping-pong order (`1:eng`, `1:ell`, `2:ell`, `2:eng`, `3:eng`, `3:ell`).
        expect(rendered.map((entry) => entry.pageNumber)).toEqual([1, 2, 3]);
        expect(enginePasses).toEqual(['1:eng', '1:ell', '2:ell', '2:eng', '3:eng', '3:ell']);
        expect(appended).toEqual([[1, 2, 3]]);
        // Every page's owned ImageBitmap tile is closed exactly once after its script passes settle.
        expect(closedTiles.map((entry) => entry.closed)).toEqual([1, 1, 1]);
        // Model downloads and lane reservation include `ell`'s `grc` sub-language and exclude early-print models.
        expect(ensureModel.mock.calls.map(([code]) => code).sort()).toEqual(['ell', 'eng', 'grc']);
        const [, modelBytes] = laneRequests[0]!;
        expect(modelBytes).toBe(OCR_LANGUAGE_MODEL_BYTES.eng + OCR_LANGUAGE_MODEL_BYTES.ell + OCR_LANGUAGE_MODEL_BYTES.grc);

        // Now verify canceling mid-page releases the held tile and stages zero partial pages.
        const cancelController = new AbortController();
        const cancelStartTile = closedTiles.length;
        appended.length = 0;
        vi.mocked(runBrowserOcrEngine).mockImplementation(async (payload) => {
            const lang = payload.passes[0]!.languages[0]!;
            if (lang === 'ell') {
                cancelController.abort(new DOMException('User canceled', 'AbortError'));
                throw cancelController.signal.reason;
            }
            return {passes: [{stderr: '', outputs: [hocr('Hello', 'eng', 'ltr', 20, 140)]}]};
        });

        await expect(
            runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/recovery/multilingual-cancel.pdf'),
                selection: [
                    {pageNumber: requirePageNumber(1), languages: ['eng', 'ell']},
                    {pageNumber: requirePageNumber(2), languages: ['eng', 'ell']},
                ],
                options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                signal: cancelController.signal,
                emit: () => undefined,
            }),
        ).rejects.toMatchObject({name: 'AbortError'});

        expect(closedTiles.slice(cancelStartTile).map((entry) => entry.closed)).toEqual([1]);
        expect(appended).toEqual([]);
    });

    it('holds at most 1 live multi-script raster at a time on a 2 GiB device with 6 x 6000x6000 eng+heb pages', async () => {
        vi.stubGlobal('navigator', {deviceMemory: 2, hardwareConcurrency: 4});
        const actualClient = await vi.importActual<typeof import('@app/platform/browser-api/browserOcrEngineClient')>(
            '@app/platform/browser-api/browserOcrEngineClient',
        );
        let liveTiles = 0;
        let peakLiveTiles = 0;
        let renderCounter = 0;
        const makeTileImage = () => {
            renderCounter += 1;
            const pageId = renderCounter;
            liveTiles += 1;
            peakLiveTiles = Math.max(peakLiveTiles, liveTiles);
            let closed = false;
            return {
                width: 6_000,
                height: 6_000,
                tiles: [
                    {
                        pageNumber: pageId,
                        close: () => {
                            if (!closed) {
                                closed = true;
                                liveTiles -= 1;
                            }
                        },
                    },
                ],
            };
        };
        mockBrowserOcrJobPorts(
            async (pageNumber) => ({
                pageNumber,
                getTextContent: async () => ({items: []}),
                // 1440 pt x 1440 pt at 300 DPI = 6000 x 6000 px.
                getViewport: () => ({width: 1_440, height: 1_440, userUnit: 1}),
                getOperatorList: async () => ({fnArray: [], argsArray: [], sourceDpi: 300}),
                cleanup: () => undefined,
            }),
            makeTileImage,
        );
        const enginePasses: string[] = [];
        const encoder = new TextEncoder();
        const hocr = (text: string, lang: string, dir: 'ltr' | 'rtl', left: number, right: number) =>
            encoder.encode(
                `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 800 100'><div class='ocr_carea' title='bbox 10 20 780 60'><p class='ocr_par' dir='${dir}' lang='${lang}' title='bbox 10 20 780 60'><span class='ocr_line' id='line_1_1' title='bbox 10 20 780 60'><span class='ocrx_word' id='word_1_1' lang='${lang}' dir='${dir}' title='bbox ${left} 20 ${right} 60; x_wconf 95'>${text}</span></span></p></div></div></body></html>`,
            );
        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            resolveBrowserOcrLanes: actualClient.resolveBrowserOcrLanes,
            preprocessBrowserOcrRaster: vi.fn(async (payload: {image: unknown}) => ({image: payload.image})),
            runBrowserOcrEngine: vi.fn(async (payload: {image: {tiles: Array<{copyOf: number}>}; passes: Array<{languages: string[]}>}) => {
                const pageId = payload.image.tiles[0]!.copyOf;
                const lang = payload.passes[0]!.languages[0]!;
                enginePasses.push(`${pageId}:${lang}`);
                return {
                    passes: [
                        {
                            stderr: '',
                            outputs: [lang === 'eng' ? hocr(`Page${pageId}`, 'eng', 'ltr', 20, 140) : hocr('שלום', 'heb', 'rtl', 200, 320)],
                        },
                    ],
                };
            }),
        }));
        vi.stubGlobal('createImageBitmap', async (tile: {pageNumber: number}) => ({
            copyOf: tile.pageNumber,
            close: vi.fn(),
        }));

        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/low-mem-6000x6000.pdf'),
            selection: [1, 2, 3, 4, 5, 6].map((pageNumber) => ({
                pageNumber: requirePageNumber(pageNumber),
                languages: ['eng', 'heb'],
            })),
            options: {
                renderDpi: 300,
                preprocessingMode: 'off',
                supersessionPolicy: 'replace-all',
                replaceAllAcknowledged: true,
            },
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        // Streams per page on 1 lane: never holds more than 1 raster at a time, and releases each page before rendering the next.
        expect(peakLiveTiles).toBe(1);
        expect(liveTiles).toBe(0);
        expect(enginePasses).toEqual([
            '1:eng',
            '1:heb',
            '2:heb',
            '2:eng',
            '3:eng',
            '3:heb',
            '4:heb',
            '4:eng',
            '5:eng',
            '5:heb',
            '6:heb',
            '6:eng',
        ]);
    });

    it('closes the tiles it already copied when copying another tile of the page fails', async () => {
        const lateCopy = {close: vi.fn()};
        // The good tile's copy settles after the bad tile's copy has failed.
        vi.stubGlobal(
            'createImageBitmap',
            vi.fn((tile: {name: string}) =>
                tile.name === 'bad'
                    ? Promise.reject(new Error('tile copy failed'))
                    : new Promise((resolve) => setTimeout(() => resolve(lateCopy), 20)),
            ),
        );
        const pageTiles = [
            {name: 'good', close: vi.fn()},
            {name: 'bad', close: vi.fn()},
        ];
        const {engineImages} = mockBrowserOcrJobPorts(
            async (pageNumber) => fakePage(pageNumber),
            () => ({width: 100, height: 100, tiles: pageTiles}),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

        await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/tile-copy.pdf'),
            selection: jobPages(1),
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: () => undefined,
        }).catch(() => undefined);

        expect(engineImages).toEqual([]);
        await vi.waitFor(() => expect(lateCopy.close).toHaveBeenCalledOnce());
        // The page still releases its own raster once it settles.
        expect(pageTiles[0]!.close).toHaveBeenCalledOnce();
        expect(pageTiles[1]!.close).toHaveBeenCalledOnce();
    });

    it.each(['written', 'nothing-written'] as const)(
        'counts the messages recognition itself dropped when the job ends %s',
        async (ending) => {
            const text = 'This page already carries a readable text layer that OCR keeps as it is.';
            mockBrowserOcrJobPorts(async (pageNumber) =>
                ending === 'written'
                    ? fakePage(pageNumber)
                    : fakePage(pageNumber, {getTextContent: async () => ({items: [{str: text, hasEOL: false}] as never[]})}),
            );
            // Recognition's bounded collectors report three errors and two diagnostics past their bound.
            vi.doMock('@ocr-core/recognizeOcrPages', async (importOriginal) => {
                const actual = await importOriginal<typeof import('@ocr-core/recognizeOcrPages')>();
                return {
                    ...actual,
                    recognizeOcrPages: async (...args: Parameters<typeof actual.recognizeOcrPages>) => {
                        const result = await actual.recognizeOcrPages(...args);
                        result.errors.omitted += 3;
                        result.diagnostics.omitted += 2;
                        return result;
                    },
                };
            });
            const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef(`browser://documents/recovery/omitted-${ending}.pdf`),
                selection: jobPages(2),
                options: {},
                signal: new AbortController().signal,
                emit: () => undefined,
            });

            expect(outcome.kind).toBe(ending);
            expect(outcome.omittedCount).toBe(5);
        },
    );
});

describe('browser OCR terminal progress', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    it.each(['written', 'failed'] as const)(
        'ends a %s run with the counts of the pages it recognized, not the whole selection',
        async (ending) => {
            vi.doMock('@app/platform/browserDocumentStore', () => ({
                browserDocumentStore: {commitAppend: vi.fn(async () => undefined), discardAppend: vi.fn(async () => undefined)},
            }));
            vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
                canStoreBrowserOcrModels: () => true,
                hasCachedOcrModel: vi.fn(async () => true),
            }));
            // Of ten selected pages, six keep their own text: four are recognized.
            vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
                runBrowserOcrJob: vi.fn(async ({emit}: {emit: (progress: object) => void}) => {
                    emit({currentPage: 7, processedCount: 3, totalPages: 4, phase: 'processing', status: 'running'});
                    if (ending === 'failed') {
                        throw new Error('Writing the searchable layer failed');
                    }
                    emit({currentPage: 9, processedCount: 4, totalPages: 4, phase: 'merging', status: 'running'});
                    return {
                        kind: 'written' as const,
                        lease: 'lease-1',
                        length: 150,
                        sha256: 'b'.repeat(64),
                        sourceRevisionToken: 'drt1:browser:doc:1',
                        errors: [],
                        diagnostics: [],
                    };
                }),
            }));
            const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
            const requestId = requireRequestId(`ocr-counts-${ending}`);
            const statuses: Array<{status: string | undefined; processedCount: number; totalPages: number}> = [];
            const completed = Promise.withResolvers<void>();
            const stopProgress = browserOcrCapability.onProgress((progress) => {
                if (progress.requestId === requestId) {
                    statuses.push({status: progress.status, processedCount: progress.processedCount, totalPages: progress.totalPages});
                }
            });
            const stopComplete = browserOcrCapability.onComplete((result) => {
                if (result.requestId === requestId) {
                    completed.resolve();
                }
            });
            try {
                const started = await browserOcrCapability.createSearchablePdf(
                    requireDocumentRef(`browser://documents/counts-${ending}/in.pdf`),
                    jobPages(10),
                    requestId,
                );
                expect(started.started).toBe(true);
                await completed.promise;
            } finally {
                stopProgress();
                stopComplete();
            }

            expect(statuses.at(-1)).toEqual(
                ending === 'written'
                    ? {status: 'success', processedCount: 4, totalPages: 4}
                    : {status: 'failed', processedCount: 3, totalPages: 4},
            );
        },
    );
});

describe('browser OCR model cache self-heal', () => {
    const code = 'eng';
    const pinned = new Uint8Array(OCR_LANGUAGE_MODEL_BYTES[code]);

    beforeEach(() => {
        vi.resetModules();
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    /**
     * A Cache Storage holding `stored` for the model, and a GitHub that serves
     * `served`. `heldMatch` answers that lookup with what the entry held when
     * it was asked, only once its gate opens.
     */
    function stubModelStorage(stored: Uint8Array | null, served: Uint8Array, heldMatch?: {call: number; gate: Promise<void>}) {
        const entries = new Map<string, Uint8Array>(stored ? [['model', stored]] : []);
        let matches = 0;
        const fetchModel = vi.fn(async () => new Response(served.slice() as Uint8Array<ArrayBuffer>));
        vi.stubGlobal('fetch', fetchModel);
        vi.stubGlobal('navigator', {});
        vi.stubGlobal('caches', {
            open: async () => ({
                match: async () => {
                    const bytes = entries.get('model');
                    matches += 1;
                    if (matches === heldMatch?.call) {
                        await heldMatch.gate;
                    }
                    return bytes === undefined ? undefined : new Response(bytes.slice() as Uint8Array<ArrayBuffer>);
                },
                put: async (_url: string, response: Response) => {
                    entries.set('model', new Uint8Array(await response.arrayBuffer()));
                },
                delete: async () => entries.delete('model'),
            }),
        });
        // The pinned digest is the registry's; only these bytes have it.
        vi.doMock('@app/platform/browser/browserStagedArtifact', () => ({
            sha256Hex: async (bytes: Uint8Array) =>
                bytes.byteLength === pinned.byteLength && bytes.every((byte) => byte === 0) ? OCR_LANGUAGE_MODEL_SHA256[code] : 'damaged',
        }));
        return {entries, fetchModel};
    }

    it('downloads a damaged cached model again once and returns the pinned bytes', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const {entries, fetchModel} = stubModelStorage(damaged, pinned);
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        const bytes = await readCachedOcrModel(code);

        expect(bytes.every((byte) => byte === 0)).toBe(true);
        expect(fetchModel).toHaveBeenCalledOnce();
        expect(entries.get('model')!.every((byte) => byte === 0)).toBe(true);
        // The healed entry now reads without another download.
        await readCachedOcrModel(code);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('lets a reader that finds the entry gone mid-repair join that download and read the replacement', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const {entries, fetchModel} = stubModelStorage(damaged, pinned);
        const served = Promise.withResolvers<void>();
        fetchModel.mockImplementation(async () => {
            await served.promise;
            return new Response(pinned.slice() as Uint8Array<ArrayBuffer>);
        });
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        const repairing = readCachedOcrModel(code);
        await vi.waitFor(() => expect(fetchModel).toHaveBeenCalledOnce());
        expect(entries.has('model')).toBe(false);
        // A sibling worker reads the model while its repair downloads.
        const sibling = readCachedOcrModel(code);
        served.resolve();

        const [first, second] = await Promise.all([repairing, sibling]);
        expect(first.every((byte) => byte === 0)).toBe(true);
        expect(second.every((byte) => byte === 0)).toBe(true);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('lets a separate worker context wait on navigator.locks when another worker deleted a damaged model mid-repair', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const {entries, fetchModel} = stubModelStorage(damaged, pinned);
        const lockQueues = new Map<string, Promise<void>>();
        vi.stubGlobal('navigator', {
            locks: {
                request: async <T>(name: string, _options: unknown, callback: () => Promise<T>): Promise<T> => {
                    const previous = lockQueues.get(name) ?? Promise.resolve();
                    const release = Promise.withResolvers<void>();
                    lockQueues.set(
                        name,
                        previous.then(() => release.promise),
                    );
                    await previous;
                    try {
                        return await callback();
                    } finally {
                        release.resolve();
                    }
                },
            },
        });
        const served = Promise.withResolvers<void>();
        fetchModel.mockImplementation(async () => {
            await served.promise;
            return new Response(pinned.slice() as Uint8Array<ArrayBuffer>);
        });

        const workerA = await import('@app/platform/browser-api/browserOcrModels');
        vi.resetModules();
        const workerB = await import('@app/platform/browser-api/browserOcrModels');

        const repairing = workerA.readCachedOcrModel(code);
        await vi.waitFor(() => expect(fetchModel).toHaveBeenCalledOnce());
        expect(entries.has('model')).toBe(false);

        const siblingWorkerRead = workerB.readCachedOcrModel(code);
        served.resolve();

        const [first, second] = await Promise.all([repairing, siblingWorkerRead]);
        expect(first.every((byte) => byte === 0)).toBe(true);
        expect(second.every((byte) => byte === 0)).toBe(true);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('fails a read of a model never downloaded without downloading it', async () => {
        const {fetchModel} = stubModelStorage(null, pinned);
        const {readCachedOcrModel, BrowserOcrModelError} = await import('@app/platform/browser-api/browserOcrModels');

        const read = readCachedOcrModel(code);

        await expect(read).rejects.toThrow('is not downloaded');
        await expect(read).rejects.toBeInstanceOf(BrowserOcrModelError);
        await expect(read).rejects.toMatchObject({retryable: true});
        expect(fetchModel).not.toHaveBeenCalled();
    });

    it('lets a read of a missing model join the download already in flight', async () => {
        const {fetchModel} = stubModelStorage(null, pinned);
        const served = Promise.withResolvers<void>();
        fetchModel.mockImplementation(async () => {
            await served.promise;
            return new Response(pinned.slice() as Uint8Array<ArrayBuffer>);
        });
        const {ensureBrowserOcrModel, readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        const downloading = ensureBrowserOcrModel(code);
        await vi.waitFor(() => expect(fetchModel).toHaveBeenCalledOnce());
        const read = readCachedOcrModel(code);
        served.resolve();

        await downloading;
        expect((await read).every((byte) => byte === 0)).toBe(true);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('lets a canceled reader queued behind an active repair abort immediately without waiting for it', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const {fetchModel} = stubModelStorage(damaged, pinned);
        const served = Promise.withResolvers<void>();
        fetchModel.mockImplementation(async () => {
            await served.promise;
            return new Response(pinned.slice() as Uint8Array<ArrayBuffer>);
        });
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        const repairing = readCachedOcrModel(code);
        await vi.waitFor(() => expect(fetchModel).toHaveBeenCalledOnce());

        const canceled = new AbortController();
        const queued = readCachedOcrModel(code, canceled.signal);
        canceled.abort();
        await expect(queued).rejects.toMatchObject({name: 'AbortError'});

        served.resolve();
        expect((await repairing).every((byte) => byte === 0)).toBe(true);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('keeps the repair a faster reader stored when a slower reader of the same damaged entry finishes', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const slowLookup = Promise.withResolvers<void>();
        // The second reader's lookup gets the damaged bytes, answered only after the first reader's repair.
        const {entries, fetchModel} = stubModelStorage(damaged, pinned, {call: 2, gate: slowLookup.promise});
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        const fast = readCachedOcrModel(code);
        const slow = readCachedOcrModel(code);
        expect((await fast).every((byte) => byte === 0)).toBe(true);
        slowLookup.resolve();

        expect((await slow).every((byte) => byte === 0)).toBe(true);
        expect(fetchModel).toHaveBeenCalledOnce();
        expect(entries.get('model')!.every((byte) => byte === 0)).toBe(true);
    });

    it('fails the read when the download that heals it is not the pinned model', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const {entries, fetchModel} = stubModelStorage(damaged, new Uint8Array(pinned.byteLength + 1));
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        await expect(readCachedOcrModel(code)).rejects.toThrow('larger than the pinned model');
        expect(fetchModel).toHaveBeenCalledOnce();
        // The damaged entry is gone, so the next run downloads it again.
        expect(entries.has('model')).toBe(false);
    });
});

describe('browser document text catalog requests', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    function mockCatalogDocument(
        pageCount: number,
        textOf: (pageNumber: number) => string,
        getPageGate?: Promise<void>,
        // Holds the revision check that follows the last page.
        finalRevisionCheck?: {started: () => void; gate: Promise<void>},
        pdfjs: {getTextContent?: () => Promise<unknown>; cleanup?: () => void; destroy?: () => Promise<void>} = {},
    ) {
        const opened: number[] = [];
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                assertDocumentRevisionCurrent: async () => {
                    if (opened.length === pageCount && finalRevisionCheck) {
                        finalRevisionCheck.started();
                        await finalRevisionCheck.gate;
                    }
                },
                readableBlob: async () => new Blob([new Uint8Array(10)]),
            },
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({format: 'evb-pdf-ocr-text-visibility', schemaVersion: 4, pages: []})),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                numPages: pageCount,
                getPage: async (pageNumber: number) => {
                    opened.push(pageNumber);
                    await getPageGate;
                    return {
                        getTextContent: pdfjs.getTextContent ?? (async () => ({items: [{str: textOf(pageNumber), hasEOL: false}]})),
                        cleanup: pdfjs.cleanup ?? (() => undefined),
                    };
                },
                loadingTask: {destroy: pdfjs.destroy ?? (async () => undefined)},
            })),
        }));
        return {opened};
    }

    const ref = requireDocumentRef('browser://documents/catalog/book.pdf');
    const revision = requireDocumentRevisionToken('drt1:browser:doc:1');

    it('stops a catalog read when its request is canceled', async () => {
        const gate = Promise.withResolvers<void>();
        const {opened} = mockCatalogDocument(3, () => 'text', gate.promise);
        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
        const requestId = requireRequestId('ocr-catalog-1');

        const read = browserOcrCapability.resolveDocumentTextCatalog(ref, revision, undefined, requestId);
        await vi.waitFor(() => expect(opened).toEqual([1]));
        await expect(browserOcrCapability.cancel(requestId)).resolves.toEqual({canceled: true});
        await expect(read).rejects.toMatchObject({name: 'AbortError'});
        gate.resolve();
        // A finished read is no longer cancelable.
        await expect(browserOcrCapability.cancel(requestId)).resolves.toMatchObject({canceled: false});
        expect(opened).toEqual([1]);
    });

    it.each(['snapshot', 'window'] as const)(
        'rejects a %s read canceled after its last page, while its revision check was still running',
        async (kind) => {
            const checking = Promise.withResolvers<void>();
            const gate = Promise.withResolvers<void>();
            const {opened} = mockCatalogDocument(2, () => 'text', undefined, {started: checking.resolve, gate: gate.promise});
            const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
            const requestId = requireRequestId(`ocr-catalog-late-${kind}`);

            const read =
                kind === 'snapshot'
                    ? browserOcrCapability.resolveDocumentTextCatalog(ref, revision, undefined, requestId)
                    : browserOcrCapability.resolveDocumentTextCatalogWindow(ref, revision, 1, 2, 2, requestId);
            void read.catch(() => undefined);
            await checking.promise;
            expect(opened).toEqual([1, 2]);
            await expect(browserOcrCapability.cancel(requestId)).resolves.toEqual({canceled: true});
            gate.resolve();

            await expect(read).rejects.toMatchObject({name: 'AbortError'});
        },
    );

    it('refuses an OCR job whose request id a running catalog read holds', async () => {
        const gate = Promise.withResolvers<void>();
        const {opened} = mockCatalogDocument(1, () => 'text', gate.promise);
        vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});
        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
        const requestId = requireRequestId('ocr-catalog-shared-id');

        const read = browserOcrCapability.resolveDocumentTextCatalog(ref, revision, undefined, requestId);
        await vi.waitFor(() => expect(opened).toEqual([1]));
        const started = await browserOcrCapability.createSearchablePdf(
            requireDocumentRef('browser://documents/catalog/other.pdf'),
            jobPages(1),
            requestId,
        );

        expect(started).toMatchObject({started: false});
        // The id still names the catalog read, which a cancel stops.
        await expect(browserOcrCapability.cancel(requestId)).resolves.toEqual({canceled: true});
        gate.resolve();
        await expect(read).rejects.toMatchObject({name: 'AbortError'});
    });

    it('rejects a read canceled during its text extraction at once, though PDF.js never settles the text or the destroy', async () => {
        const extracting = Promise.withResolvers<void>();
        // As after PDF.js terminates a worker task: its text stream neither
        // closes nor fails, and a wedged worker never answers the destroy.
        const getTextContent = vi.fn(() => {
            extracting.resolve();
            return new Promise<never>(() => undefined);
        });
        const cleanup = vi.fn();
        const destroy = vi.fn(() => new Promise<void>(() => undefined));
        mockCatalogDocument(2, () => 'text', undefined, undefined, {getTextContent, cleanup, destroy});
        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
        const requestId = requireRequestId('ocr-catalog-text-abort');

        const read = browserOcrCapability.resolveDocumentTextCatalog(ref, revision, undefined, requestId);
        void read.catch(() => undefined);
        await extracting.promise;
        await expect(browserOcrCapability.cancel(requestId)).resolves.toEqual({canceled: true});

        await expect(read).rejects.toMatchObject({name: 'AbortError'});
        expect(getTextContent).toHaveBeenCalledOnce();
        expect(cleanup).toHaveBeenCalledOnce();
        expect(destroy).toHaveBeenCalledOnce();
    });

    it('fails a document over the text bound once its read passes the bound, without reading the rest', async () => {
        // Distinct words, so no repeated-text rule shortens a page: about 90,000 characters each.
        const textOf = (pageNumber: number) => Array.from({length: 9_000}, (_, index) => `p${pageNumber}w${index}`).join(' ');
        let total = 0;
        let overPage = 0;
        while (total <= MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH) {
            overPage += 1;
            total += textOf(overPage).length;
        }
        const {opened} = mockCatalogDocument(1_000, textOf);
        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');

        await expect(browserOcrCapability.resolveDocumentTextCatalog(ref, revision)).rejects.toThrow(RangeError);
        // The read stops on the exact page that crosses the bound (accounting for
        // both page text and structured layout text), well before the end of the document.
        expect(opened.length).toBeGreaterThan(0);
        expect(opened.length).toBeLessThanOrEqual(overPage);
        expect(opened.length).toBeLessThan(1_000);
    });

    it('reads cropped-only authored text via whole-page catalog mode and preserves pure EVB OCR text when PDF.js has no glyphs', async () => {
        const textOptionsSeen: Array<Record<string, unknown> | undefined> = [];
        const opened: number[] = [];
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                assertDocumentRevisionCurrent: async () => undefined,
                readableBlob: async () => new Blob([new Uint8Array(10)]),
            },
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 3,
                pages: [
                    {
                        pageNumber: 1,
                        evbOcrLayer: false,
                        paintedText: true,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: null,
                    },
                    {
                        pageNumber: 2,
                        evbOcrLayer: true,
                        paintedText: false,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: [{block: 0, text: 'Pure EVB OCR survives', left: 10, right: 200, baseline: 100, size: 12}],
                    },
                ],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                numPages: 2,
                getPage: async (pageNumber: number) => {
                    opened.push(pageNumber);
                    return {
                        getTextContent: async (options?: Record<string, unknown>) => {
                            textOptionsSeen.push(options);
                            return {
                                items:
                                    pageNumber === 1 && options?.textBox === 'media'
                                        ? [{str: 'CROPPED AUTHORED TEXT', dir: 'ltr', hasEOL: false}]
                                        : [],
                            };
                        },
                        cleanup: () => undefined,
                    };
                },
                loadingTask: {destroy: async () => undefined},
            })),
        }));

        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
        const snapshot = await browserOcrCapability.resolveDocumentTextCatalog(ref, revision);

        expect(snapshot.pageCount).toBe(2);
        expect(snapshot.pages).toEqual([
            expect.objectContaining({pageNumber: 1, text: 'CROPPED AUTHORED TEXT', source: 'pdf-native'}),
            expect.objectContaining({
                pageNumber: 2,
                text: 'Pure EVB OCR survives',
                source: 'pdf-native',
                layout: {regions: [{columns: [['Pure EVB OCR survives']], direction: 'ltr'}]},
            }),
        ]);
        // Page 2 bypassed PDF.js entirely via pure EVB visibility lines.
        expect(opened).toEqual([1]);
        expect(textOptionsSeen).toEqual([
            {
                textBox: 'media',
                applyActualText: true,
                includeAnnotationText: true,
                disableNormalization: true,
            },
        ]);
    });
});
