import type { Ref } from 'vue';
import type { TStartSection } from '@app/types/startSection';
import type { ITab } from '@app/types/tabs';

interface IAppShellToolPageOptions {
    activePaneId: Ref<string | null>;
    activateTabById: (tabId: string) => void;
    createTab: (options: { paneId: string | null; activate: boolean }) => ITab;
    /** The first tab without a document that `isReusable` accepts. */
    findEmptyTab: (isReusable: (tab: ITab) => boolean) => ITab | null;
    getTabStartSection: (tabId: string) => TStartSection;
    setTabStartSection: (tabId: string, section: TStartSection) => void;
}

// Settings and Combine are Start sections, so a menu opens them in a tab. A
// Start tab is reused only when it shows Recent or the requested section
// already: one showing another section may hold work, such as a running
// combine, that switching away would cancel.
export const useAppShellToolPages = (options: IAppShellToolPageOptions) => {
    function openStartSection(section: TStartSection) {
        const tab =
            options.findEmptyTab((candidate) => {
                const current = options.getTabStartSection(candidate.id);
                return current === 'recent' || current === section;
            }) ??
            options.createTab({
                paneId: options.activePaneId.value,
                activate: true,
            });
        options.setTabStartSection(tab.id, section);
        options.activateTabById(tab.id);
        return tab.id;
    }

    return {
        openCombinePage: () => openStartSection('combine'),
        openSettingsPage: () => openStartSection('settings'),
    };
};
