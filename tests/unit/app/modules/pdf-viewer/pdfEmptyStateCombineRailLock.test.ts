// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { TStartSection } from '@app/types/startSection';
import PdfEmptyState from '@app/modules/pdf-viewer/components/PdfEmptyState.vue';

const combinePage = vi.hoisted(() => ({
    reportRunning: null as ((running: boolean) => void) | null,
    unmounts: 0,
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

// The Combine page reports whether its run is under way; the stub lets the test
// report it.
vi.mock('@app/modules/combine/public', async () => {
    const vue = await import('vue');
    return {
        CombinePdfPage: vue.defineComponent({
            emits: ['running-change'],
            setup(_, { emit }) {
                combinePage.reportRunning = (running) => emit('running-change', running);
                // As the real page does: an unmount cancels the run and reports it.
                vue.onBeforeUnmount(() => {
                    combinePage.unmounts += 1;
                    emit('running-change', false);
                });
                return () => vue.h('div', { 'data-testid': 'combine-page' });
            },
        }),
    };
});

vi.mock('@app/components/settings/SettingsPage.vue', async () => {
    const vue = await import('vue');
    return { default: vue.defineComponent({ setup: () => () => vue.h('div', { 'data-testid': 'settings-page' }) }) };
});

const mounted: Array<() => void> = [];

afterEach(() => {
    for (const unmount of mounted.splice(0)) {
        unmount();
    }
    combinePage.reportRunning = null;
    combinePage.unmounts = 0;
});

async function flush() {
    for (let index = 0; index < 6; index += 1) {
        await Promise.resolve();
        await nextTick();
    }
}

async function mountStart(initialSection: TStartSection) {
    const host = document.createElement('div');
    document.body.append(host);
    const section = ref<TStartSection>(initialSection);
    const busyReports: boolean[] = [];
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfEmptyState, {
                    recentFiles: [],
                    canCombineFiles: true,
                    startSection: section.value,
                    'onUpdate:startSection': (next: TStartSection) => {
                        section.value = next;
                    },
                    'onUpdate:busy': (busy: boolean) => {
                        busyReports.push(busy);
                    },
                }),
        }),
    );
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.component('AppButton', defineComponent({ props: { label: String }, setup: (props) => () => h('button', props.label) }));
    app.component('AppInput', defineComponent({ setup: () => () => h('input') }));
    app.component('AppModal', defineComponent({ setup: () => () => null }));
    app.component(
        'AppTooltip',
        defineComponent({
            props: { text: String, disabled: Boolean, usefulness: String },
            setup:
                (props, { slots }) =>
                () =>
                    h(
                        'span',
                        {
                            'data-tooltip': props.disabled ? undefined : props.text,
                            'data-tooltip-usefulness': props.usefulness,
                        },
                        slots.default?.(),
                    ),
        }),
    );
    app.mount(host);
    mounted.push(() => {
        app.unmount();
        host.remove();
    });
    await vi.waitFor(() => {
        expect(host.querySelector('[data-testid="combine-page"]')).not.toBeNull();
    });

    const railItem = (label: string) =>
        Array.from(host.querySelectorAll<HTMLButtonElement>('.rail-item')).find((button) => button.textContent?.includes(label))!;
    return { busyReports, host, section, railItem };
}

describe('PdfEmptyState rail while a combine runs', () => {
    it('reports the run ending when its tab closes mid-combine', async () => {
        const start = await mountStart('combine');
        combinePage.reportRunning!(true);
        await flush();

        mounted.pop()!();

        expect(start.busyReports).toEqual([true, false]);
    });

    it('keeps Combine on screen and tells why Recent and Settings wait until the run ends', async () => {
        const start = await mountStart('combine');
        combinePage.reportRunning!(true);
        await flush();

        for (const label of ['emptyState.recentFiles', 'toolbar.settings']) {
            const item = start.railItem(label);
            expect(item.getAttribute('aria-disabled')).toBe('true');
            expect(item.parentElement?.getAttribute('data-tooltip')).toBe('combinePdf.leaveWhileRunning');
            item.click();
            await flush();
            expect(start.section.value).toBe('combine');
        }
        expect(combinePage.unmounts).toBe(0);
        expect(start.host.querySelector('[data-testid="combine-page"]')).not.toBeNull();
        // The shell keeps this tab mounted while it is busy.
        expect(start.busyReports).toEqual([true]);
    });

    it('enables Recent and Settings again once the run ends', async () => {
        const start = await mountStart('combine');
        combinePage.reportRunning!(true);
        await flush();

        combinePage.reportRunning!(false);
        await flush();

        const settings = start.railItem('toolbar.settings');
        expect(settings.hasAttribute('aria-disabled')).toBe(false);
        expect(settings.parentElement?.getAttribute('data-tooltip')).toBe('toolbar.settings');
        expect(settings.parentElement?.getAttribute('data-tooltip-usefulness')).toBe('overflow');
        settings.click();
        await flush();
        expect(start.section.value).toBe('settings');
        expect(combinePage.unmounts).toBe(1);
        expect(start.busyReports).toEqual([true, false]);
    });

    it('leaves the rail enabled when no combine runs', async () => {
        const start = await mountStart('combine');

        start.railItem('emptyState.recentFiles').click();
        await flush();

        expect(start.section.value).toBe('recent');
        expect(start.host.querySelector('[data-testid="combine-page"]')).toBeNull();
    });
});
