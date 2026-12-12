// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick } from 'vue';
import AppSidebarShell from '@app/components/sidebar/AppSidebarShell.vue';

const TabsStub = defineComponent({
    props: {
        ui: {
            type: Object,
            required: true,
        },
    },
    setup: (props) => () => h('div', { 'data-tabs-trigger': (props.ui as { trigger: string }).trigger }),
});
const ClassOnlyStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { attrs }) =>
        () =>
            h('i', { class: attrs.class }),
});

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    vi.restoreAllMocks();
});

/**
 * Lays the shell out at `shellWidth` with a probe `probeWidth` wide. Both are
 * fractional, as they are at non-100 % UI scales.
 */
async function mountShell(shellWidth: number, probeWidth: number) {
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
        const width = this.classList.contains('app-sidebar-shell__tab-fit-probe') ? probeWidth : shellWidth;
        return DOMRect.fromRect({
            x: 0,
            y: 0,
            width,
            height: 20,
        });
    });
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(() =>
        h(AppSidebarShell, {
            modelValue: 'pages',
            tabs: ['pages', 'bookmarks', 'search'].map((value) => ({
                value,
                label: value,
                title: value,
                icon: `i-ph-${value}`,
            })),
        }),
    );
    app.component('UTabs', TabsStub);
    app.component('UIcon', ClassOnlyStub);
    app.component('AppTooltip', ClassOnlyStub);
    app.mount(host);
    await nextTick();
    await nextTick();
    activeUnmounts.add(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

function isCompact(host: HTMLElement) {
    return host.querySelector('[data-tabs-trigger]')?.getAttribute('data-tabs-trigger')?.includes('is-compact') ?? false;
}

describe('AppSidebarShell tab fit', () => {
    it('measures each probe tab with the live tab icon geometry', async () => {
        const host = await mountShell(300, 200);

        const probeTabs = host.querySelectorAll('.app-sidebar-shell__tab-fit-probe-tab');
        expect(probeTabs).toHaveLength(3);
        for (const tab of probeTabs) {
            expect(tab.querySelector('.app-sidebar-shell__tabs-icon')).not.toBeNull();
        }
    });

    it('switches to compact tabs when full labels overflow by a fraction of a pixel', async () => {
        expect(isCompact(await mountShell(200.25, 200.5))).toBe(true);
    });

    it('keeps full labels while they fit', async () => {
        expect(isCompact(await mountShell(200.5, 200.25))).toBe(false);
    });
});
