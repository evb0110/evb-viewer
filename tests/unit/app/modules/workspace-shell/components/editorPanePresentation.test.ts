// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, inject, nextTick, ref } from 'vue';
import type { App } from 'vue';
import { requirePaneId, type IEditorPaneState } from '@contracts/editorPanes';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireTabId } from '@contracts/windowTabs';
import type { ITab } from '@app/types/tabs';
import type { ITabLifecycleState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { provideDocumentContextRegistry, type TDocumentContext } from '@app/modules/workspace-shell/documentContext';
import { documentViewActivatePaneKey, type IDocumentActivity } from '@app/modules/workspace-shell/documentActivity';
import type { TTabView } from '@app/types/tabs';
import { cast } from '@tests/helpers/cast';

// What the pane owns is which tabs it presents. Its children render an
// identifiable placeholder, so the assertions read the pane's markup instead
// of a document workspace or a tab strip.
const workspaceStubHooks = vi.hoisted(() => ({
    activatePaneByTabId: new Map<string, (() => void) | null>(),
}));

vi.mock('@app/modules/workspace-shell/components/DocumentWorkspaceTab.vue', () => ({
    default: defineComponent({
        name: 'DocumentWorkspaceTabStub',
        props: {
            tabId: {
                type: String,
                required: true,
            },
            isRenderActive: {
                type: Boolean,
                default: false,
            },
        },
        setup(props) {
            workspaceStubHooks.activatePaneByTabId.set(props.tabId, inject(documentViewActivatePaneKey, null));
            return () =>
                h('div', {
                    class: 'workspace-host-stub',
                    'data-host-tab-id': props.tabId,
                    'data-render-active': props.isRenderActive ? 'true' : 'false',
                });
        },
    }),
}));

vi.mock('@app/modules/workspace-shell/components/layout/TabBar.vue', () => ({
    default: defineComponent({
        name: 'TabBarStub',
        props: {
            panePresentation: {
                type: String,
                default: 'single',
            },
            tabs: {
                type: Array as () => TTabView[],
                default: () => [],
            },
        },
        setup(props) {
            return () =>
                h(
                    'div',
                    {
                        class: 'tab-bar-stub',
                        'data-pane-presentation': props.panePresentation,
                    },
                    props.tabs.map((tab) => h('span', { 'data-stub-tab-id': tab.id, 'data-busy': String(tab.isBusy) })),
                );
        },
    }),
}));

const targets = vi.hoisted(() => ({ desktop: true, listTargetWindows: vi.fn() }));
vi.mock('@app/utils/platformWindowTabs', () => ({
    canUseNativeWindowTabTransfers: () => targets.desktop,
    getWindowTabsCapability: () => targets,
}));

let mountedApp: App | null = null;
let mountedHost: HTMLElement | null = null;

afterEach(() => {
    mountedApp?.unmount();
    mountedApp = null;
    mountedHost?.remove();
    mountedHost = null;
});

function createTab(tabId: string): ITab {
    return { id: tabId };
}

async function mountEditorPane({
    activePaneId = 'pane-1',
    activeTabId,
    inPlace = false,
    isShellActive = true,
    paneCount = 1,
    startBusyTabIds,
    tabIds,
    tabLifecycleById = {},
    zenActiveTabId = null,
    zenMode = false,
    sharedDocumentTabIds = [],
    activityByTabId = {},
}: {
    activePaneId?: string | null;
    activeTabId: string | null;
    inPlace?: boolean;
    isShellActive?: boolean;
    paneCount?: number;
    startBusyTabIds?: ReadonlySet<string>;
    tabIds: string[];
    tabLifecycleById?: Record<string, ITabLifecycleState>;
    zenActiveTabId?: string | null;
    zenMode?: boolean;
    /** Tabs that are linked views of one document. */
    sharedDocumentTabIds?: string[];
    activityByTabId?: Record<string, IDocumentActivity[]>;
}) {
    const { default: EditorPaneView } = await import('@app/modules/workspace-shell/components/EditorPaneView.vue');
    const pane: IEditorPaneState = {
        paneId: requirePaneId('pane-1'),
        tabIds: tabIds.map((tabId) => requireTabId(tabId)),
        activeTabId: activeTabId === null ? null : requireTabId(activeTabId),
    };
    const sharedController = sharedDocumentTabIds.length
        ? createWorkspaceDocumentController({
              tabId: sharedDocumentTabIds[0]!,
              assignment: {
                  fileName: 'shared.pdf',
                  originalPath: requireDocumentRef('/documents/shared.pdf'),
                  isDirty: false,
                  isDjvu: false,
              },
          })
        : null;
    sharedDocumentTabIds.slice(1).forEach((tabId) => sharedController!.addView(tabId));
    const documentSessionsByTabId = Object.fromEntries(
        tabIds.map((tabId) => [
            tabId,
            sharedDocumentTabIds.includes(tabId)
                ? sharedController!
                : createWorkspaceDocumentController({
                      tabId,
                      assignment: {
                          fileName: `${tabId}.pdf`,
                          originalPath: requireDocumentRef(`/documents/${tabId}.pdf`),
                          isDirty: false,
                          isDjvu: false,
                      },
                  }),
        ]),
    );
    const onActivatePane = vi.fn();
    const app = createApp(
        defineComponent({
            setup() {
                // The pane's host registers each document's context; a tab reads its jobs there.
                const registry = provideDocumentContextRegistry();
                for (const [tabId, activity] of Object.entries(activityByTabId)) {
                    registry.set(documentSessionsByTabId[tabId]!, cast<TDocumentContext>({ documentActivity: ref(activity) }));
                }
                return () =>
                    h(EditorPaneView, {
                        pane,
                        paneCount,
                        inPlace,
                        tabs: tabIds.map(createTab),
                        activePaneId,
                        isShellActive,
                        isTabTransitionBusy: false,
                        tabContextAvailability: null,
                        startPresentationByTabId: {},
                        startBusyTabIds,
                        tabLifecycleById,
                        documentSessionsByTabId,
                        zenMode,
                        zenActiveTabId,
                        isWorkspaceLayoutResizing: false,
                        onActivatePane,
                    });
            },
        }),
    );
    const host = document.createElement('div');
    document.body.append(host);
    app.mount(host);
    mountedApp = app;
    mountedHost = host;
    return { host, onActivatePane, documentSessionsByTabId };
}

function readHost(root: HTMLElement, tabId: string) {
    const element = root.querySelector<HTMLElement>(`[data-host-tab-id="${tabId}"]`);
    if (!element) {
        throw new Error(`The pane never mounted a host for ${tabId}.`);
    }
    return element;
}

describe('editor pane presentation', () => {
    it('presents only the active tab, including while another tab opens a document', async () => {
        const { host } = await mountEditorPane({
            activeTabId: 'tab-new',
            tabIds: ['tab-old', 'tab-new', 'tab-idle'],
        });

        // A new tab shows its own opening; the tab it replaced is not kept on
        // screen over it.
        expect(readHost(host, 'tab-new').style.display).not.toBe('none');
        expect(readHost(host, 'tab-old').style.display).toBe('none');
        expect(readHost(host, 'tab-idle').style.display).toBe('none');
    });

    it('marks tabs render-inactive when the shell deactivates while keeping busy Start tabs mounted', async () => {
        const { host } = await mountEditorPane({
            activePaneId: null,
            activeTabId: 'tab-settings',
            isShellActive: false,
            tabIds: ['tab-settings', 'tab-combine'],
            startBusyTabIds: new Set(['tab-combine']),
            zenMode: true,
            zenActiveTabId: 'tab-settings',
        });

        expect(readHost(host, 'tab-settings').dataset.renderActive).toBe('false');
        expect(readHost(host, 'tab-combine').dataset.renderActive).toBe('false');
    });

    it('provides a pane activation hook to descendants so keyboard Details in an inactive split pane activates its pane', async () => {
        workspaceStubHooks.activatePaneByTabId.clear();
        const { onActivatePane } = await mountEditorPane({
            activePaneId: 'pane-2',
            activeTabId: 'tab-inactive',
            paneCount: 2,
            tabIds: ['tab-inactive'],
        });

        const activatePane = workspaceStubHooks.activatePaneByTabId.get('tab-inactive');
        expect(activatePane).toBeTypeOf('function');
        activatePane!();
        expect(onActivatePane).toHaveBeenCalledExactlyOnceWith('pane-1');
    });
});

describe('the tab busy mark', () => {
    it('marks every tab of a document that runs a job, linked views included, and no other tab', async () => {
        const job: IDocumentActivity = { id: 'page-op', kind: 'page-op', label: 'Rotating', surface: 'chip' };
        const { host } = await mountEditorPane({
            activeTabId: 'tab-a',
            tabIds: ['tab-a', 'tab-b', 'tab-other'],
            sharedDocumentTabIds: ['tab-a', 'tab-b'],
            activityByTabId: { 'tab-a': [job] },
        });
        const busy = Object.fromEntries(
            [...host.querySelectorAll<HTMLElement>('[data-stub-tab-id]')].map((tab) => [tab.dataset.stubTabId, tab.dataset.busy]),
        );
        expect(busy).toEqual({ 'tab-a': 'true', 'tab-b': 'true', 'tab-other': 'false' });
    });

    it('marks a tab busy while its view holds a mount lock and clears it on release', async () => {
        const { host, documentSessionsByTabId } = await mountEditorPane({
            activeTabId: 'tab-reader',
            tabIds: ['tab-cleanup', 'tab-reader'],
        });
        const view = documentSessionsByTabId['tab-cleanup']!.getView('tab-cleanup')!;
        const release = view.holdMounted('scan-cleanup');
        await nextTick();
        const readBusy = () =>
            Object.fromEntries(
                [...host.querySelectorAll<HTMLElement>('[data-stub-tab-id]')].map((tab) => [tab.dataset.stubTabId, tab.dataset.busy]),
            );
        expect(readBusy()).toEqual({ 'tab-cleanup': 'true', 'tab-reader': 'false' });

        release();
        await nextTick();
        expect(readBusy()).toEqual({ 'tab-cleanup': 'false', 'tab-reader': 'false' });
    });

    it('keeps a view-held tab mounted in Zen mode while marking a Zen-hidden split pane render-inactive', async () => {
        const { host, documentSessionsByTabId } = await mountEditorPane({
            activePaneId: 'pane-2',
            activeTabId: 'tab-cleanup',
            paneCount: 2,
            tabIds: ['tab-cleanup'],
            zenMode: true,
            zenActiveTabId: 'tab-other-pane',
        });
        const view = documentSessionsByTabId['tab-cleanup']!.getView('tab-cleanup')!;
        const release = view.holdMounted('scan-cleanup');
        await nextTick();

        expect(readHost(host, 'tab-cleanup').dataset.renderActive).toBe('false');
        release();
    });
});

describe('#1608 desktop window transfer target feedback', () => {
    it('explains a failed desktop destination query when the tab menu opens', async () => {
        const { default: TabBar } = await vi.importActual<typeof import('@app/modules/workspace-shell/components/layout/TabBar.vue')>(
            '@app/modules/workspace-shell/components/layout/TabBar.vue',
        );
        const messages: string[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: { title: string; description?: string }) => {
                messages.push([notice.title, notice.description].filter(Boolean).join(' '));
            },
        }));
        targets.listTargetWindows.mockRejectedValue(new Error('Window registry unavailable'));
        const app = createApp({
            render: () =>
                h(TabBar, {
                    tabs: [{ id: 'tab-1', fileName: 'a.pdf', originalPath: null, isDirty: false, isDjvu: false, isBusy: false }],
                    activeTabId: 'tab-1',
                }),
        });
        const slot = defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { slots }) =>
                () =>
                    slots.default?.(),
        });
        app.component('AppTooltip', slot);
        app.component('AppDropdownMenu', slot);
        app.component('AppIcon', slot);
        const host = document.createElement('div');
        document.body.append(host);
        app.mount(host);
        try {
            host.querySelector('[role="tab"]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true }));
            await nextTick();
            await Promise.resolve();
            expect(messages.join(' ')).toMatch(/window|destination|transfer/i);
        } finally {
            app.unmount();
            host.remove();
            vi.unstubAllGlobals();
        }
    });
});
