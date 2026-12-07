// @vitest-environment happy-dom

import {afterEach, describe, expect, it, vi} from 'vitest';
import {createApp, defineComponent, h, nextTick} from 'vue';
import type {App} from 'vue';
import {requirePaneId, type IEditorPaneState} from '@contracts/editorPanes';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireTabId} from '@contracts/windowTabs';
import type {ITab} from '@app/types/tabs';
import type {ITabLifecycleState} from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import {createWorkspaceDocumentController} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

// What the pane owns is which tabs it presents. Its children render an
// identifiable placeholder, so the assertions read the pane's markup instead
// of a document workspace or a tab strip.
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
        },
        setup(props) {
            return () =>
                h('div', {
                    class: 'tab-bar-stub',
                    'data-pane-presentation': props.panePresentation,
                });
        },
    }),
}));

const targets = vi.hoisted(() => ({desktop: true, listTargetWindows: vi.fn()}));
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
    return {id: tabId};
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
}) {
    const {default: EditorPaneView} = await import('@app/modules/workspace-shell/components/EditorPaneView.vue');
    const pane: IEditorPaneState = {
        paneId: requirePaneId('pane-1'),
        tabIds: tabIds.map((tabId) => requireTabId(tabId)),
        activeTabId: activeTabId === null ? null : requireTabId(activeTabId),
    };
    const documentSessionsByTabId = Object.fromEntries(
        tabIds.map((tabId) => [
            tabId,
            createWorkspaceDocumentController({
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
    const app = createApp(
        defineComponent({
            setup() {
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
                    });
            },
        }),
    );
    const host = document.createElement('div');
    document.body.append(host);
    app.mount(host);
    mountedApp = app;
    mountedHost = host;
    return {host};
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
        const {host} = await mountEditorPane({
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
        const {host} = await mountEditorPane({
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
});

describe('#1608 desktop window transfer target feedback', () => {
    it('explains a failed desktop destination query when the tab menu opens', async () => {
        const {default: TabBar} = await vi.importActual<typeof import('@app/modules/workspace-shell/components/layout/TabBar.vue')>(
            '@app/modules/workspace-shell/components/layout/TabBar.vue',
        );
        const messages: string[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: {title: string; description?: string}) => {
                messages.push([notice.title, notice.description].filter(Boolean).join(' '));
            },
        }));
        targets.listTargetWindows.mockRejectedValue(new Error('Window registry unavailable'));
        const app = createApp({
            render: () =>
                h(TabBar, {
                    tabs: [{id: 'tab-1', fileName: 'a.pdf', originalPath: null, isDirty: false, isDjvu: false}],
                    activeTabId: 'tab-1',
                }),
        });
        const slot = defineComponent({
            inheritAttrs: false,
            setup:
                (_props, {slots}) =>
                () =>
                    slots.default?.(),
        });
        app.component('AppTooltip', slot);
        app.component('UDropdownMenu', slot);
        app.component('Icon', slot);
        const host = document.createElement('div');
        document.body.append(host);
        app.mount(host);
        try {
            host.querySelector('[role="tab"]')!.dispatchEvent(new MouseEvent('contextmenu', {bubbles: true}));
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
