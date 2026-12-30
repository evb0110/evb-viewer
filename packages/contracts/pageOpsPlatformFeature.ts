import type { IPageGeometry } from '@contracts/decodePageGeometry';
import type { IPdfNativeTextBoxAppearanceMetadata, IPdfNativeTextBoxAppearanceRequest } from '@contracts/electronApiDocuments';
import type {
    IPageOpsCancelActiveResult,
    IPageOpsExtractResult,
    IPageOpsMutationOptions,
    IPageOpsResult,
    TPageOpsPageSelection,
    TPageOpsRotationAngle,
} from '@contracts/electronApiPageOps';
import type { IPageMoveRangeSegment, TPageNumber } from '@contracts/pageNumbers';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { ICropMargins, TRequestId } from '@contracts/shared';

export interface IPageOpsCapability {
    renderTextBoxAppearance: (
        workingCopyPath: string | null,
        request: IPdfNativeTextBoxAppearanceRequest,
        options?: { signal?: AbortSignal },
    ) => Promise<IPdfNativeTextBoxAppearanceMetadata & { data: Uint8Array }>;
    delete: (
        workingCopyPath: string,
        pages: TPageOpsPageSelection,
        totalPages: number,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    deleteRanges: (
        workingCopyPath: string,
        ranges: IPageMoveRangeSegment[],
        totalPages: number,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    extract: (workingCopyPath: string, pages: TPageOpsPageSelection) => Promise<IPageOpsExtractResult>;
    reorder: (workingCopyPath: string, newOrder: number[], options?: IPageOpsMutationOptions) => Promise<IPageOpsResult>;
    move: (
        workingCopyPath: string,
        startPage: number,
        endPage: number,
        insertAt: number,
        totalPages: number,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    moveRanges: (
        workingCopyPath: string,
        ranges: IPageMoveRangeSegment[],
        insertAt: number,
        totalPages: number,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    insert: (workingCopyPath: string, totalPages: number, afterPage: number, options?: IPageOpsMutationOptions) => Promise<IPageOpsResult>;
    insertFile: (
        workingCopyPath: string,
        totalPages: number,
        afterPage: number,
        sourcePaths: string[],
        requestId?: TRequestId,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    rotate: (
        workingCopyPath: string,
        pages: TPageOpsPageSelection,
        totalPages: number,
        angle: TPageOpsRotationAngle,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    crop: (
        workingCopyPath: string,
        pages: TPageOpsPageSelection,
        totalPages: number,
        margins: ICropMargins,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    removeCrop: (
        workingCopyPath: string,
        pages: TPageOpsPageSelection,
        totalPages: number,
        options?: IPageOpsMutationOptions,
    ) => Promise<IPageOpsResult>;
    // Desktop stops the queued or running native tool; the browser ends
    // the operation's dedicated engine worker. A call whose result is
    // already being written completes and counts as committing.
    cancelActive: (workingCopyPath: string) => Promise<IPageOpsCancelActiveResult>;
    getPageGeometry: (workingCopyPath: string, pageNumber: TPageNumber) => Promise<IPageGeometry>;
    // The document's outline as the native catalog reader keeps it: names
    // and actions other than GoTo stay what the source says.
    readOutline: (workingCopyPath: string) => Promise<IPdfBookmarkEntry[]>;
}
