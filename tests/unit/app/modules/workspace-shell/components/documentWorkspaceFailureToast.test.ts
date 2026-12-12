import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, shallowRef, type App } from 'vue';
import type { IFailureToastTarget } from '@app/composables/useFailureToast';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';

const renderFailure = ref(false);

// Keep the real tab boundary, controller and toast presenter. Only the PDF
// workspace is replaced with a renderer that can hit the reported page error.
vi.mock('@app/modules/workspace-shell/components/DocumentWorkspace.vue', () => {
    const Page = defineComponent({
        props: {
            page: {
                type: Number,
                required: true,
            },
        },
        setup: (props) => () => h('p', String(requirePageNumber(props.page, 1))),
    });
    return {
        __esModule: true,
        default: defineComponent({
            name: 'FailingDocumentWorkspace',
            // Two descendants observe the same invalid page during one render
            // update, before the boundary can replace the failed subtree.
            setup: () => () =>
                h(
                    'section',
                    Array.from({ length: 2 }, (_, index) =>
                        h(Page, {
                            key: index,
                            page: renderFailure.value ? 2 : 1,
                        }),
                    ),
                ),
        }),
    };
});

const recentOpen = vi.hoisted(() => ({ followed: null as Promise<boolean> | null }));
vi.mock('@app/modules/pdf-viewer/public/component-exports/pdfEmptyState', () => ({
    PdfEmptyState: defineComponent({
        emits: ['reveal-recent', 'open-recent'],
        setup:
            (_props, { emit }) =>
            () =>
                h('div', [
                    h(
                        'button',
                        {
                            onClick: () =>
                                emit('reveal-recent', {
                                    originalPath: '/docs/recent.pdf',
                                    fileName: 'recent.pdf',
                                }),
                        },
                        'Reveal recent',
                    ),
                    h(
                        'button',
                        {
                            onClick: () =>
                                emit(
                                    'open-recent',
                                    {
                                        originalPath: '/docs/recent.djvu',
                                        fileName: 'recent.djvu',
                                    },
                                    false,
                                    (opening: Promise<boolean>) => {
                                        recentOpen.followed = opening;
                                    },
                                ),
                        },
                        'Open recent',
                    ),
                ]),
    }),
}));

vi.mock('@app/composables/useRecentFiles', () => ({
    useRecentFiles: () => ({
        recentFiles: ref([]),
        isResolved: ref(true),
        error: ref(null),
        loadRecentFiles: async () => undefined,
    }),
}));

let app: App | null = null;
let host: HTMLElement | null = null;

afterEach(() => {
    app?.unmount();
    host?.remove();
    app = null;
    host = null;
    renderFailure.value = false;
    vi.unstubAllGlobals();
});

