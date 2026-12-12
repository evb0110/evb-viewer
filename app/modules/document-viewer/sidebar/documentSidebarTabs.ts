export type TDocumentSidebarTab = 'annotations' | 'thumbnails' | 'bookmarks' | 'search' | 'text';

export interface IDocumentSidebarCapabilities {
    annotations: boolean;
    bookmarks: boolean;
    pages: boolean;
    search: boolean;
    text?: boolean;
}

export const DOCUMENT_SIDEBAR_TAB_ORDER = [
    'annotations',
    'thumbnails',
    'bookmarks',
    'search',
    'text',
] as const satisfies readonly TDocumentSidebarTab[];

export function resolveDocumentSidebarTabs(capabilities: IDocumentSidebarCapabilities): TDocumentSidebarTab[] {
    return DOCUMENT_SIDEBAR_TAB_ORDER.filter(
        (tab) =>
            ({
                annotations: capabilities.annotations,
                thumbnails: capabilities.pages,
                bookmarks: capabilities.bookmarks,
                search: capabilities.search,
                text: capabilities.text,
            })[tab],
    );
}

export function reconcileDocumentSidebarTab(current: TDocumentSidebarTab, available: readonly TDocumentSidebarTab[]) {
    return available.includes(current) ? current : available.includes('thumbnails') ? 'thumbnails' : (available[0] ?? null);
}
