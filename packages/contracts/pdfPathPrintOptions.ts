import type { TPageNumber } from '@contracts/pageNumbers';
import type { TRequestId } from '@contracts/shared';

export interface IPdfPathPrintOptions {
    pageNumbers?: TPageNumber[];
    requestId?: TRequestId;
    viewMode: 'single' | 'facing' | 'facing-first-single';
    orientation: 'auto' | 'portrait' | 'landscape';
}

export interface IPdfDataPrintOptions {
    requestId?: TRequestId;
}

export interface IPdfNativePrintDialogOpenedEvent {
    requestId: TRequestId;
}