describe('document workspace failure presentation (C4)', () => {
    it('presents exactly one error toast when one workspace render fails in multiple descendants', async () => {
        type TToast = Parameters<IFailureToastTarget['add']>[0];
        const toasts = shallowRef(new Map<string, TToast>());
        // Nuxt UI identifies toasts by id: another add with the same id updates
        // the existing toast. Count rendered presentations, not add calls.
        vi.stubGlobal('useToast', (): IFailureToastTarget => ({
            add: (toast) => {
                toasts.value = new Map(toasts.value).set(toast.id ?? String(toasts.value.size), toast);
            },
        }));
        const state = new Map<string, unknown>();
        vi.stubGlobal('useState', (key: string, initial: () => unknown) => {
            if (!state.has(key)) {
                state.set(key, ref(initial()));
            }
            return state.get(key);
        });
        const loggedErrors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const { useWorkspaceDocumentSessions } =
            await import('@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions');
        const { default: DocumentWorkspaceTab } = await import('@app/modules/workspace-shell/components/DocumentWorkspaceTab.vue');
        host = document.createElement('div');
        document.body.append(host);
        app = createApp(
            defineComponent({
                setup() {
                    const sessions = useWorkspaceDocumentSessions({
                        activeTabId: ref('tab-a'),
                        tabs: ref([{ id: 'tab-a' }]),
                    });
                    const session = sessions.getSession('tab-a')!;
                    session.commitFile({
                        originalPath: requireDocumentRef('/docs/a.pdf'),
                        isDjvu: false,
                        revisionInfo: null,
                    });
                    return () =>
                        h('main', [
                            h(DocumentWorkspaceTab, {
                                tabId: 'tab-a',
                                documentSession: session,
                                isActive: true,
                                isRenderActive: true,
                                isTabTransitionBusy: false,
                                startSection: 'recent',
                                isWorkspaceLayoutResizing: false,
                            }),
                            ...[...toasts.value.values()].map((toast) =>
                                h(
                                    'div',
                                    {
                                        role: 'status',
                                        'data-toast-color': toast.color,
                                    },
                                    [
                                        h('strong', toast.title),
                                        typeof toast.description === 'function' ? toast.description() : toast.description,
                                        ...(toast.actions?.map((action) => h('button', { onClick: action.onClick }, action.label)) ?? []),
                                    ],
                                ),
                            ),
                        ]);
                },
            }),
        );
        app.component(
            'ClientOnly',
            defineComponent({
                setup:
                    (_props, { slots }) =>
                    () =>
                        slots.default?.(),
            }),
        );
        app.component(
            'UButton',
            defineComponent({
                props: ['label'],
                setup: (props) => () => h('button', props.label),
            }),
        );
        app.mount(host);
        await vi.waitFor(() => expect(host?.querySelector('.workspace-host p')?.textContent).toBe('1'));

        renderFailure.value = true;
        await nextTick();
        await nextTick();

        expect(host.querySelector('[role="alert"]')?.textContent).toContain(
            'Page number must be a positive safe integer within the document',
        );
        expect(loggedErrors).toHaveBeenCalled();
        const errorToasts = host.querySelectorAll('[role="status"][data-toast-color="error"]');
        expect(errorToasts).toHaveLength(1);
        expect(errorToasts[0]?.textContent).toContain('errors.runtime.copy');
    });
});

it.each(['reject'])('#1608 explains a failed Recent show-in-folder action (%s)', async () => {
    const messages: string[] = [];
    vi.stubGlobal('useToast', () => ({
        add: (notice: { title: string; description?: string }) => {
            messages.push([notice.title, notice.description].filter(Boolean).join(' '));
        },
    }));
    vi.stubGlobal(
        'window',
        Object.assign(window, {
            electronAPI: createElectronPlatformApiFixture({
                documentWindow: {
                    showItemInFolder: async () => {
                        throw new Error('Recent file manager unavailable');
                    },
                },
            }),
        }),
    );
    const state = new Map<string, unknown>();
    vi.stubGlobal('useState', (key: string, initial: () => unknown) => {
        if (!state.has(key)) {
            state.set(key, ref(initial()));
        }
        return state.get(key);
    });
    const { createWorkspaceDocumentController } =
        await import('@app/modules/workspace-shell/document-sessions/workspaceDocumentController');
    const { default: DocumentWorkspaceTab } = await import('@app/modules/workspace-shell/components/DocumentWorkspaceTab.vue');
    host = document.createElement('div');
    document.body.append(host);
    const recentSession = createWorkspaceDocumentController({ tabId: 'recent' });
    app = createApp({
        render: () =>
            h(DocumentWorkspaceTab, {
                tabId: 'recent',
                documentSession: recentSession,
                isActive: true,
                isRenderActive: true,
                isTabTransitionBusy: false,
                startSection: 'recent',
                isWorkspaceLayoutResizing: false,
            }),
    });
    app.component(
        'ClientOnly',
        defineComponent({
            setup:
                (_props, { slots }) =>
                () =>
                    slots.default?.(),
        }),
    );
    app.mount(host);
    try {
        host.querySelector('button')!.click();
        await vi.waitFor(() => expect(messages.join(' ')).toMatch(/folder|reveal/i));
    } finally {
        Reflect.deleteProperty(window, 'electronAPI');
    }
});

