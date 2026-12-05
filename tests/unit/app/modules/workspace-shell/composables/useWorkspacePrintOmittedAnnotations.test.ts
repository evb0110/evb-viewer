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
});
