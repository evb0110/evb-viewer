import type { IPdfDocument } from '@app/types/pdfDocument';
import type { IPageRasterDetectionResult } from '@evb/scan-cleanup/core/sourceRasterFacts';
import type { IPdfPageSize } from '@evb/scan-cleanup/core/types';

export interface IBrowserScanCleanupSource {
    ref: string;
    revision: string;
    pageSizes: readonly IPdfPageSize[];
    pageOpsEngineSha256: string | null;
    incompleteRasterPages: ReadonlySet<number>;
    assertCurrent?: () => Promise<void>;
    rasterFacts: IPageRasterDetectionResult;
    annotatedPages: ReadonlySet<number>;
    source?: Blob;
    refreshSource?: () => Promise<Blob>;
    readonly sessionId?: number | undefined;
    pdf: IPdfDocument;
}
