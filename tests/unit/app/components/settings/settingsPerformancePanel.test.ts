// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import type { TPerformanceMode } from '@contracts/hostResourceProfile';
import SettingsPerformancePanel from '@app/components/settings/SettingsPerformancePanel.vue';

const appliedProfile = vi.hoisted(() => ({ performanceMode: 'auto' as TPerformanceMode }));
vi.mock('@app/utils/performanceProfile', () => ({ getPerformanceProfile: () => appliedProfile }));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const FormFieldStub = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('div', slots.default?.()),
});
const SelectMenuStub = defineComponent({
    inheritAttrs: false,
    props: {
        items: {
            type: Array,
            default: () => [],
        },
        modelValue: {
            type: String,
            default: '',
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h(
                'select',
                {
                    ...attrs,
                    'data-ui-select': '',
                    value: props.modelValue,
                    onChange: (event: Event) => emit('update:modelValue', (event.target as HTMLSelectElement).value),
                },
                (
                    props.items as Array<{
                        label: string;
                        value: string;
                    }>
                ).map((item) => h('option', { value: item.value }, item.label)),
            ),
});

const IconStub = defineComponent({
    props: {
        name: {
            type: String,
            default: '',
        },
    },
    setup: (props) => () => h('span', { 'data-ui-icon': props.name }),
});

const activeUnmounts = new Set<() => void>();

const RESTART_NOTICE_SELECTOR = '.settings-performance-restart-notice';

function mount(performanceMode: TPerformanceMode) {
    const host = document.createElement('div');
    document.body.append(host);
    const performanceModeRef = ref(performanceMode);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(SettingsPerformancePanel, {
                    settings: {
                        ...DEFAULT_SETTINGS,
                        performanceMode: performanceModeRef.value,
                    },
                }),
        }),
    );
    app.component('AppFormField', FormFieldStub);
    app.component('AppSelect', SelectMenuStub);
    app.component('AppIcon', IconStub);
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    const setPersistedMode = async (mode: TPerformanceMode) => {
        performanceModeRef.value = mode;
        await nextTick();
    };
    return {
        host,
        setPersistedMode,
        unmount,
    };
}

beforeEach(() => {
    appliedProfile.performanceMode = 'auto';
});

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    vi.unstubAllGlobals();
});

describe('SettingsPerformancePanel', () => {
    it('shows the restart notice once the persisted mode differs from the applied one', async () => {
        const { host, setPersistedMode } = mount('auto');
        await setPersistedMode('low');
        expect(host.querySelector(RESTART_NOTICE_SELECTOR)?.textContent).toContain('settings.performanceRestartNotice');
    });

    it('retains the notice after a panel remount and clears it only when reverted to the startup choice', async () => {
        const first = mount('auto');
        await first.setPersistedMode('low');
        first.unmount();
        const second = mount('low');
        expect(second.host.querySelector(RESTART_NOTICE_SELECTOR)?.textContent).toContain('settings.performanceRestartNotice');
        await second.setPersistedMode('auto');
        expect(second.host.querySelector(RESTART_NOTICE_SELECTOR)).toBeNull();
        second.unmount();
        appliedProfile.performanceMode = 'low';
        const restarted = mount('low');
        expect(restarted.host.querySelector(RESTART_NOTICE_SELECTOR)).toBeNull();
        await restarted.setPersistedMode('auto');
        expect(restarted.host.querySelector(RESTART_NOTICE_SELECTOR)).not.toBeNull();
    });

    it('fills a persistent status slot instead of mounting a new row below the selector', async () => {
        const { host, setPersistedMode } = mount('auto');
        const slot = host.querySelector('.settings-performance-status');
        expect(slot?.getAttribute('role')).toBe('status');
        expect(slot?.previousElementSibling?.querySelector('[data-ui-select]')).not.toBeNull();
        expect(slot?.nextElementSibling).toBeNull();
        expect(slot?.textContent?.trim()).toBe('');
        await setPersistedMode('low');
        expect(host.querySelector('.settings-performance-status')).toBe(slot);
        expect(slot?.querySelector(RESTART_NOTICE_SELECTOR)?.textContent).toContain('settings.performanceRestartNotice');
        const source = readFileSync('app/components/settings/SettingsPerformancePanel.vue', 'utf8');
        expect(source).toMatch(/\.settings-performance-status \{\n\s+min-block-size: calc\(var\(--app-line-height-text\) \* 1em\);/u);
    });
});
