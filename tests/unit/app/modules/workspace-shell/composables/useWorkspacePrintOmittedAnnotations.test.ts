import {Window} from 'happy-dom';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {effectScope, ref} from 'vue';
import {requireDocumentRef} from '@contracts/documentRef';
import type {IPdfPrintLayoutReportEvent} from '@contracts/electronApiDocuments';

const mocks = vi.hoisted(() => ({
    toastAdd: vi.fn((_opts?: Record<string, unknown>) => ({id: 'toast-1'})),
    toastRemove: vi.fn(),
    presentFailureToast: vi.fn(),
    printPdfPath: vi.fn(),
    printPdfData: vi.fn(),
    statFile: vi.fn(),
    readFile: vi.fn(),
    readFileRange: vi.fn(),
    cancelPdfPrint: vi.fn(async () => ({canceled: true})),
    onNativePrintDialogOpened: vi.fn(() => () => undefined),
    layoutReportListener: null as ((event: IPdfPrintLayoutReportEvent) => void) | null,
    preparePdfForBrowserPrint: vi.fn(),
    openBrowserPrintableRevision: vi.fn(),
    renderPdfPagesForBrowserPrint: vi.fn(),
}));

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, unknown>) => (params ? `${key}:${JSON.stringify(params)}` : key),
    }),
}));

vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({
        presentFailureToast: mocks.presentFailureToast,
    }),
}));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentPdfCapability: () => ({
        printPdfPath: mocks.printPdfPath,
        printPdfData: mocks.printPdfData,
        cancelPdfPrint: mocks.cancelPdfPrint,
        onNativePrintDialogOpened: mocks.onNativePrintDialogOpened,
        onPrintLayoutReport: (callback: (event: IPdfPrintLayoutReportEvent) => void) => {
            mocks.layoutReportListener = callback;
            return () => {
                if (mocks.layoutReportListener === callback) {
                    mocks.layoutReportListener = null;
                }
            };
        },
    }),
    isNativePrintCapabilityUnavailable: () => false,
    getDocumentFilesCapability: () => ({
        statFile: mocks.statFile,
        readFile: mocks.readFile,
        readFileRange: mocks.readFileRange,
    }),
}));

vi.mock('@app/modules/pdf-viewer/public', () => ({
    isPathPdfSource: (source: unknown) => typeof source === 'object' && source !== null && 'kind' in source && source.kind === 'path',
}));

vi.mock('@app/platform/browser-api/public', () => ({
    preparePdfForBrowserPrint: mocks.preparePdfForBrowserPrint,
    openBrowserPrintableRevision: mocks.openBrowserPrintableRevision,
}));

vi.mock('@app/utils/pdfPrint', () => ({
    renderPdfPagesForBrowserPrint: mocks.renderPdfPagesForBrowserPrint,
    waitForPrintPaint: async () => undefined,
}));

vi.stubGlobal('useToast', () => ({
    add: mocks.toastAdd,
    remove: mocks.toastRemove,
}));

import {useWorkspacePrint} from '@app/modules/workspace-shell/composables/useWorkspacePrint';

