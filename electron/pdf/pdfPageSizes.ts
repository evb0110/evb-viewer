import {runDesktopPageOpsWasm, type TRunDesktopPageOps} from '@electron/native-tools/pdfPageOpsWorkerClient';
import type {IJobBrokerRunContext, TTerminationProofSink} from '@electron/resources/jobBroker';
import {
    PdfPageSizeStore,
    readPdfPageSizeChunks as readCorePdfPageSizeChunks,
    type IPdfPageSize,
    type IPdfPageSizeChunk,
    type IPdfPageSizeStore,
} from '@evb/scan-cleanup/core/pdfPageSizes';
import type {IReadPdfPageSizesOptions as ICoreReadPdfPageSizesOptions} from '@evb/scan-cleanup/core/types';

export type {IPdfPageSize, IPdfPageSizeChunk, IPdfPageSizeStore};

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
            ...(brokerRun === undefined ? {} : {brokerRun}),
            ...(onTerminationProof === undefined ? {} : {onTerminationProof}),
        });
}

/**
 * Read the complete native geometry snapshot in one bounded sidecar pass. Every
 * page must carry the direct-page UserUnit required to seed PDF.js dimensions.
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

/** Open the bounded native page-geometry reader used by long-document jobs. */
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
    const hasDynamicCallerContext = resolveCallerContext !== undefined;
    return new PdfPageSizeStore(() => {
        const dynamic = hasDynamicCallerContext ? resolveCallerContext() : undefined;
        const effectiveBrokerRun = hasDynamicCallerContext ? dynamic?.brokerRun : initialBrokerRun;
        const effectiveProof = hasDynamicCallerContext ? dynamic?.onTerminationProof : initialProof;
        const effectiveSignal = hasDynamicCallerContext ? dynamic?.signal : initialSignal;
        return readCorePdfPageSizeChunks(pdfPath, {
            ...coreOptions,
            ...(effectiveSignal === undefined ? {} : {signal: effectiveSignal}),
            log: options.log ?? (() => undefined),
            runPageOps: bindPageOpsRunContext(baseRunPageOps, effectiveBrokerRun, effectiveProof),
        });
    });
}
