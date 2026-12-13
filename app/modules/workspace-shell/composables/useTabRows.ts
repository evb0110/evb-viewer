import type { ICompactTabRow, TTabView } from '@app/types/tabs';
import { getDocumentRefBaseName } from '@app/utils/documentRef';

export function resolveTabRow(tab: TTabView, activeTabId: string | null, emptyLabel: string): ICompactTabRow {
    return {
        id: tab.id,
        title: getDocumentRefBaseName(tab.originalPath) ?? tab.fileName ?? emptyLabel,
        label: tab.fileName ?? emptyLabel,
        isActive: tab.id === activeTabId,
        isDirty: tab.isDirty,
        isBusy: tab.isBusy,
    };
}
