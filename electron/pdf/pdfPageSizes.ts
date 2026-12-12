import { runDesktopPageOpsWasm, type TRunDesktopPageOps } from '@electron/native-tools/pdfPageOpsWorkerClient';
import type { IJobBrokerRunContext, TTerminationProofSink } from '@electron/resources/jobBroker';
import {
    createPdfPageSizeStore as createCorePdfPageSizeStore,
    PdfPageSizeStore,
    readPdfPageSizeChunks as readCorePdfPageSizeChunks,
    readPdfPageSizeSourceIdentity,
    type IPdfPageSize,
    type IPdfPageSizeChunk,
    type IPdfPageSizeStore,
} from '@evb/scan-cleanup/core/pdfPageSizes';
import type { IReadPdfPageSizesOptions as ICoreReadPdfPageSizesOptions } from '@evb/scan-cleanup/core/types';

export type { IPdfPageSize, IPdfPageSizeChunk, IPdfPageSizeStore };

export interface IPdfPageSizeCallerContext {
    brokerRun?: IJobBrokerRunContext;
    signal?: AbortSignal;
    onTerminationProof?: TTerminationProofSink;
}

export interface IReadPdfPageSizesOptions extends Omit<ICoreReadPdfPageSizesOptions, 'log' | 'runPageOps'> {
    log?: ICoreReadPdfPageSizesOptions['log'];
    runPageOps?: TRunDesktopPageOps;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
    /** Dynamic caller context for cached stores shared across callers with distinct broker leases and signals. */
    resolveCallerContext?: () => IPdfPageSizeCallerContext | undefined;
}

function bindPageOpsRunContext(
    baseRunPageOps: TRunDesktopPageOps,
    brokerRun: IJobBrokerRunContext | undefined,
    onTerminationProof: TTerminationProofSink | undefined,
): TRunDesktopPageOps {
    if (brokerRun === undefined && onTerminationProof === undefined) {
        return baseRunPageOps;
    }
    return (wasmPath, request, runOptions) =>
        baseRunPageOps(wasmPath, request, {
            ...runOptions,
            ...(brokerRun === undefined ? {} : { brokerRun }),
            ...(onTerminationProof === undefined ? {} : { onTerminationProof }),
        });
}

/**
 * Read the complete native geometry snapshot in one bounded sidecar pass. Every
 * page must carry the direct-page UserUnit required to compute the page dimensions.
 */
export async function readPdfNativePageGeometry(pdfPath: string, options: IReadPdfPageSizesOptions): Promise<IPdfPageSize[]> {
    const pages: IPdfPageSize[] = [];
    const baseRunPageOps = options.runPageOps ?? runDesktopPageOpsWasm;
    for await (const chunk of readCorePdfPageSizeChunks(pdfPath, {
        ...options,
        nativeMetadataOnly: true,
        log: options.log ?? (() => undefined),
        runPageOps: bindPageOpsRunContext(baseRunPageOps, options.brokerRun, options.onTerminationProof),
    })) {
        pages.push(...chunk.pages);
    }
    for (const page of pages) {
        if (page.userUnit === undefined || !Number.isFinite(page.userUnit) || page.userUnit <= 0) {
            throw new Error(`Native exact geometry is missing UserUnit for page ${String(page.pageNumber)}`);
        }
    }
    return pages;
}

/** Open the native page-geometry store used by long-document jobs. */
export function createPdfPageSizeStore(pdfPath: string, options: IReadPdfPageSizesOptions) {
    const {
        runPageOps,
        brokerRun: initialBrokerRun,
        onTerminationProof: initialProof,
        signal: initialSignal,
        resolveCallerContext,
        ...coreOptions
    } = options;
    const baseRunPageOps = runPageOps ?? runDesktopPageOpsWasm;
    if (resolveCallerContext === undefined) {
        return createCorePdfPageSizeStore(pdfPath, {
            ...coreOptions,
            ...(initialSignal === undefined ? {} : { signal: initialSignal }),
            log: options.log ?? (() => undefined),
            runPageOps: bindPageOpsRunContext(baseRunPageOps, initialBrokerRun, initialProof),
        });
    }
    // The caller whose read starts the shared parse lends it that caller's lease and signal.
    const readCallerScopedChunks = async function* () {
        const dynamic = resolveCallerContext();
        const readerAbort = new AbortController();
        const inner = readCorePdfPageSizeChunks(pdfPath, {
            ...coreOptions,
            signal: readerAbort.signal,
            log: options.log ?? (() => undefined),
            runPageOps: bindPageOpsRunContext(baseRunPageOps, dynamic?.brokerRun, dynamic?.onTerminationProof),
        });
        try {
            for (;;) {
                const callerSignal = resolveCallerContext()?.signal ?? initialSignal;
                if (callerSignal?.aborted) {
                    const reason = callerSignal.reason instanceof Error ? callerSignal.reason : new Error('Page-size read aborted');
                    if (!readerAbort.signal.aborted) {
                        readerAbort.abort(reason);
                    }
                    throw reason;
                }
                const onAbort = () => {
                    if (!readerAbort.signal.aborted) {
                        readerAbort.abort(callerSignal?.reason ?? new Error('Page-size read aborted'));
                    }
                };
                callerSignal?.addEventListener('abort', onAbort, { once: true });
                let step: IteratorResult<IPdfPageSizeChunk>;
                try {
                    step = await inner.next();
                } finally {
                    callerSignal?.removeEventListener('abort', onAbort);
                }
                if (callerSignal?.aborted) {
                    const reason = callerSignal.reason instanceof Error ? callerSignal.reason : new Error('Page-size read aborted');
                    if (!readerAbort.signal.aborted) {
                        readerAbort.abort(reason);
                    }
                    throw reason;
                }
                if (step.done) {
                    return;
                }
                yield step.value;
            }
        } finally {
            await inner.return(undefined);
        }
    };
    return new PdfPageSizeStore(readCallerScopedChunks, () => readPdfPageSizeSourceIdentity(pdfPath));
}
