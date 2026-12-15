import { describe, expect, it } from 'vitest';
import { ref } from 'vue';
import { useAppShellToolPages } from '@app/modules/workspace-shell/composables/useAppShellToolPages';
import type { TStartSection } from '@app/types/startSection';
import type { ITab } from '@app/types/tabs';

// A window of tabs: `documents` hold a file, the rest show Start in the section
// recorded for them (Recent by default).
function createShell(options: { tabIds: string[]; activeTabId: string; documents?: string[]; sections?: Record<string, TStartSection> }) {
    const tabs = ref<ITab[]>(options.tabIds.map((id) => ({ id })));
    const activeTabId = ref(options.activeTabId);
    const sections = ref<Record<string, TStartSection>>({ ...options.sections });
    const documents = new Set(options.documents ?? []);
    let nextTabNumber = 1;
    const pages = useAppShellToolPages({
        activePaneId: ref('pane-1'),
        activateTabById: (tabId) => {
            activeTabId.value = tabId;
        },
        createTab: ({ activate }) => {
            const tab = { id: `new-${nextTabNumber++}` };
            tabs.value = [...tabs.value, tab];
            if (activate) {
                activeTabId.value = tab.id;
            }
            return tab;
        },
        findEmptyTab: (isReusable) => {
            const active = tabs.value.find((tab) => tab.id === activeTabId.value);
            return [active, ...tabs.value].find((tab) => tab !== undefined && !documents.has(tab.id) && isReusable(tab)) ?? null;
        },
        getTabStartSection: (tabId) => sections.value[tabId] ?? 'recent',
        setTabStartSection: (tabId, section) => {
            sections.value = { ...sections.value, [tabId]: section };
        },
    });
    return { activeTabId, pages, sections, tabs };
}

describe('useAppShellToolPages', () => {
    it('opens Combine in the active Start tab', () => {
        const shell = createShell({ tabIds: ['start'], activeTabId: 'start' });

        shell.pages.openCombinePage();

        expect(shell.tabs.value.map((tab) => tab.id)).toEqual(['start']);
        expect(shell.activeTabId.value).toBe('start');
        expect(shell.sections.value.start).toBe('combine');
    });

    it('opens Combine in a new tab when every tab holds a document', () => {
        const shell = createShell({ tabIds: ['doc'], activeTabId: 'doc', documents: ['doc'] });

        shell.pages.openCombinePage();

        expect(shell.tabs.value.map((tab) => tab.id)).toEqual(['doc', 'new-1']);
        expect(shell.activeTabId.value).toBe('new-1');
        expect(shell.sections.value['new-1']).toBe('combine');
    });

    it('returns to the tab that already shows Combine instead of opening another', () => {
        const shell = createShell({ tabIds: ['doc', 'combine'], activeTabId: 'doc', documents: ['doc'], sections: { combine: 'combine' } });

        shell.pages.openCombinePage();

        expect(shell.tabs.value).toHaveLength(2);
        expect(shell.activeTabId.value).toBe('combine');
    });

    it('opens Settings in another tab instead of replacing a Start tab that shows Combine', () => {
        const shell = createShell({ tabIds: ['combine'], activeTabId: 'combine', sections: { combine: 'combine' } });

        shell.pages.openSettingsPage();

        expect(shell.sections.value.combine).toBe('combine');
        expect(shell.activeTabId.value).toBe('new-1');
        expect(shell.sections.value['new-1']).toBe('settings');
    });

    it('targets the existing Settings tab for a deep link without interrupting other work', () => {
        const shell = createShell({
            tabIds: ['doc', 'combine', 'prefs'],
            activeTabId: 'doc',
            documents: ['doc'],
            sections: { combine: 'combine', prefs: 'settings' },
        });
        expect(shell.pages.openSettingsPage()).toBe('prefs');
        expect(shell.activeTabId.value).toBe('prefs');
        expect(shell.tabs.value).toHaveLength(3);
        expect(shell.sections.value.combine).toBe('combine');
    });

    it('opens Combine in another tab instead of replacing a Start tab that shows Settings', () => {
        const shell = createShell({ tabIds: ['settings', 'recent'], activeTabId: 'settings', sections: { settings: 'settings' } });

        shell.pages.openCombinePage();

        expect(shell.sections.value.settings).toBe('settings');
        expect(shell.activeTabId.value).toBe('recent');
        expect(shell.sections.value.recent).toBe('combine');
    });
});
