// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick, reactive, ref } from 'vue';
import { afterAll, describe, expect, it, onTestFinished, vi } from 'vitest';
import type { ISettingsPresentation, IStartPresentation, TStartSection } from '@app/types/startSection';
import PdfEmptyState from '@app/modules/pdf-viewer/components/PdfEmptyState.vue';

vi.mock('@app/modules/combine/public', async () => {
    const vue = await import('vue');
    return { CombinePdfPage: vue.defineComponent({ render: () => vue.h('div', 'Combine') }) };
});

afterAll(() => vi.unstubAllGlobals());

describe('Start tab Settings presentation', () => {
    it('restores each tab’s scroll and shortcuts after leaving Settings and unmounts every hidden Settings page', async () => {
        vi.stubGlobal('useState', (_key: string, initial: () => unknown) => ref(initial()));
        vi.stubGlobal('useCookie', () => ref(null));
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        const host = document.createElement('div');
        document.body.append(host);
        const tabs = reactive<IStartPresentation[]>([{ section: 'recent' }, { section: 'recent' }]);
        const visibleTab = ref(0);
        const app = createApp({
            render: () =>
                tabs.map((tab, index) =>
                    h(PdfEmptyState, {
                        key: index,
                        recentFiles: [],
                        canCombineFiles: true,
                        isVisible: visibleTab.value === index,
                        startSection: tab.section,
                        settingsPresentation: tab.settings,
                        'onUpdate:startSection': (section: TStartSection) => {
                            tab.section = section;
                        },
                        onSaveSettingsPresentation: (presentation: ISettingsPresentation) => {
                            tab.settings = presentation;
                        },
                    }),
                ),
        });
        const passthrough = defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('div', slots.default?.()),
        });
        for (const name of [
            'AppTooltip',
            'NuxtLink',
            'AppBadge',
            'AppCheckbox',
            'AppFormField',
            'AppIcon',
            'AppInput',
            'AppSearchInput',
            'AppKbd',
            'AppModal',
            'AppRadioGroup',
            'AppSelect',
            'AppSwitch',
        ]) {
            app.component(name, passthrough);
        }
        app.component('AppButton', defineComponent({ props: { label: String }, setup: (props) => () => h('button', props.label) }));
        app.component(
            'AppCollapsible',
            defineComponent({
                props: { open: Boolean },
                emits: ['update:open'],
                setup:
                    (props, { emit, slots }) =>
                    () =>
                        h('div', [
                            h('div', { onClick: () => emit('update:open', !props.open) }, slots.default?.({ open: props.open })),
                            props.open ? slots.content?.() : null,
                        ]),
            }),
        );
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });

        function clickRail(label: string) {
            const pane = host.children[visibleTab.value]!;
            const button = [...pane.querySelectorAll<HTMLButtonElement>('.rail-item')].find((item) => item.textContent === label);
            expect(button).toBeDefined();
            button!.click();
        }

        function shortcuts() {
            return host.querySelector<HTMLButtonElement>('.settings-section-title.is-toggle')!;
        }

        function settingsScroll() {
            return host.querySelector<HTMLElement>('.start-tool-page .tool-page-body')!;
        }

        expect(host.querySelector<HTMLButtonElement>('.recent-clear')?.disabled).toBe(true);
        clickRail('toolbar.settings');
        await nextTick();
        await vi.dynamicImportSettled();
        expect(shortcuts()).not.toBeNull();
        shortcuts().click();
        await nextTick();
        expect(shortcuts().getAttribute('aria-expanded')).toBe('true');
        const firstSettingsScroll = settingsScroll();
        firstSettingsScroll.scrollTop = 160;
        firstSettingsScroll.dispatchEvent(new Event('scroll'));
        clickRail('emptyState.recentFiles');
        await nextTick();
        expect(firstSettingsScroll.isConnected).toBe(false);
        expect(host.querySelectorAll('.settings-page-content')).toHaveLength(0);

        visibleTab.value = 1;
        await nextTick();
        clickRail('toolbar.settings');
        await vi.waitFor(() => expect(shortcuts().getAttribute('aria-expanded')).toBe('false'));
        settingsScroll().scrollTop = 35;
        const secondSettingsScroll = settingsScroll();
        secondSettingsScroll.dispatchEvent(new Event('scroll'));
        clickRail('dialogs.combineFiles');
        await nextTick();
        expect(secondSettingsScroll.isConnected).toBe(false);
        expect(host.querySelectorAll('.settings-page-content')).toHaveLength(0);
        clickRail('toolbar.settings');
        await vi.waitFor(() => expect(settingsScroll().scrollTop).toBe(35));
        expect(shortcuts().getAttribute('aria-expanded')).toBe('false');

        // The outgoing tab can lose its scroll offset before it emits a scroll event.
        settingsScroll().scrollTop = 0;
        visibleTab.value = 0;
        await nextTick();
        expect(host.querySelectorAll('.settings-page-content')).toHaveLength(0);
        clickRail('toolbar.settings');
        await vi.waitFor(() => expect(settingsScroll().scrollTop).toBe(160));
        expect(shortcuts().getAttribute('aria-expanded')).toBe('true');
        expect(host.querySelectorAll('.settings-page-content')).toHaveLength(1);

        visibleTab.value = 1;
        await vi.waitFor(() => expect(settingsScroll().scrollTop).toBe(35));
        expect(shortcuts().getAttribute('aria-expanded')).toBe('false');
        expect(host.querySelectorAll('.settings-page-content')).toHaveLength(1);
    });

    it('preserves scroll and disclosure state when a Settings tab moves to an earlier pane before the old pane unmounts', async () => {
        vi.stubGlobal('useState', (_key: string, initial: () => unknown) => ref(initial()));
        vi.stubGlobal('useCookie', () => ref(null));
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        const host = document.createElement('div');
        document.body.append(host);
        const tabState = reactive<IStartPresentation>({ section: 'settings' });
        // Two panes rendered in order: moving from pane 1 (right) to pane 0 (left)
        // mounts the left pane's SettingsPage before the right pane's unmounts.
        const activePaneIndex = ref<0 | 1>(1);
        const app = createApp({
            render: () =>
                [0, 1].map((paneIndex) =>
                    h(
                        'div',
                        { key: paneIndex, 'data-pane': String(paneIndex) },
                        activePaneIndex.value === paneIndex
                            ? [
                                  h(PdfEmptyState, {
                                      recentFiles: [],
                                      canCombineFiles: true,
                                      isVisible: true,
                                      startSection: tabState.section,
                                      settingsPresentation: tabState.settings,
                                      'onUpdate:startSection': (section: TStartSection) => {
                                          tabState.section = section;
                                      },
                                      onSaveSettingsPresentation: (presentation: ISettingsPresentation) => {
                                          tabState.settings = presentation;
                                      },
                                  }),
                              ]
                            : [],
                    ),
                ),
        });
        const passthrough = defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('div', slots.default?.()),
        });
        for (const name of [
            'AppTooltip',
            'NuxtLink',
            'AppBadge',
            'AppCheckbox',
            'AppFormField',
            'AppIcon',
            'AppInput',
            'AppSearchInput',
            'AppKbd',
            'AppModal',
            'AppRadioGroup',
            'AppSelect',
            'AppSwitch',
        ]) {
            app.component(name, passthrough);
        }
        app.component('AppButton', defineComponent({ props: { label: String }, setup: (props) => () => h('button', props.label) }));
        app.component(
            'AppCollapsible',
            defineComponent({
                props: { open: Boolean },
                emits: ['update:open'],
                setup:
                    (props, { emit, slots }) =>
                    () =>
                        h('div', [
                            h('div', { onClick: () => emit('update:open', !props.open) }, slots.default?.({ open: props.open })),
                            props.open ? slots.content?.() : null,
                        ]),
            }),
        );
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });

        await nextTick();
        await vi.dynamicImportSettled();
        const rightPane = host.querySelector('[data-pane="1"]')!;
        const rightShortcuts = rightPane.querySelector<HTMLButtonElement>('.settings-section-title.is-toggle')!;
        rightShortcuts.click();
        await nextTick();
        expect(rightShortcuts.getAttribute('aria-expanded')).toBe('true');

        const rightScroll = rightPane.querySelector<HTMLElement>('.start-tool-page .tool-page-body')!;
        rightScroll.scrollTop = 140;
        rightScroll.dispatchEvent(new Event('scroll'));

        // Move to earlier pane (index 0): mounts before index 1 unmounts.
        activePaneIndex.value = 0;
        await nextTick();
        const leftPane = host.querySelector('[data-pane="0"]')!;
        await vi.waitFor(() => {
            const leftScroll = leftPane.querySelector<HTMLElement>('.start-tool-page .tool-page-body');
            expect(leftScroll?.scrollTop).toBe(140);
        });
        const leftShortcuts = leftPane.querySelector<HTMLButtonElement>('.settings-section-title.is-toggle')!;
        expect(leftShortcuts.getAttribute('aria-expanded')).toBe('true');
    });

    it('unmounts Settings while keeping Combine mounted when Start becomes hidden', async () => {
        vi.stubGlobal('useState', (_key: string, initial: () => unknown) => ref(initial()));
        vi.stubGlobal('useCookie', () => ref(null));
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        const host = document.createElement('div');
        document.body.append(host);
        const isVisible = ref(true);
        const section = ref<TStartSection>('settings');
        const app = createApp({
            render: () =>
                h(PdfEmptyState, {
                    recentFiles: [],
                    canCombineFiles: true,
                    isVisible: isVisible.value,
                    startSection: section.value,
                    'onUpdate:startSection': (next: TStartSection) => {
                        section.value = next;
                    },
                }),
        });
        const passthrough = defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('div', slots.default?.()),
        });
        for (const name of [
            'AppTooltip',
            'NuxtLink',
            'AppBadge',
            'AppCheckbox',
            'AppFormField',
            'AppIcon',
            'AppInput',
            'AppSearchInput',
            'AppKbd',
            'AppModal',
            'AppRadioGroup',
            'AppSelect',
            'AppSwitch',
        ]) {
            app.component(name, passthrough);
        }
        app.component('AppButton', defineComponent({ props: { label: String }, setup: (props) => () => h('button', props.label) }));
        app.component(
            'AppCollapsible',
            defineComponent({
                props: { open: Boolean },
                setup:
                    (props, { slots }) =>
                    () =>
                        h('div', [slots.default?.({ open: props.open }), props.open ? slots.content?.() : null]),
            }),
        );
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });

        await nextTick();
        await vi.dynamicImportSettled();
        expect(host.querySelector('.settings-page-content')).not.toBeNull();

        isVisible.value = false;
        await nextTick();
        expect(host.querySelector('.settings-page-content')).toBeNull();

        section.value = 'combine';
        await nextTick();
        await vi.dynamicImportSettled();
        expect(host.textContent).toContain('Combine');
    });
});
