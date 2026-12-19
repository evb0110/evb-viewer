import type { TStartSection } from '@app/types/startSection';
import type { ITabMetadataCore } from '@contracts/windowTabs';

/** A tab in the pane graph. Its document lives in the tab's document controller. */
export interface ITab {
    id: string;
}

/** What the tab bar shows for one tab. `isBusy`: a job runs on the tab's document. */
export type TTabView = ITab & ITabMetadataCore & { isBusy: boolean; startSection?: TStartSection };

export interface ICreateTabOptions {
    paneId?: string | null;
    /**
     * Shows the new tab (the default) or keeps it behind the shown one. A
     * promise stages it: laid out and painting behind its pane's shown tab,
     * out of the tab bar, and shown in one step if the promise yields true.
     */
    activate?: boolean | Promise<boolean>;
}

/** How an open places the tab it creates. */
export interface ITabPlacement {
    activate: NonNullable<ICreateTabOptions['activate']>;
    signal?: AbortSignal;
}

export interface ICompactTabRow {
    id: string;
    title: string;
    label: string;
    isActive: boolean;
    isDirty: boolean;
    isBusy: boolean;
}

export interface ICompactTabGroup {
    id: string;
    rows: ICompactTabRow[];
}
