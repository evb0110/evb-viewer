import { openPdfEngineDocument } from '@app/modules/pdf-viewer/engine/pdf-document-source/createPdfEngineDocument';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { runBrowserPdfOperation } from '@app/platform/browser-api/browserPdfOperation';
import { openBrowserPdfRevision, type TBrowserPdfRevision } from '@app/platform/browser-api/browserPdfRevision';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { isBrowserPageOpsWasmFailure, type IBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';
import { isMatchingPdfViewerDataResult, PDF_VIEWER_DATA_SCHEMA, PDF_VIEWER_QUERY_SCHEMA } from '@contracts/pdfViewerData';
import * as v from 'valibot';

export interface ILoadBrowserPdfDocumentOptions {
    signal?: AbortSignal;
    onRangeReadFailure?: (error: Error) => void;
}

/**
 * Each engine request reads the same immutable Blob by range. OPFS can
 * invalidate a File handle even while its pinned document revision survives.
 */
export async function loadBrowserPdfDocument(stored: string | Blob | TBrowserPdfRevision, options: ILoadBrowserPdfDocumentOptions = {}) {
    const controller = new AbortController();
    const { signal } = controller;
    const cancel = () => controller.abort(options.signal?.reason);
    options.signal?.throwIfAborted();
    options.signal?.addEventListener('abort', cancel, { once: true, signal });
    try {
        const source = typeof stored === 'string' ? await awaitWithAbort(openBrowserPdfRevision(stored), signal) : stored;
        async function withSource<T>(active: AbortSignal, run: (blob: Blob) => Promise<T | IBrowserPageOpsWasmFailure>): Promise<T> {
            const read = async (blob: Blob) => {
                const result = await run(blob);
                if (isBrowserPageOpsWasmFailure(result)) {
                    throw Object.assign(new Error(result.error.message), { code: result.error.code });
                }
                return result;
            };
            active.throwIfAborted();
            if (source instanceof Blob) {
                return read(source);
            }
            const assertCurrent = async () => {
                try {
                    await awaitWithAbort(source.assertCurrent(), active);
                } catch (error) {
                    if (!active.aborted) {
                        options.onRangeReadFailure?.(error instanceof Error ? error : new Error(String(error)));
                        controller.abort(error);
                    }
                    throw error;
                }
                active.throwIfAborted();
            };
            await assertCurrent();
            try {
                return await source.withBlob(read, active);
            } finally {
                await assertCurrent();
            }
        }
        return await openPdfEngineDocument({
            controller,
            read: (query) =>
                withSource(signal, async (blob) => {
                    const parsedQuery = v.parse(PDF_VIEWER_QUERY_SCHEMA, query, { abortEarly: true });
                    const { report } = await runBrowserPdfOperation(
                        { operation: 'readViewerData', afterPage: 0, payload: parsedQuery },
                        [blob],
                        { signal },
                    );
                    const parsed = v.parse(PDF_VIEWER_DATA_SCHEMA, report.data, { abortEarly: true });
                    if (!isMatchingPdfViewerDataResult(parsedQuery, parsed)) {
                        throw Object.assign(new Error('Document engine returned malformed output'), { code: 'invalid-request' });
                    }
                    return parsed;
                }),
            readTile: (request, active, multiRegion) =>
                withSource(active, (blob) =>
                    runBrowserPageOpsWorkerRequest(
                        'decodePageImage',
                        { source: blob, request },
                        { requireWorker: true, signal: active, ...(multiRegion ? { multiRegion } : {}) },
                    ),
                ),
        });
    } catch (error) {
        controller.abort(error);
        throw error;
    }
}
