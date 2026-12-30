import type { IPdfSearchProgress, IPdfSearchRequestOptions, IPdfSearchResponse } from '@contracts/search';
import type { TRequestId } from '@contracts/shared';

export interface ISearchCapability {
    run: (pdfPath: string, query: string, options?: IPdfSearchRequestOptions) => Promise<IPdfSearchResponse>;
    warmIndex: (pdfPath: string, options?: IPdfSearchRequestOptions) => Promise<boolean>;
    cancel: (requestId?: TRequestId) => Promise<{ canceled: boolean }>;
    resetCache: () => Promise<boolean>;
    onProgress: (callback: (payload: IPdfSearchProgress) => void) => () => void;
}
