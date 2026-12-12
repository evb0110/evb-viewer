import { createAbortError } from '@contracts/isAbortError';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import { getErrorMessage } from '@electron/utils/error';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import type { TWorkerLog } from '@electron/features/ocr/pipeline/types';
import { createPdfPageSizeStore, type IPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import type { IPdfPageSize, ISourceDpiDetectionResult, TScanCleanupRunPageOps } from '@evb/scan-cleanup/core/types';
import { resolvePdfPhysicalPageSize, scalePdfSourceDpiForUserUnit } from '@pdf-core/popplerPageGeometry';

export interface IOcrPageSizeInches {
    width: number;
    height: number;
    userUnit?: number;
    geometry?: IPdfPageSize;
}

export async function readPhysicalOcrSourceDpi(
    sourceDpi: Pick<ISourceDpiDetectionResult, 'documentDpi' | 'getPageRaster'> | null,
    pageSizes: ReadonlyMap<number, IOcrPageSizeInches>,
    pageNumbers: readonly number[],
) {
    const sourceDpiByPage = new Map<number, number>();
    let maxDpi: number | null = null;
    for (const pageNumber of pageNumbers) {
        const raster = await sourceDpi?.getPageRaster(pageNumber);
        if (raster !== undefined) {
            const physicalDpi = scalePdfSourceDpiForUserUnit(raster.dpi, pageSizes.get(pageNumber)?.userUnit);
            sourceDpiByPage.set(pageNumber, physicalDpi);
            maxDpi = Math.max(maxDpi ?? 0, physicalDpi);
        }
    }
    return {
        sourceDpiByPage,
        documentDpi: maxDpi ?? sourceDpi?.documentDpi ?? null,
    };
}

export type TOcrPageSizeProbeResult =
    | {
          status: 'available';
          pageSizes: Map<number, IOcrPageSizeInches>;
      }
    | {
          status: 'degraded';
          reason: 'native-tool-unavailable' | 'native-tool-failed';
          message: string;
          pageSizes: Map<number, IOcrPageSizeInches>;
      };

export interface IOcrPageSizeSourceInput {
    pdfPageOpsBinary?: string;
    tempDir: string;
    signal?: AbortSignal;
    log?: TWorkerLog;
    runPageOps?: TScanCleanupRunPageOps;
}

export interface IOcrPageSizeSource {
    read: (pdfPath: string, pageNumbers: readonly number[]) => Promise<TOcrPageSizeProbeResult>;
    close: () => Promise<void>;
}

function abortIfRequested(signal?: AbortSignal) {
    if (!signal?.aborted) {
        return;
    }
    throw signal.reason instanceof Error ? signal.reason : createAbortError('OCR job aborted');
}

async function readPageSizes(
    store: IPdfPageSizeStore,
    pageNumbers: readonly number[],
    signal?: AbortSignal,
): Promise<Map<number, IOcrPageSizeInches>> {
    abortIfRequested(signal);
    const pageSizes = new Map<number, IOcrPageSizeInches>();
    // Ascending reads move the store's one cursor forward through the sidecar.
    for (const pageNumber of [...pageNumbers].sort((left, right) => left - right)) {
        if (store.pageCount !== null && pageNumber > store.pageCount) {
            break;
        }
        try {
            const page = await store.getPage(pageNumber);
            const physical = resolvePdfPhysicalPageSize(page);
            pageSizes.set(pageNumber, {
                width: physical.widthInches,
                height: physical.heightInches,
                ...(physical.userUnit === 1 ? {} : { userUnit: physical.userUnit }),
                ...(page.mediaWidthPoints === undefined ? {} : { geometry: page }),
            });
        } catch (error) {
            // A page past the document's end has no geometry; it is not a failed probe.
            if (error instanceof RangeError && store.pageCount !== null && pageNumber > store.pageCount) {
                break;
            }
            throw error;
        }
        abortIfRequested(signal);
    }
    return pageSizes;
}

/**
 * The page geometry of one OCR job. Each source path gets one bounded
 * metadata-only store whose sidecar the job's request batches read forward,
 * so a job runs the native probe once rather than once per batch, and never
 * analyzes page images it does not use. The job closes the source when it
 * ends, which deletes the sidecar.
 */
export function createOcrPageSizeSource(input: IOcrPageSizeSourceInput): IOcrPageSizeSource {
    let opened: {
        pdfPath: string;
        store: IPdfPageSizeStore;
    } | null = null;
    // Closing never rejects: the sidecar lives in the job's temp directory,
    // which the job cleans anyway, and a failed close must neither leave a
    // closed store cached nor replace the job's result in its cleanup.
    const closeOpened = async () => {
        const store = opened?.store;
        opened = null;
        await store?.close().catch((error: unknown) => {
            input.log?.('warn', `OCR page-size source did not close cleanly: ${getErrorMessage(error)}`);
        });
    };
    const openStore = async (pdfPath: string, pdfPageOpsBinary: string) => {
        if (opened?.pdfPath === pdfPath) {
            return opened.store;
        }
        await closeOpened();
        opened = {
            pdfPath,
            store: createPdfPageSizeStore(pdfPath, {
                pdfPageOpsBinary,
                tempDir: input.tempDir,
                ...(input.signal === undefined ? {} : { signal: input.signal }),
                log: input.log ?? (() => undefined),
                runPageOps: input.runPageOps ?? runDesktopPageOpsWasm,
                nativeMetadataOnly: true,
            }),
        };
        return opened.store;
    };
    return {
        async read(pdfPath, pageNumbers) {
            const pdfPageOpsBinary = input.pdfPageOpsBinary;
            if (pdfPageOpsBinary === undefined) {
                const message = 'Native PDF page-size inspection is unavailable; OCR resource budgeting is using conservative defaults';
                input.log?.('warn', message);
                return {
                    status: 'degraded',
                    reason: 'native-tool-unavailable',
                    message,
                    pageSizes: new Map(),
                };
            }

            try {
                return {
                    status: 'available',
                    pageSizes: await readPageSizes(await openStore(pdfPath, pdfPageOpsBinary), pageNumbers, input.signal),
                };
            } catch (error) {
                if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                    throw error;
                }
                abortIfRequested(input.signal);
                const message = `Native PDF page-size inspection failed; OCR resource budgeting is using conservative defaults: ${getErrorMessage(error)}`;
                input.log?.('warn', message);
                return {
                    status: 'degraded',
                    reason: 'native-tool-failed',
                    message,
                    pageSizes: new Map(),
                };
            }
        },
        close: closeOpened,
    };
}
