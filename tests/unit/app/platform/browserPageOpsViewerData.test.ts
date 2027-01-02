import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRef } from '@contracts/documentRef';
import * as v from 'valibot';
import { PDF_VIEWER_DATA_SCHEMA, type TPdfViewerData, type TPdfViewerQuery } from '@contracts/pdfViewerData';

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

const SAMPLE_PAGE_DATA: TPdfViewerData = {
    kind: 'page',
    pageNumber: 2,
    ref: { num: 7, gen: 0 },
    view: [0, 0, 612, 792],
    rotation: 0,
    userUnit: 1,
    hasAnnotations: false,
    hasStructure: true,
};

function viewerDataResult(data: unknown) {
    return {
        output: null,
        report: { pageCount: 0, bytes: 0, data, appended: false },
    };
}

describe('browserPageOps readViewerData engine transport', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        engineRun.mockReset();
    });

    afterEach(() => {
        vi.doUnmock('@app/platform/browserDocumentStore');
        vi.unstubAllGlobals();
    });

    it('rejects excessive or malformed structure data and unsafe external link actions at the wire boundary', () => {
        let tree: unknown = { type: 'content', id: 'p4R_mc1' };
        for (let i = 0; i < 150; i++) {
            tree = { role: 'Sect', children: [tree] };
        }
        for (const child of [tree, { role: 'P', children: [{ type: 'content' }] }, { role: 'TH', children: [], rowSpan: 0 }]) {
            expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'structure', tree: { role: 'Root', children: [child] } })).toBe(false);
        }
        const link = { id: '7R', subtype: 'Link', rect: [0, 0, 10, 10], annotationFlags: 0, hasAppearance: false, hasOwnCanvas: false };
        const annotations = (url: string) => ({ kind: 'annotations', annotations: [{ ...link, url }] });
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, annotations('https://example.org'))).toBe(true);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, annotations('javascript:alert(1)'))).toBe(false);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: null })).toBe(true);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [] })).toBe(true);
        expect(
            v.is(PDF_VIEWER_DATA_SCHEMA, {
                kind: 'labelRanges',
                ranges: [{ pageIndex: 0 }, { pageIndex: 100_000, style: 'D', prefix: 'Appendix ', start: 4_294_967_295 }],
            }),
        ).toBe(true);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [{ pageIndex: -1 }] })).toBe(false);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [{ pageIndex: 0, start: 0 }] })).toBe(false);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [{ pageIndex: 0, style: 'X' }] })).toBe(false);
    });

    it('dispatches readViewerData through evb-engine with plain JSON query payload', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n')]);
        const query: TPdfViewerQuery = {
            kind: 'text',
            pageNumber: 3,
            options: { includeMarkedContent: true, textBox: 'visible' },
        };
        const expectedData: TPdfViewerData = {
            kind: 'text',
            content: {
                items: [
                    {
                        str: 'Hello',
                        dir: 'ltr',
                        transform: [12, 0, 0, 12, 72, 720],
                        width: 30,
                        height: 12,
                        fontName: 'F1',
                        hasEOL: true,
                    },
                ],
                styles: { F1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2 } },
                lang: 'en',
            },
        };
        engineRun.mockResolvedValueOnce(viewerDataResult(expectedData));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query });

        expect(result).toEqual(expectedData);
        expect(engineRun).toHaveBeenCalledExactlyOnceWith(
            { kind: 'pdf-operation', options: { operation: 'readViewerData', afterPage: 0, payload: query } },
            [source],
            undefined,
        );
    });

    it('accepts matching and unsupported replies, preserves native failures, and rejects malformed or mismatched replies', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        engineRun
            .mockResolvedValueOnce(viewerDataResult(SAMPLE_PAGE_DATA))
            .mockResolvedValueOnce(viewerDataResult({ kind: 'unsupported' }))
            .mockRejectedValueOnce(Object.assign(new Error('broken cross-reference'), { code: 'corrupt-xref' }))
            // Mismatched kind (labels for document query)
            .mockResolvedValueOnce(viewerDataResult({ kind: 'labels', labels: null }))
            // Mismatched pageNumber (page 3 for page 2 query)
            .mockResolvedValueOnce(viewerDataResult({ ...SAMPLE_PAGE_DATA, pageNumber: 3 }))
            // Malformed shapes: null, primitive, extra field
            .mockResolvedValueOnce(viewerDataResult(null))
            .mockResolvedValueOnce(viewerDataResult('not-an-object'))
            .mockResolvedValueOnce(viewerDataResult({ kind: 'unsupported', extra: true }));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'page', pageNumber: 2 } })).toEqual(
            SAMPLE_PAGE_DATA,
        );
        expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'page', pageNumber: 2 } })).toEqual({
            kind: 'unsupported',
        });
        expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'document' } })).toEqual({
            status: 'failed',
            error: { code: 'corrupt-xref', message: 'broken cross-reference' },
        });

        const badQueries: TPdfViewerQuery[] = [
            { kind: 'document' },
            { kind: 'page', pageNumber: 2 },
            { kind: 'document' },
            { kind: 'document' },
            { kind: 'document' },
        ];
        for (const query of badQueries) {
            expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query })).toEqual({
                status: 'failed',
                error: { code: 'invalid-request', message: 'Document engine returned malformed output' },
            });
        }
        // Invalid query rejected before invoking the engine.
        engineRun.mockClear();
        expect(
            await tryRunBrowserPageOpsWithWasm('readViewerData', {
                source,
                query: { kind: 'page', pageNumber: 0 } as unknown as TPdfViewerQuery,
            }),
        ).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });
        expect(engineRun).not.toHaveBeenCalled();
    });

    it('fences getPdfViewerData by document revision and honors AbortSignal cancellation', async () => {
        const token = requireDocumentRevisionToken('drt1:viewer-data');
        const staleToken = requireDocumentRevisionToken('drt1:stale-viewer-data');
        const docRef = requireDocumentRef('browser://documents/a/viewer.pdf');
        const blob = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        const readableRevision = vi.fn();
        const assertDocumentRevisionCurrent = vi.fn();

        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                readableRevision,
                assertDocumentRevisionCurrent,
                onDocumentRecordRemoved: vi.fn(() => () => undefined),
            },
            getBrowserDocumentFileName: () => 'viewer.pdf',
            isBrowserDocumentRef: () => true,
        }));

        const { createBrowserDocumentsFileCapability } = await import('@app/platform/browser-api/createBrowserDocumentsFileCapability');
        const capability = createBrowserDocumentsFileCapability({ clearSearchCaches: vi.fn() });
        const getPdfViewerData = (
            capability as unknown as {
                getPdfViewerData: (
                    path: typeof docRef,
                    options: { expectedDocumentRevisionToken: typeof token; query: TPdfViewerQuery; signal?: AbortSignal },
                ) => Promise<TPdfViewerData>;
            }
        ).getPdfViewerData;

        readableRevision.mockResolvedValue({ blob, token, byteRevision: 1, instance: 'inst-1' });
        assertDocumentRevisionCurrent.mockResolvedValue(undefined);
        engineRun.mockResolvedValueOnce(viewerDataResult(SAMPLE_PAGE_DATA));

        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'page', pageNumber: 2 },
            }),
        ).resolves.toEqual(SAMPLE_PAGE_DATA);
        expect(engineRun).toHaveBeenCalledWith(
            { kind: 'pdf-operation', options: { operation: 'readViewerData', afterPage: 0, payload: { kind: 'page', pageNumber: 2 } } },
            [blob],
            undefined,
        );
        expect(assertDocumentRevisionCurrent).toHaveBeenCalledWith(docRef, token, {
            strict: true,
            expectedInstance: 'inst-1',
            expectedByteRevision: 1,
        });

        // Invalid query rejected before touching store or engine.
        engineRun.mockClear();
        readableRevision.mockClear();
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'page', pageNumber: 0 },
            }),
        ).rejects.toThrow();
        expect(readableRevision).not.toHaveBeenCalled();
        expect(engineRun).not.toHaveBeenCalled();

        // Stale revision rejected before engine call.
        readableRevision.mockRejectedValueOnce(new Error('Document revision is stale'));
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: staleToken,
                query: { kind: 'document' },
            }),
        ).rejects.toThrow('Document revision is stale');
        expect(engineRun).not.toHaveBeenCalled();

        // Revision changing while engine read is in flight is rejected after read.
        readableRevision.mockResolvedValueOnce({ blob, token, byteRevision: 2, instance: 'inst-1' });
        engineRun.mockResolvedValueOnce(viewerDataResult({ kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false }));
        assertDocumentRevisionCurrent.mockRejectedValueOnce(new Error('Document revision changed'));
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'document' },
            }),
        ).rejects.toThrow('Document revision changed');

        // Structured engine failure propagates cleanly.
        engineRun.mockRejectedValueOnce(Object.assign(new Error('PDF is encrypted'), { code: 'needs-password' }));
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'document' },
            }),
        ).rejects.toThrow('PDF is encrypted');

        // Pre-aborted signal rejects before store/engine.
        engineRun.mockClear();
        readableRevision.mockClear();
        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'document' },
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(readableRevision).not.toHaveBeenCalled();
        expect(engineRun).not.toHaveBeenCalled();

        // In-flight signal is forwarded and rejects with AbortError.
        const controller = new AbortController();
        const started = Promise.withResolvers<void>();
        engineRun.mockImplementationOnce((_job: unknown, _inputs: unknown, options?: { signal?: AbortSignal }) => {
            expect(options).toEqual({ signal: controller.signal });
            started.resolve();
            return new Promise((_resolve, reject) => {
                controller.signal.addEventListener(
                    'abort',
                    () => reject(controller.signal.reason instanceof Error ? controller.signal.reason : new Error('aborted')),
                    { once: true },
                );
            });
        });
        const pending = getPdfViewerData(docRef, {
            expectedDocumentRevisionToken: token,
            query: { kind: 'document' },
            signal: controller.signal,
        });
        await started.promise;
        controller.abort();
        await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
    });
});