it('ends a cold Start Recent open whose claim another open took while its workspace mounts', async () => {
    vi.stubGlobal('useToast', () => ({ add: () => undefined }));
    vi.stubGlobal('window', Object.assign(window, { electronAPI: createElectronPlatformApiFixture() }));
    const state = new Map<string, unknown>();
    vi.stubGlobal('useState', (key: string, initial: () => unknown) => {
        if (!state.has(key)) {
            state.set(key, ref(initial()));
        }
        return state.get(key);
    });
    const { createWorkspaceDocumentController } =
        await import('@app/modules/workspace-shell/document-sessions/workspaceDocumentController');
    const { default: DocumentWorkspaceTab } = await import('@app/modules/workspace-shell/components/DocumentWorkspaceTab.vue');
    host = document.createElement('div');
    document.body.append(host);
    const session = createWorkspaceDocumentController({ tabId: 'cold' });
    app = createApp({
        render: () =>
            h(DocumentWorkspaceTab, {
                tabId: 'cold',
                documentSession: session,
                isActive: true,
                isRenderActive: true,
                isTabTransitionBusy: false,
                startSection: 'recent',
                isWorkspaceLayoutResizing: false,
            }),
    });
    app.component(
        'ClientOnly',
        defineComponent({
            setup:
                (_props, { slots }) =>
                () =>
                    slots.default?.(),
        }),
    );
    app.component('UProgress', defineComponent({ setup: () => () => h('div') }));
    app.mount(host);
    try {
        recentOpen.followed = null;
        [...host.querySelectorAll('button')].find((button) => button.textContent === 'Open recent')!.click();
        await nextTick();
        expect(session.snapshot.value.activeTransaction?.target?.originalPath).toBe('/docs/recent.djvu');
        // The workspace never mounts; another open takes the tab meanwhile.
        session.claimOpen({ kind: 'open', target: null });
        await expect(recentOpen.followed).resolves.toBe(false);
    } finally {
        Reflect.deleteProperty(window, 'electronAPI');
    }
});

