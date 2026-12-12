import type { IPdfPageSizeCallerContext, IPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import type {
    IRetainedDocument,
    IScanCleanupRasterDependencies,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import { logScanCleanupMessage } from '@electron/features/scan-cleanup/scanCleanupRasterRetentionIo';
import type { IJobBrokerRunContext } from '@electron/resources/jobBroker';

export async function resolveScanCleanupRasterPageSizeStore(input: {
    dependencies: IScanCleanupRasterDependencies;
    document: IRetainedDocument;
    signal: AbortSignal;
    probeSignal?: AbortSignal;
    brokerRun?: IJobBrokerRunContext;
    resolveCallerContext?: () => IPdfPageSizeCallerContext | undefined;
    disposed: () => boolean;
    generation: number;
    currentGeneration: () => number;
    observePageSizeStore: (document: IRetainedDocument, store: IPdfPageSizeStore) => IPdfPageSizeStore;
}): Promise<IPdfPageSizeStore> {
    const { dependencies, document, signal } = input;
    signal.throwIfAborted();
    const effectiveSignal = input.probeSignal ?? document.lifetime.signal;
    effectiveSignal.throwIfAborted();
    const isStale = () =>
        document.lifetime.signal.aborted || input.disposed() || input.currentGeneration() !== input.generation || document.removeWhenIdle;
    const pdfPageOpsBinary = dependencies.resolvePageOpsBinary();
    if (!pdfPageOpsBinary) {
        throw new Error('evb-pdf-page-ops is unavailable to read page geometry');
    }
    const tempDir = await document.dir;
    if (effectiveSignal.aborted || isStale()) {
        throw (
            effectiveSignal.reason ??
            document.lifetime.signal.reason ??
            new DOMException('Scan cleanup page geometry was released', 'AbortError')
        );
    }
    const store = await dependencies.getPageSizeStore(document.sourcePdfPath, {
        pdfPageOpsBinary,
        tempDir,
        signal: effectiveSignal,
        ...(input.brokerRun === undefined ? {} : { brokerRun: input.brokerRun }),
        ...(input.resolveCallerContext === undefined ? {} : { resolveCallerContext: input.resolveCallerContext }),
        log: logScanCleanupMessage,
    });
    if (effectiveSignal.aborted || isStale()) {
        await store.close();
        throw (
            effectiveSignal.reason ??
            document.lifetime.signal.reason ??
            new DOMException('Scan cleanup page geometry was released', 'AbortError')
        );
    }
    const observedStore = input.observePageSizeStore(document, store);
    document.pageSizeStores.add(observedStore);
    return observedStore;
}
