import type {IPdfDocument, IPdfPage, IPdfRenderTask, IPdfTextContentChunk, TPdfPageRenderOptions} from '@app/types/pdfDocument';
import type {TPdfViewerData, TPdfViewerQuery} from '@contracts/pdfViewerData';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {createPdfPageViewport} from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';

type TPageData = Extract<TPdfViewerData, {kind: 'page'}>;

interface IPdfEngineDocumentOptions {
    info: Extract<TPdfViewerData, {kind: 'document'}>;
    controller: AbortController;
    read: (query: TPdfViewerQuery) => Promise<TPdfViewerData>;
    openCompatibilityDocument: () => Promise<IPdfDocument>;
}

// Page operations share the document and page handles, never a render task.
// In particular, cancelling a queued paint must not cancel another view's open.
function renderWhenReady(page: Promise<IPdfPage>, options: TPdfPageRenderOptions, lifetime: AbortSignal): IPdfRenderTask {
    const cancelled = new AbortController();
    const signal = AbortSignal.any([cancelled.signal, lifetime]);
    let render: IPdfRenderTask | undefined;
    let onContinue: IPdfRenderTask['onContinue'];
    const promise = awaitWithAbort(page, signal).then((resolved) => {
        signal.throwIfAborted();
        render = resolved.render(options);
        if (onContinue) {
            render.onContinue = onContinue;
        }
        return render.promise;
    });
    return {
        promise,
        cancel(extraDelay) {
            if (!cancelled.signal.aborted) {
                cancelled.abort();
                render?.cancel(extraDelay);
            }
        },
        get separateAnnots() {
            return render?.separateAnnots ?? false;
        },
        get onContinue() {
            return onContinue;
        },
        set onContinue(value) {
            onContinue = value;
            if (render) {
                render.onContinue = value;
            }
        },
    };
}

/** A revision-bound document. Only an unimplemented operation opens the compatibility reader. */
export function createPdfEngineDocument({info, controller, read, openCompatibilityDocument}: IPdfEngineDocumentOptions): IPdfDocument {
    const {signal} = controller;
    const pages = new Map<number, WeakRef<IPdfPage>>();
    const opening = new Map<number, Promise<IPdfPage>>();
    let compatibility: Promise<IPdfDocument> | undefined;
    let disposal: Promise<void> | undefined;

    async function otherDocument() {
        signal.throwIfAborted();
        compatibility ??= openCompatibilityDocument();
        return awaitWithAbort(compatibility, signal);
    }

    async function query(request: TPdfViewerQuery) {
        signal.throwIfAborted();
        const result = await awaitWithAbort(read(request), signal);
        signal.throwIfAborted();
        return result;
    }

    function makePage(data: TPageData): IPdfPage {
        const {pageNumber, view, rotation, userUnit} = data;
        let alternate: IPdfPage | undefined;
        async function otherPage() {
            signal.throwIfAborted();
            alternate ??= await (await otherDocument()).getPage(pageNumber);
            signal.throwIfAborted();
            return alternate;
        }

        const page = {
            pageNumber,
            view,
            rotate: rotation,
            userUnit,
            get objs() {
                return alternate?.objs ?? [];
            },
            get commonObjs() {
                return alternate && 'commonObjs' in alternate ? alternate.commonObjs : undefined;
            },
            getViewport(options) {
                return createPdfPageViewport({viewBox: view, userUnit, scale: options.scale, rotation: options.rotation ?? rotation});
            },
            async getTextContent(options = {}) {
                const result = await query({kind: 'text', pageNumber, options});
                return result.kind === 'text' ? result.content : (await otherPage()).getTextContent(options);
            },
            streamTextContent(options) {
                return new ReadableStream<IPdfTextContentChunk>({
                    async pull(stream) {
                        const content = await page.getTextContent(options);
                        if (stream.desiredSize !== null && stream.desiredSize > 0) {
                            stream.enqueue({...content, last: true});
                            stream.close();
                        }
                    },
                });
            },
            async getAnnotations(options) {
                signal.throwIfAborted();
                if (!data.hasAnnotations) {
                    return [];
                }
                const intent = options?.intent ?? 'display';
                if (intent === 'display' || intent === 'print' || intent === 'any') {
                    const result = await query({kind: 'annotations', pageNumber, intent});
                    if (result.kind === 'annotations') {
                        return result.annotations;
                    }
                }
                return (await otherPage()).getAnnotations(options);
            },
            async getStructTree() {
                signal.throwIfAborted();
                if (!data.hasStructure) {
                    return null;
                }
                const result = await query({kind: 'structure', pageNumber});
                return result.kind === 'structure' ? result.tree : ((await otherPage()).getStructTree?.() ?? null);
            },
            async getOperatorList(options) {
                return (await otherPage()).getOperatorList(options);
            },
            render(options) {
                return renderWhenReady(otherPage(), options, signal);
            },
            cleanup() {
                alternate?.cleanup();
            },
        } satisfies IPdfPage & {readonly commonObjs: unknown};
        return page;
    }

    async function loadPage(pageNumber: number) {
        const data = await query({kind: 'page', pageNumber});
        const page = data.kind === 'page' ? makePage(data) : await (await otherDocument()).getPage(pageNumber);
        signal.throwIfAborted();
        pages.set(pageNumber, new WeakRef(page));
        return page;
    }

    async function dispose() {
        controller.abort();
        pages.clear();
        opening.clear();
        const document = await compatibility?.catch(() => undefined);
        await document?.loadingTask.destroy();
    }

    return {
        numPages: info.pageCount,
        get destroyed() {
            return signal.aborted;
        },
        loadingTask: {destroy: () => (disposal ??= dispose())},
        async getPage(pageNumber) {
            signal.throwIfAborted();
            if (!Number.isInteger(pageNumber) || pageNumber < 1 || pageNumber > info.pageCount) {
                throw new RangeError('PDF page is outside the document');
            }
            const cached = pages.get(pageNumber)?.deref() ?? opening.get(pageNumber);
            if (cached) {
                return cached;
            }
            const request = loadPage(pageNumber).finally(() => opening.delete(pageNumber));
            opening.set(pageNumber, request);
            return request;
        },
        async getPageLabels() {
            signal.throwIfAborted();
            if (!info.hasLabels) {
                return null;
            }
            const result = await query({kind: 'labels'});
            return result.kind === 'labels' ? result.labels : (await otherDocument()).getPageLabels();
        },
        async getDestination(name) {
            signal.throwIfAborted();
            if (!info.hasDestinations) {
                return null;
            }
            const result = await query({kind: 'destination', name});
            return result.kind === 'destination' ? result.destination : (await otherDocument()).getDestination(name);
        },
        async getPageIndex(ref) {
            const result = await query({kind: 'pageIndex', ref: {num: ref.num, gen: ref.gen}});
            if (result.kind !== 'pageIndex') {
                return (await otherDocument()).getPageIndex(ref);
            }
            if (result.pageIndex === null) {
                throw new RangeError('Reference does not identify a page in this PDF');
            }
            return result.pageIndex;
        },
        async cleanup() {
            for (const [index, ref] of pages) {
                if (!ref.deref()) {
                    pages.delete(index);
                }
            }
            await (await compatibility)?.cleanup();
        },
    };
}
