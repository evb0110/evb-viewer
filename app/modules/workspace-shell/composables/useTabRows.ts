import type { TStartSection } from '@app/types/startSection';
import type { ICompactTabRow, TTabView } from '@app/types/tabs';
import { getDocumentRefBaseName } from '@app/utils/documentRef';

const START_TAB_KEYS = {
    recent: 'emptyState.start',
    combine: 'dialogs.combineFiles',
    settings: 'toolbar.settings',
} as const satisfies Readonly<Record<TStartSection, string>>;

export function startTabLabelKey(section: TStartSection = 'recent') {
    return START_TAB_KEYS[section];
}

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
