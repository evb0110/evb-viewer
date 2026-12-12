import { join } from 'path';
import {
    SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE,
    type IRetainedDocument,
    type IRetainedRawRaster,
    type IScanCleanupRasterDependencies,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('scan-cleanup-raster-retention-io');

export function logScanCleanupMessage(level: 'debug' | 'error' | 'info' | 'warn', message: string) {
    if (level === 'error') {
        logger.error(message, { code: 'MAIN_SCAN_CLEANUP_FAILED' });
        return;
    }
    logger[level](message);
}

export function closeScanCleanupPageSizeStores(document: IRetainedDocument, pendingClosures: Set<Promise<void>>) {
    const stores = document.pageSizeStores;
    document.pageSizeStores = new Set();
    document.pageSizeStore = null;
    document.rasterPageSourceStore = null;
    document.rasterPageSource = null;
    document.rasterPageSourceReader = null;
    const closing = Promise.all(
        [...stores].map((store) =>
            store.close().catch((error) => {
                logger.warn('Scan cleanup could not close the raster page-size store', { error: getErrorMessage(error) });
            }),
        ),
    ).then(() => undefined);
    pendingClosures.add(closing);
    void closing.finally(() => pendingClosures.delete(closing));
    return closing;
}

export function createScanCleanupPathOperationQueue() {
    const operations = new Map<string, Promise<void>>();
    const enqueue = <T>(path: string, operation: () => Promise<T>) => {
        const previous = operations.get(path) ?? Promise.resolve();
        const next = previous.catch(() => undefined).then(operation);
        const tracked = next.then(
            () => undefined,
            () => undefined,
        );
        operations.set(path, tracked);
        void next
            .finally(() => {
                if (operations.get(path) === tracked) {
                    operations.delete(path);
                }
            })
            .catch(() => undefined);
        return next;
    };
    enqueue.drain = async () => {
        while (operations.size > 0) {
            await Promise.all([...operations.values()]);
        }
    };
    return enqueue;
}

/**
 * A page rendered through its MediaBox is a different raster from its CropBox
 * render at the same DPI, so the view is part of the raster's identity.
 */
export type TScanCleanupRasterView = 'mediabox' | undefined;

export function stableScanCleanupRasterPath(dir: string, pageNumber: number, dpi: number, view?: TScanCleanupRasterView) {
    return join(dir, `page-${pageNumber}-${dpi}${view === undefined ? '' : `-${view}`}.png`);
}

export function createScanCleanupRasterRemovalCoordinator(input: {
    enqueue: ReturnType<typeof createScanCleanupPathOperationQueue>;
    rasters: Map<string, IRetainedRawRaster>;
    removePath: (
        path: string,
        options: {
            force: boolean;
            recursive: boolean;
        },
    ) => Promise<void>;
}) {
    const pendingCleanups = new Set<Promise<void>>();
    const removeQuietly = (path: string): Promise<void> =>
        input
            .removePath(path, {
                force: true,
                recursive: true,
            })
            .catch((error) => logger.warn('Failed to drop a retained scan cleanup raster', { error: getErrorMessage(error) }));
    const remove = (path: string) => {
        const cleanup: Promise<void> = input.enqueue(path, async () => {
            await removeQuietly(path);
        });
        pendingCleanups.add(cleanup);
        void cleanup.finally(() => pendingCleanups.delete(cleanup)).catch(() => undefined);
    };
    const removeRaster = (raster: IRetainedRawRaster) => {
        void input.enqueue(raster.path, async () => {
            if ([...input.rasters.values()].some((current) => current.path === raster.path && current !== raster)) {
                return;
            }
            await removeQuietly(raster.path);
        });
    };
    return {
        pendingCleanups,
        remove,
        removeQuietly,
        removeRaster,
    };
}

export function createScanCleanupRasterKey(document: IRetainedDocument, pageNumber: number, dpi: number, view?: TScanCleanupRasterView) {
    return JSON.stringify([
        SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE,
        document.rasterRecipeDigest ?? null,
        document.sourcePdfPath,
        document.documentRevision,
        document.sourceStatIdentity,
        pageNumber,
        dpi,
        ...(view === undefined ? [] : [view]),
    ]);
}

type IRequiredRasterDependencies = IScanCleanupRasterDependencies &
    Required<Pick<IScanCleanupRasterDependencies, 'fileSystem' | 'getAvailableScratchBytes' | 'getSourceStatIdentity'>>;

export function requireScanCleanupRasterDependencies(dependencies: IScanCleanupRasterDependencies): IRequiredRasterDependencies {
    const { fileSystem, getAvailableScratchBytes, getSourceStatIdentity } = dependencies;
    if (!fileSystem || !getAvailableScratchBytes || !getSourceStatIdentity) {
        throw new Error('Scan cleanup retention requires complete injected capabilities');
    }
    return {
        ...dependencies,
        fileSystem,
        getAvailableScratchBytes,
        getSourceStatIdentity,
    };
}