describe('Start-page hold during file open', () => {
    function mountStartTab(options: { preClaimOpen?: boolean } = {}) {
        vi.stubGlobal('useToast', () => ({ add: () => undefined }));
        const state = new Map<string, unknown>();
        vi.stubGlobal('useState', (key: string, initial: () => unknown) => {
            if (!state.has(key)) {
                state.set(key, ref(initial()));
            }
            return state.get(key);
        });
        return Promise.all([
            import('@app/modules/workspace-shell/document-sessions/workspaceDocumentController'),
            import('@app/modules/workspace-shell/components/DocumentWorkspaceTab.vue'),
            import('@app/types/workspaceExpose'),
        ]).then(([{ createWorkspaceDocumentController }, { default: DocumentWorkspaceTab }, { createDefaultWorkspaceToolbarSnapshot }]) => {
            host = document.createElement('div');
            document.body.append(host);
            const session = createWorkspaceDocumentController({ tabId: 'start-hold' });
            if (options.preClaimOpen) {
                session.claimOpen({
                    kind: 'open',
                    target: { originalPath: requireDocumentRef('/docs/new-tab.pdf'), fileName: 'new-tab.pdf', isDjvu: false },
                });
            }
            app = createApp({
                render: () =>
                    h(DocumentWorkspaceTab, {
                        tabId: 'start-hold',
                        documentSession: session,
                        isActive: true,
                        isRenderActive: true,
                        isTabTransitionBusy: false,
                        startSection: 'recent',
                        isWorkspaceLayoutResizing: false,
                    }),
            });
            app.component(
                'ClientOnly',
                defineComponent({
                    setup:
                        (_props, { slots }) =>
                        () =>
                            slots.default?.(),
                }),
            );
            app.component('UProgress', defineComponent({ setup: () => () => h('div', { role: 'progressbar' }) }));
            app.mount(host);
            const readStart = () => host!.querySelector<HTMLElement>('.workspace-host__start')!;
            const readStartContent = () => readStart().firstElementChild as HTMLElement;
            const isStartShown = () => readStart().style.display !== 'none';
            return { session, readStart, readStartContent, isStartShown, createDefaultWorkspaceToolbarSnapshot };
        });
    }

    it('holds Start inert inside an intercepting overlay until the opening page shell arrives and suppresses the edge bar while held', async () => {
        vi.useFakeTimers();
        try {
            const { session, readStart, readStartContent, isStartShown, createDefaultWorkspaceToolbarSnapshot } = await mountStartTab();
            expect(isStartShown()).toBe(true);
            expect(readStart().inert).toBe(false);
            expect(readStartContent().inert).toBe(false);

            session.claimOpen({
                kind: 'open',
                target: { originalPath: requireDocumentRef('/docs/fast.pdf'), fileName: 'fast.pdf', isDjvu: false },
            });
            await nextTick();

            expect(isStartShown()).toBe(true);
            // Outer overlay stays non-inert to intercept clicks; inner Start content is inert.
            expect(readStart().inert).toBe(false);
            expect(readStartContent().inert).toBe(true);
            expect(host!.querySelector('.workspace-host__opening-progress')).toBeNull();

            // Page shell commits before the 250 ms cap: Start yields immediately.
            session.getView('start-hold')!.publishToolbarSnapshot({
                ...createDefaultWorkspaceToolbarSnapshot(),
                hasOpeningPageShell: true,
            });
            await nextTick();

            expect(isStartShown()).toBe(false);
            expect(readStartContent().inert).toBe(false);
            expect(host!.querySelector('.workspace-host__opening-progress')).not.toBeNull();
        } finally {
            vi.useRealTimers();
        }
    });

    it('yields Start at the 250 ms cap on slow opens and never shows Start on a pre-claimed new tab', async () => {
        vi.useFakeTimers();
        try {
            const { session, readStartContent, isStartShown } = await mountStartTab();
            session.claimOpen({
                kind: 'open',
                target: { originalPath: requireDocumentRef('/docs/slow.pdf'), fileName: 'slow.pdf', isDjvu: false },
            });
            await nextTick();
            expect(isStartShown()).toBe(true);

            vi.advanceTimersByTime(250);
            await nextTick();

            expect(isStartShown()).toBe(false);
            expect(readStartContent().inert).toBe(false);
            expect(host!.querySelector('.workspace-host__opening-progress')).not.toBeNull();
            expect(host!.querySelector('[data-testid="document-opening-indicator"]')).not.toBeNull();
        } finally {
            vi.useRealTimers();
        }

        app?.unmount();
        host?.remove();
        app = null;
        host = null;

        const { isStartShown: isNewTabStartShown } = await mountStartTab({ preClaimOpen: true });
        expect(isNewTabStartShown()).toBe(false);
        expect(host!.querySelector('.workspace-host__opening-progress')).not.toBeNull();
    });

    it('keeps Start on screen and restores focus when an open cancels or fails after adopting a PDF during the hold window', async () => {
        vi.useFakeTimers();
        try {
            const { session, readStartContent, isStartShown, createDefaultWorkspaceToolbarSnapshot } = await mountStartTab();
            const button = host!.querySelector<HTMLButtonElement>('.workspace-host__start button')!;
            button.focus();
            expect(document.activeElement).toBe(button);

            const txId = session.claimOpen({
                kind: 'open',
                target: { originalPath: requireDocumentRef('/docs/cancel.pdf'), fileName: 'cancel.pdf', isDjvu: false },
            });
            await nextTick();
            expect(isStartShown()).toBe(true);
            expect(readStartContent().inert).toBe(true);
            button.blur();

            session.cancelOpen(txId);
            await nextTick();
            await nextTick();

            expect(isStartShown()).toBe(true);
            expect(readStartContent().inert).toBe(false);
            expect(document.activeElement).toBe(button);

            // Adopted PDF fails before its opening shell appears: hasPdf stays true until cleanup runs.
            session.claimOpen({
                kind: 'open',
                target: { originalPath: requireDocumentRef('/docs/fail.pdf'), fileName: 'fail.pdf', isDjvu: false },
            });
            await nextTick();
            expect(readStartContent().inert).toBe(true);
            button.blur();

            const view = session.getView('start-hold')!;
            view.publishToolbarSnapshot({
                ...createDefaultWorkspaceToolbarSnapshot(),
                hasPdf: true,
            });
            session.markFailed({ title: 'Open failed', message: 'Corrupt PDF', failure: null });
            await nextTick();
            expect(isStartShown()).toBe(false);
            expect(document.activeElement).toBe(document.body);

            // Cleanup clears hasPdf and Start returns; focus restores to the initiating control.
            view.publishToolbarSnapshot(createDefaultWorkspaceToolbarSnapshot());
            await nextTick();
            await nextTick();

            expect(isStartShown()).toBe(true);
            expect(readStartContent().inert).toBe(false);
            expect(document.activeElement).toBe(button);
        } finally {
            vi.useRealTimers();
        }
    });
});