describe('useWorkspacePrint pre-dialog omitted-annotation warnings', () => {
    afterEach(() => {
        vi.clearAllMocks();
        mocks.layoutReportListener = null;
    });

    it('shows the omitted-annotations toast before printPdfPath resolves and does not double-toast on completion', async () => {
        const pendingPrint = Promise.withResolvers<{
            success: boolean;
            layoutReport: IPdfPrintLayoutReportEvent['layoutReport'];
        }>();
        let capturedRequestId: IPdfPrintLayoutReportEvent['requestId'] | undefined;
        mocks.printPdfPath.mockImplementationOnce(
            async (_path, _fileName, options?: {requestId?: IPdfPrintLayoutReportEvent['requestId']}) => {
                capturedRequestId = options?.requestId;
                return pendingPrint.promise;
            },
        );

        const scope = effectScope();
        let printApi!: ReturnType<typeof useWorkspacePrint>;
        scope.run(() => {
            const path = requireDocumentRef('/tmp/annotated.pdf');
            printApi = useWorkspacePrint({
                totalPages: ref(2),
                sourcePdf: ref({kind: 'path', path, size: 1024}),
                workingCopyPath: ref(path),
                fileName: ref('annotated.pdf'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: vi.fn(async () => null),
            });
        });

        const submitPromise = printApi.handlePrintDialogSubmit({
            viewMode: 'facing',
            orientation: 'auto',
        });

        await vi.waitFor(() => {
            expect(mocks.printPdfPath).toHaveBeenCalledTimes(1);
            expect(mocks.layoutReportListener).not.toBeNull();
            expect(capturedRequestId).toBeDefined();
        });

        const layoutReport: IPdfPrintLayoutReportEvent['layoutReport'] = {
            omittedAnnotationCount: 3,
            warnings: [
                {
                    code: 'annotation-appearance-omitted',
                    pageNumber: 1,
                    annotationIndex: 2,
                    reason: 'unsupported-annotation',
                },
            ],
        };

        // Main emits the layout report before opening the OS print dialog (while printPdfPath is still pending).
        mocks.layoutReportListener!({requestId: capturedRequestId!, layoutReport});

        const warningCallsBeforeFinish = mocks.toastAdd.mock.calls.filter(([arg]) => arg?.title === 'print.omittedAnnotationsTitle');
        expect(warningCallsBeforeFinish).toHaveLength(1);
        expect(warningCallsBeforeFinish[0]?.[0]).toMatchObject({
            color: 'warning',
            title: 'print.omittedAnnotationsTitle',
            description: 'print.omittedAnnotationsDescription:{"count":3}',
        });

        // Resolving printPdfPath with the same layoutReport must NOT emit a duplicate warning toast.
        pendingPrint.resolve({success: true, layoutReport});
        await submitPromise;

        const warningCallsAfterFinish = mocks.toastAdd.mock.calls.filter(([arg]) => arg?.title === 'print.omittedAnnotationsTitle');
        expect(warningCallsAfterFinish).toHaveLength(1);
        scope.stop();
    });

    it('prepares original-size browser Current Page and >5,000-page All prints through preparePdfForBrowserPrint and renders in hidden frame', async () => {
        const browserWindow = new Window({settings: {disableIframePageLoading: true}});
        vi.stubGlobal('window', browserWindow);
        vi.stubGlobal('document', browserWindow.document);
        const framePrints: number[] = [];
        Reflect.set(browserWindow, 'print', () => framePrints.push(1));
        const append = browserWindow.document.body.append.bind(browserWindow.document.body);
        vi.spyOn(browserWindow.document.body, 'append').mockImplementation((...nodes) => {
            append(...nodes);
            queueMicrotask(() => {
                const frame = browserWindow.document.querySelector('iframe');
                if (frame?.contentWindow) {
                    Reflect.set(frame.contentWindow, 'print', () => framePrints.push(1));
                }
                frame?.dispatchEvent(new browserWindow.Event('load'));
            });
        });

        const scope = effectScope();
        try {
            const sourceBlob = new Blob([Uint8Array.of(1, 2, 3)], {type: 'application/pdf'});
            const preparedBlob = new Blob([Uint8Array.of(1, 2, 3, 4)], {type: 'application/pdf'});
            let disposeCount = 0;
            let assertCount = 0;
            const totalPages = ref(2);
            const printApi = scope.run(() =>
                useWorkspacePrint({
                    totalPages,
                    sourcePdf: ref(null),
                    workingCopyPath: ref(requireDocumentRef('browser://documents/print-current.pdf')),
                    fileName: ref('print-current.pdf'),
                    hasPendingUnsavedChanges: ref(false),
                    getPrintableSourceData: vi.fn(async () => null),
                    createPrintableSourceBlob: async () => ({
                        blob: sourceBlob,
                        assertCurrent: async () => {
                            assertCount += 1;
                        },
                        dispose: async () => {
                            disposeCount += 1;
                        },
                    }),
                }),
            )!;

            mocks.preparePdfForBrowserPrint.mockResolvedValueOnce({
                kind: 'source',
                blob: preparedBlob,
                pageNumbers: [2],
                pageCount: 2,
                report: {omittedAnnotationCount: 0, warnings: []},
            });
            mocks.renderPdfPagesForBrowserPrint.mockResolvedValueOnce(undefined);

            await printApi.handlePrintDialogSubmit({
                pageNumbers: [2],
                viewMode: 'single',
                orientation: 'auto',
            });

            expect(mocks.preparePdfForBrowserPrint).toHaveBeenCalledWith(
                expect.objectContaining({
                    mode: 'original-size',
                    source: sourceBlob,
                    pageNumbers: [2],
                }),
            );
            expect(mocks.renderPdfPagesForBrowserPrint).toHaveBeenCalledWith(
                expect.anything(),
                preparedBlob,
                expect.objectContaining({pageNumbers: [2]}),
            );
            expect(mocks.printPdfData).not.toHaveBeenCalled();
            expect(assertCount).toBeGreaterThanOrEqual(2);
            expect(disposeCount).toBe(1);
            expect(framePrints).toHaveLength(1);

            // >5,000-page All/Single/Auto also prepares appearances instead of bypassing straight to raw source data.
            totalPages.value = 5_001;
            mocks.preparePdfForBrowserPrint.mockResolvedValueOnce({
                kind: 'source',
                blob: preparedBlob,
                pageCount: 5_001,
                report: {omittedAnnotationCount: 0, warnings: []},
            });
            mocks.renderPdfPagesForBrowserPrint.mockResolvedValueOnce(undefined);

            await printApi.handlePrintDialogSubmit({
                viewMode: 'single',
                orientation: 'auto',
            });

            expect(mocks.preparePdfForBrowserPrint).toHaveBeenLastCalledWith(
                expect.objectContaining({
                    mode: 'original-size',
                    source: sourceBlob,
                }),
            );
            expect(mocks.renderPdfPagesForBrowserPrint).toHaveBeenLastCalledWith(
                expect.anything(),
                preparedBlob,
                expect.not.objectContaining({pageNumbers: expect.anything()}),
            );
            expect(mocks.printPdfData).not.toHaveBeenCalled();
            expect(disposeCount).toBe(2);
            expect(framePrints).toHaveLength(2);
        } finally {
            scope.stop();
            await browserWindow.happyDOM.close();
            vi.unstubAllGlobals();
            vi.stubGlobal('useToast', () => ({
                add: mocks.toastAdd,
                remove: mocks.toastRemove,
            }));
        }
    });

    it('surfaces preparation failure before any frame handoff and disposes the source Blob on source replacement', async () => {
        const browserWindow = new Window({settings: {disableIframePageLoading: true}});
        vi.stubGlobal('window', browserWindow);
        vi.stubGlobal('document', browserWindow.document);
        const printSpy = vi.fn();
        Reflect.set(browserWindow, 'print', printSpy);
        vi.spyOn(console, 'error').mockImplementation(() => undefined);

        const scope = effectScope();
        try {
            const sourcePdf = ref<null | {kind: 'path'; path: ReturnType<typeof requireDocumentRef>; size: number}>(null);
            const workingCopyPath = ref<string | null>(requireDocumentRef('browser://documents/doc-a.pdf'));
            let disposed = 0;
            const printApi = scope.run(() =>
                useWorkspacePrint({
                    totalPages: ref(2),
                    sourcePdf,
                    workingCopyPath,
                    fileName: ref('doc-a.pdf'),
                    hasPendingUnsavedChanges: ref(false),
                    getPrintableSourceData: vi.fn(async () => null),
                    createPrintableSourceBlob: async () => ({
                        blob: new Blob([Uint8Array.of(1, 2)], {type: 'application/pdf'}),
                        dispose: async () => {
                            disposed += 1;
                        },
                    }),
                }),
            )!;

            mocks.preparePdfForBrowserPrint.mockRejectedValueOnce(new Error('Appearance engine failed'));
            await printApi.handlePrintDialogSubmit({
                pageNumbers: [1],
                viewMode: 'single',
                orientation: 'auto',
            });
            expect(mocks.presentFailureToast).toHaveBeenCalledTimes(1);
            expect(browserWindow.document.querySelectorAll('iframe')).toHaveLength(0);
            expect(printSpy).not.toHaveBeenCalled();
            expect(disposed).toBe(1);

            // Replacing the document while preparation is in flight aborts cleanly, disposes the Blob, and never prints.
            const pendingPrep = Promise.withResolvers<{
                kind: 'source';
                blob: Blob;
                pageNumbers: number[];
                pageCount: number;
                report: {omittedAnnotationCount: number; warnings: []};
            }>();
            mocks.preparePdfForBrowserPrint.mockReturnValueOnce(pendingPrep.promise);
            const inFlight = printApi.handlePrintDialogSubmit({
                pageNumbers: [1],
                viewMode: 'single',
                orientation: 'auto',
            });
            await vi.waitFor(() => expect(mocks.preparePdfForBrowserPrint).toHaveBeenCalledTimes(2));
            workingCopyPath.value = requireDocumentRef('browser://documents/doc-b.pdf');
            pendingPrep.resolve({
                kind: 'source',
                blob: new Blob([Uint8Array.of(1, 2)], {type: 'application/pdf'}),
                pageNumbers: [1],
                pageCount: 2,
                report: {omittedAnnotationCount: 0, warnings: []},
            });
            await inFlight;
            expect(disposed).toBe(2);
            expect(printSpy).not.toHaveBeenCalled();
            expect(mocks.presentFailureToast).toHaveBeenCalledTimes(1);
        } finally {
            scope.stop();
            await browserWindow.happyDOM.close();
            vi.unstubAllGlobals();
            vi.stubGlobal('useToast', () => ({
                add: mocks.toastAdd,
                remove: mocks.toastRemove,
            }));
        }
    });
    /** A hidden-frame browser print environment; returns the frame print handoffs and a teardown. */
    function stubBrowserPrintWindow() {
        const browserWindow = new Window({settings: {disableIframePageLoading: true}});
        vi.stubGlobal('window', browserWindow);
        vi.stubGlobal('document', browserWindow.document);
        const framePrints: number[] = [];
        Reflect.set(browserWindow, 'print', () => framePrints.push(1));
        const append = browserWindow.document.body.append.bind(browserWindow.document.body);
        vi.spyOn(browserWindow.document.body, 'append').mockImplementation((...nodes) => {
            append(...nodes);
            queueMicrotask(() => {
                const frame = browserWindow.document.querySelector('iframe');
                if (frame?.contentWindow) {
                    Reflect.set(frame.contentWindow, 'print', () => framePrints.push(1));
                }
                frame?.dispatchEvent(new browserWindow.Event('load'));
            });
        });
        return {
            framePrints,
            document: browserWindow.document,
            afterPrint: () => browserWindow.dispatchEvent(new browserWindow.Event('afterprint')),
            async close() {
                await browserWindow.happyDOM.close();
                vi.unstubAllGlobals();
                vi.stubGlobal('useToast', () => ({
                    add: mocks.toastAdd,
                    remove: mocks.toastRemove,
                }));
            },
        };
    }

    it('composes a noncontiguous browser print from the source Blob and prints the laid-out Blob without copying bytes', async () => {
        const browser = stubBrowserPrintWindow();
        const scope = effectScope();
        try {
            const sourceBlob = new Blob([Uint8Array.of(1, 2, 3)], {type: 'application/pdf'});
            const laidOutBlob = new Blob([Uint8Array.of(4, 5, 6)], {type: 'application/pdf'});
            const events: string[] = [];
            const getPrintableSourceData = vi.fn(async () => null);
            const printApi = scope.run(() =>
                useWorkspacePrint({
                    totalPages: ref(4),
                    sourcePdf: ref(null),
                    workingCopyPath: ref(requireDocumentRef('browser://documents/dirty.pdf')),
                    fileName: ref('dirty.pdf'),
                    hasPendingUnsavedChanges: ref(true),
                    getPrintableSourceData,
                    createPrintableSourceBlob: async () => ({
                        blob: sourceBlob,
                        assertCurrent: async () => {
                            events.push('assert-source');
                        },
                        dispose: async () => {
                            events.push('dispose-snapshot');
                        },
                    }),
                }),
            )!;
            mocks.preparePdfForBrowserPrint.mockResolvedValueOnce({
                kind: 'composed',
                blob: laidOutBlob,
                pageCount: 1,
                report: {
                    omittedAnnotationCount: 2,
                    warnings: [{code: 'annotation-appearance-omitted', pageNumber: 4, annotationIndex: 1, reason: 'unsupported-widget'}],
                },
                release: async () => {
                    events.push('release-layout');
                },
            });
            mocks.renderPdfPagesForBrowserPrint.mockImplementationOnce(async () => {
                events.push('render');
            });

            await printApi.handlePrintDialogSubmit({pageNumbers: [1, 4], viewMode: 'facing', orientation: 'landscape'});

            expect(mocks.preparePdfForBrowserPrint).toHaveBeenCalledExactlyOnceWith({
                mode: 'composed',
                source: sourceBlob,
                pageNumbers: [1, 4],
                viewMode: 'facing',
                orientation: 'landscape',
                signal: expect.any(AbortSignal),
            });
            expect(getPrintableSourceData).not.toHaveBeenCalled();
            expect(mocks.printPdfData).not.toHaveBeenCalled();
            expect(mocks.renderPdfPagesForBrowserPrint).toHaveBeenCalledWith(
                expect.anything(),
                laidOutBlob,
                expect.objectContaining({onDpiAdjusted: expect.any(Function)}),
            );
            expect(mocks.toastAdd).toHaveBeenCalledWith(
                expect.objectContaining({
                    title: 'print.omittedAnnotationsTitle',
                    description: 'print.omittedAnnotationsDescription:{"count":2}',
                }),
            );
            // The laid-out document and the dirty snapshot outlive rendering, recheck currency before print, then both go.
            expect(events).toEqual(['assert-source', 'render', 'assert-source', 'release-layout', 'dispose-snapshot']);
            expect(browser.framePrints).toHaveLength(1);
        } finally {
            scope.stop();
            await browser.close();
        }
    });

    it('aborts composed print before native handoff when annotations change during sheet rendering', async () => {
        const browser = stubBrowserPrintWindow();
        const scope = effectScope();
        try {
            const sourceBlob = new Blob([Uint8Array.of(1, 2, 3)], {type: 'application/pdf'});
            const laidOutBlob = new Blob([Uint8Array.of(4, 5, 6)], {type: 'application/pdf'});
            let stale = false;
            const printApi = scope.run(() =>
                useWorkspacePrint({
                    totalPages: ref(2),
                    sourcePdf: ref(null),
                    workingCopyPath: ref(null),
                    fileName: ref('dirty.pdf'),
                    hasPendingUnsavedChanges: ref(true),
                    getPrintableSourceData: vi.fn(async () => null),
                    createPrintableSourceBlob: async () => ({
                        blob: sourceBlob,
                        assertCurrent: async () => {
                            if (stale) {
                                throw new DOMException('Snapshot became stale', 'AbortError');
                            }
                        },
                        dispose: async () => undefined,
                    }),
                }),
            )!;
            mocks.preparePdfForBrowserPrint.mockResolvedValueOnce({
                kind: 'composed',
                blob: laidOutBlob,
                report: {omittedAnnotationCount: 0, warnings: []},
                release: async () => undefined,
            });
            mocks.renderPdfPagesForBrowserPrint.mockImplementationOnce(async () => {
                stale = true;
            });

            await printApi.handlePrintDialogSubmit({pageNumbers: [1], viewMode: 'single', orientation: 'auto'});
            expect(browser.framePrints).toHaveLength(0);
        } finally {
            scope.stop();
            await browser.close();
        }
    });

    it('prints a prepared browser store PDF from its Blob and releases it after rendering', async () => {
        const browser = stubBrowserPrintWindow();
        const scope = effectScope();
        try {
            const preparedRef = requireDocumentRef('browser://documents/book-print-layout.pdf');
            const preparedBlob = new Blob([Uint8Array.of(7, 8)], {type: 'application/pdf'});
            const events: string[] = [];
            mocks.openBrowserPrintableRevision.mockResolvedValueOnce({blob: preparedBlob, assertCurrent: async () => undefined});
            mocks.renderPdfPagesForBrowserPrint.mockImplementationOnce(async () => {
                events.push('render');
            });
            const printApi = scope.run(() =>
                useWorkspacePrint({
                    totalPages: ref(3),
                    sourcePdf: ref(null),
                    workingCopyPath: ref(requireDocumentRef('browser://documents/book.djvu')),
                    fileName: ref('book.djvu'),
                    hasPendingUnsavedChanges: ref(false),
                    getPrintableSourceData: vi.fn(async () => null),
                    preparePrintSource: async () => ({
                        status: 'printable-pdf',
                        documentRef: preparedRef,
                        release: async () => {
                            events.push('release');
                        },
                    }),
                }),
            )!;

            await printApi.handlePrintDialogSubmit({viewMode: 'facing', orientation: 'auto'});

            expect(mocks.openBrowserPrintableRevision).toHaveBeenCalledExactlyOnceWith(preparedRef);
            expect(mocks.renderPdfPagesForBrowserPrint).toHaveBeenCalledWith(expect.anything(), preparedBlob, expect.anything());
            expect(mocks.printPdfData).not.toHaveBeenCalled();
            expect(events).toEqual(['render', 'release']);
            expect(browser.framePrints).toHaveLength(1);
        } finally {
            scope.stop();
            await browser.close();
        }
    });

    const singleAuto = {viewMode: 'single', orientation: 'auto'} as const;

    function driverPrintHarness(preparePrintSource: NonNullable<Parameters<typeof useWorkspacePrint>[0]['preparePrintSource']>) {
        const scope = effectScope();
        const printApi = scope.run(() =>
            useWorkspacePrint({
                totalPages: ref(3),
                sourcePdf: ref(null),
                workingCopyPath: ref(requireDocumentRef('browser://documents/book.djvu')),
                fileName: ref('book.djvu'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: async () => null,
                preparePrintSource,
            }),
        )!;
        return {printApi, stop: () => scope.stop()};
    }

    function printLease(name = 'browser://documents/book-print.pdf') {
        return {
            status: 'printable-pdf',
            documentRef: requireDocumentRef(name),
            release: vi.fn(async (): Promise<void> => undefined),
        } as const;
    }

    it.each(['driver lease', 'Blob open', 'active slice', 'revision check'] as const)(
        'releases the browser print lease only after the %s settles on cancel',
        async (stage) => {
            const browser = stubBrowserPrintWindow();
            const lease = printLease();
            const entered = Promise.withResolvers<void>();
            const resume = Promise.withResolvers<void>();
            const events: string[] = [];
            const barrier = async () => {
                entered.resolve();
                await resume.promise;
                events.push('settled');
            };
            lease.release.mockImplementationOnce(async () => {
                events.push('released');
            });
            const blob = new Blob(['print source']);
            const slice = blob.slice(0, 5);
            vi.spyOn(slice, 'arrayBuffer').mockImplementationOnce(async () => {
                await barrier();
                return new ArrayBuffer(5);
            });
            vi.spyOn(blob, 'slice').mockReturnValueOnce(slice);
            const assertCurrent = vi.fn(stage === 'revision check' ? barrier : async () => undefined);
            if (stage !== 'driver lease') {
                mocks.openBrowserPrintableRevision.mockImplementationOnce(async () => {
                    if (stage === 'Blob open') {
                        await barrier();
                    }
                    return {blob, assertCurrent};
                });
            }
            if (stage === 'active slice' || stage === 'revision check') {
                mocks.renderPdfPagesForBrowserPrint.mockImplementationOnce(async (_document, source: Blob) => {
                    if (stage === 'active slice') {
                        await source.slice(0, 5).arrayBuffer();
                    }
                    events.push('render ended');
                });
            }
            const {printApi, stop} = driverPrintHarness(async () => {
                if (stage === 'driver lease') {
                    await barrier();
                }
                return lease;
            });
            const pending = printApi.handlePrintDialogSubmit(singleAuto);
            try {
                // Race against submission to give a direct error if it skipped the requested barrier.
                await Promise.race([
                    entered.promise,
                    pending.then(() => {
                        throw new Error(`Print completed before reaching the ${stage} barrier`);
                    }),
                ]);
                if (stage === 'revision check') {
                    expect(events).toEqual(['render ended']);
                }
                printApi.handlePrintDialogOpenChange(false);
                expect(lease.release).not.toHaveBeenCalled();
                expect(browser.framePrints).toHaveLength(0);
                resume.resolve();
                await pending;
                expect(lease.release).toHaveBeenCalledTimes(1);
                expect(events.at(-1)).toBe('released');
                expect(events).toContain('settled');
                expect(browser.framePrints).toHaveLength(0);
                expect(browser.document.querySelector('iframe')).toBeNull();
                expect(mocks.presentFailureToast).not.toHaveBeenCalled();
            } finally {
                resume.resolve();
                await pending;
                stop();
                await browser.close();
            }
        },
    );

    it.each(['open', 'range'] as const)('releases the browser print lease and reports a failed %s', async (stage) => {
        const browser = stubBrowserPrintWindow();
        const lease = printLease();
        const failure = new Error(`Print ${stage} failed`);
        const {printApi, stop} = driverPrintHarness(async () => lease);
        try {
            if (stage === 'open') {
                mocks.openBrowserPrintableRevision.mockRejectedValueOnce(failure);
            } else {
                const blob = new Blob(['print source']);
                const range = blob.slice(0, 5);
                vi.spyOn(range, 'arrayBuffer').mockRejectedValueOnce(failure);
                vi.spyOn(blob, 'slice').mockReturnValueOnce(range);
                mocks.openBrowserPrintableRevision.mockResolvedValueOnce({blob, assertCurrent: vi.fn()});
                mocks.renderPdfPagesForBrowserPrint.mockImplementationOnce(async (_document, source: Blob) => {
                    await source.slice(0, 5).arrayBuffer();
                });
            }
            await printApi.handlePrintDialogSubmit(singleAuto);
            expect(lease.release).toHaveBeenCalledTimes(1);
            expect(browser.framePrints).toHaveLength(0);
            expect(browser.document.querySelector('iframe')).toBeNull();
            expect(mocks.presentFailureToast).toHaveBeenCalledExactlyOnceWith(
                expect.objectContaining({description: `print.failedWithReason:{"reason":"${failure.message}"}`}),
            );
        } finally {
            stop();
            await browser.close();
        }
    });

    it('keeps the replacement lease and its frame while the canceled print finishes', async () => {
        const browser = stubBrowserPrintWindow();
        const first = printLease();
        const replacement = printLease('browser://documents/replacement-print.pdf');
        const firstRender = Promise.withResolvers<void>();
        const finishFirst = Promise.withResolvers<void>();
        const replacementRender = Promise.withResolvers<void>();
        const finishReplacement = Promise.withResolvers<void>();
        const prepare = vi.fn().mockResolvedValueOnce(first).mockResolvedValueOnce(replacement);
        const {printApi, stop} = driverPrintHarness(prepare);
        mocks.openBrowserPrintableRevision.mockImplementation(async () => ({
            blob: new Blob(['pdf']),
            assertCurrent: async () => undefined,
        }));
        mocks.renderPdfPagesForBrowserPrint
            .mockImplementationOnce(async () => {
                firstRender.resolve();
                await finishFirst.promise;
            })
            .mockImplementationOnce(async () => {
                replacementRender.resolve();
                await finishReplacement.promise;
            });
        const oldPrint = printApi.handlePrintDialogSubmit(singleAuto);
        let newPrint: Promise<void> | undefined;
        try {
            await firstRender.promise;
            const oldFrame = browser.document.querySelector('iframe');
            expect(oldFrame).not.toBeNull();
            printApi.handlePrintDialogOpenChange(false);
            newPrint = printApi.handlePrintDialogSubmit(singleAuto);
            await replacementRender.promise;
            const newFrame = browser.document.querySelector('iframe');
            expect(newFrame).not.toBeNull();
            expect(newFrame).not.toBe(oldFrame);

            finishFirst.resolve();
            await oldPrint;
            expect(first.release).toHaveBeenCalledTimes(1);
            expect(replacement.release).not.toHaveBeenCalled();
            expect(mocks.openBrowserPrintableRevision).toHaveBeenLastCalledWith(replacement.documentRef);
            expect(browser.document.querySelector('iframe')).toBe(newFrame);
            expect(browser.framePrints).toHaveLength(0);

            finishReplacement.resolve();
            await newPrint;
            expect(replacement.release).toHaveBeenCalledTimes(1);
            expect(browser.framePrints).toHaveLength(1);
            expect(browser.document.querySelector('iframe')).toBe(newFrame);
            browser.afterPrint();
            expect(browser.document.querySelector('iframe')).toBeNull();
        } finally {
            finishFirst.resolve();
            finishReplacement.resolve();
            await Promise.all([oldPrint, newPrint]);
            stop();
            await browser.close();
            mocks.openBrowserPrintableRevision.mockReset();
        }
    });

    it.each([16_777_216, 16_777_217])('bounds a non-browser print lease at %i bytes', async (size) => {
        const lease = printLease('/tmp/prepared-djvu-print.pdf');
        const {printApi, stop} = driverPrintHarness(async () => lease);
        mocks.statFile.mockResolvedValueOnce({size});
        mocks.readFile.mockImplementation(() => {
            throw new Error('Unexpected full read');
        });
        mocks.readFileRange.mockImplementation(async (_ref, offset: number, length: number) => {
            if (size > 16_777_216) {
                throw new Error('Unexpected range read');
            }
            return new Uint8Array(length).fill(offset / 4_194_304 + 1);
        });
        mocks.printPdfData.mockResolvedValueOnce({success: true});
        try {
            await printApi.handlePrintDialogSubmit(singleAuto);
            expect(lease.release).toHaveBeenCalledTimes(1);
            expect(mocks.statFile).toHaveBeenCalledExactlyOnceWith(lease.documentRef);
            expect(mocks.readFile).not.toHaveBeenCalled();
            expect(mocks.openBrowserPrintableRevision).not.toHaveBeenCalled();
            expect(mocks.renderPdfPagesForBrowserPrint).not.toHaveBeenCalled();
            if (size === 16_777_216) {
                expect(mocks.printPdfData).toHaveBeenCalledTimes(1);
                const [bytes, name] = mocks.printPdfData.mock.calls[0]!;
                expect(name).toBe('book.djvu');
                expect(bytes).toBeInstanceOf(Uint8Array);
                expect(bytes.byteLength).toBe(size);
                expect([bytes[0], bytes[4_194_304], bytes[8_388_608], bytes.at(-1)]).toEqual([1, 2, 3, 4]);
                expect(mocks.presentFailureToast).not.toHaveBeenCalled();
            } else {
                expect(mocks.readFileRange).not.toHaveBeenCalled();
                expect(mocks.printPdfData).not.toHaveBeenCalled();
                expect(mocks.presentFailureToast).toHaveBeenCalledExactlyOnceWith(
                    expect.objectContaining({
                        description:
                            'print.failedWithReason:{"reason":"The prepared print PDF exceeds the 16777216 byte direct print limit"}',
                    }),
                );
            }
        } finally {
            mocks.statFile.mockReset();
            mocks.readFile.mockReset();
            mocks.readFileRange.mockReset();
            mocks.printPdfData.mockReset();
            stop();
        }
    });
});
