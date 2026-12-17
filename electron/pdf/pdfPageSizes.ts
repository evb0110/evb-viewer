import { randomUUID } from 'node:crypto';
import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { runDesktopEngine } from '@electron/engine';
import type { IJobBrokerRunContext, TTerminationProofSink } from '@electron/resources/jobBroker';
import {
    PdfPageSizeStore,
    readPdfPageSizeSidecarChunks,
    readPdfPageSizeSourceIdentity,
    type IPdfPageSize,
    type IPdfPageSizeChunk,
    type IPdfPageSizeStore,
} from '@evb/scan-cleanup/core/pdfPageSizes';

export type { IPdfPageSize, IPdfPageSizeChunk, IPdfPageSizeStore };

export interface IPdfPageSizeCallerContext {
    brokerRun?: IJobBrokerRunContext;
    signal?: AbortSignal;
    onTerminationProof?: TTerminationProofSink;
}

export interface IReadPdfPageSizesOptions {
    tempDir: string;
    pdfPageOpsBinary?: string | undefined;
    signal?: AbortSignal | undefined;
    cancelGroup?: string | undefined;
    nativeMetadataOnly?: boolean | undefined;
    log?: ((level: 'debug' | 'warn' | 'error', message: string) => void) | undefined;
    brokerRun?: IJobBrokerRunContext | undefined;
    onTerminationProof?: TTerminationProofSink | undefined;
    /** Dynamic caller context for cached stores shared across callers with distinct signals. */
    resolveCallerContext?: (() => IPdfPageSizeCallerContext | undefined) | undefined;
}

/**
 * Stream page geometry from the native engine's page-sizes JSONL sidecar.
 * Only the current bounded chunk is held in memory.
 */
export async function* readPdfPageSizeChunks(pdfPath: string, options: IReadPdfPageSizesOptions): AsyncGenerator<IPdfPageSizeChunk> {
    const outputPath = join(options.tempDir, `page-sizes-${String(process.pid)}-${randomUUID()}.jsonl`);
    try {
        await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'readPageSizesSidecar',
                    afterPage: options.nativeMetadataOnly ? 1 : 0,
                },
            },
            [pdfPath],
            { outputPath, signal: options.signal },
        );
        if (options.signal?.aborted) {
            throw options.signal.reason instanceof Error ? options.signal.reason : new Error('Page-size read aborted');
        }
        yield* readPdfPageSizeSidecarChunks(outputPath, options.signal);
    } finally {
        await rm(outputPath, { force: true }).catch(() => undefined);
    }
}

/**
 * Read the complete native geometry snapshot in one bounded sidecar pass. Every
 * page must carry the direct-page UserUnit required to compute the page dimensions.
 */
export async function readPdfNativePageGeometry(pdfPath: string, options: IReadPdfPageSizesOptions): Promise<IPdfPageSize[]> {
    const pages: IPdfPageSize[] = [];
    for await (const chunk of readPdfPageSizeChunks(pdfPath, {
        ...options,
        nativeMetadataOnly: true,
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
    const { signal: initialSignal, resolveCallerContext, ...coreOptions } = options;
    if (resolveCallerContext === undefined) {
        return new PdfPageSizeStore(
            () =>
                readPdfPageSizeChunks(pdfPath, {
                    ...coreOptions,
                    ...(initialSignal === undefined ? {} : { signal: initialSignal }),
                }),
            () => readPdfPageSizeSourceIdentity(pdfPath),
        );
    }
    const readCallerScopedChunks = async function* () {
        const readerAbort = new AbortController();
        const inner = readPdfPageSizeChunks(pdfPath, {
            ...coreOptions,
            signal: readerAbort.signal,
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
