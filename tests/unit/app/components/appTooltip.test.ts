// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import AppTooltip from '@app/components/AppTooltip.vue';

describe('AppTooltip', () => {
    let cleanup: (() => void) | null = null;

    afterEach(() => {
        cleanup?.();
        cleanup = null;
        vi.restoreAllMocks();
    });

    function mountTooltip(
        options: {
            usefulness?: 'auto' | 'always' | 'overflow' | 'no-text';
            label?: string;
        } = {},
    ) {
        const usefulness = ref<'auto' | 'always' | 'overflow' | 'no-text'>(options.usefulness ?? 'auto');
        const observedDisabled: boolean[] = [];
        let latestDisabled = false;

        const UTooltipStub = defineComponent({
            name: 'UTooltip',
            props: {
                disabled: {
                    type: Boolean,
                    default: false,
                },
            },
            setup(props, { slots }) {
                return () => {
                    latestDisabled = props.disabled;
                    observedDisabled.push(props.disabled);
                    return h('div', { class: 'utooltip-stub', 'data-disabled': String(props.disabled) }, slots.default?.());
                };
            },
        });

        const Host = defineComponent({
            setup() {
                return () =>
                    h(
                        AppTooltip,
                        { text: 'Tooltip text', usefulness: usefulness.value },
                        {
                            default: () => h('button', { class: 'trigger-btn' }, options.label ?? 'Visible Label'),
                        },
                    );
            },
        });

        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(Host);
        app.component('UTooltip', UTooltipStub);
        app.mount(host);

        cleanup = () => {
            app.unmount();
            host.remove();
        };

        const triggerWrapper = host.querySelector<HTMLElement>('.app-tooltip-trigger')!;
        const button = host.querySelector<HTMLButtonElement>('.trigger-btn')!;

        return {
            usefulness,
            triggerWrapper,
            button,
            getLatestDisabled: () => latestDisabled,
            observedDisabled,
        };
    }

    it('defers DOM text and overflow measurement until pointerenter or focusin', async () => {
        const innerTextReads = vi.fn();
        const scrollWidthReads = vi.fn();

        const originalInnerText = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'innerText');
        const originalScrollWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollWidth');
        Object.defineProperty(HTMLElement.prototype, 'innerText', {
            configurable: true,
            get() {
                innerTextReads();
                return this.textContent ?? '';
            },
        });
        Object.defineProperty(HTMLElement.prototype, 'scrollWidth', {
            configurable: true,
            get() {
                scrollWidthReads();
                return 80;
            },
        });

        try {
            const { usefulness, triggerWrapper, getLatestDisabled } = mountTooltip({
                usefulness: 'auto',
                label: 'Visible Label',
            });

            // Mount performs zero layout or innerText reads.
            expect(innerTextReads).not.toHaveBeenCalled();
            expect(scrollWidthReads).not.toHaveBeenCalled();
            expect(getLatestDisabled()).toBe(false);

            // Changing usefulness resets measurement lazily without forcing layout.
            usefulness.value = 'overflow';
            await nextTick();
            expect(innerTextReads).not.toHaveBeenCalled();
            expect(scrollWidthReads).not.toHaveBeenCalled();
            expect(getLatestDisabled()).toBe(true);

            // Hover triggers measurement.
            usefulness.value = 'auto';
            await nextTick();
            Object.defineProperty(triggerWrapper.firstElementChild!, 'clientWidth', { configurable: true, get: () => 80 });
            Object.defineProperty(triggerWrapper.firstElementChild!, 'scrollHeight', { configurable: true, get: () => 20 });
            Object.defineProperty(triggerWrapper.firstElementChild!, 'clientHeight', { configurable: true, get: () => 20 });

            triggerWrapper.dispatchEvent(new Event('pointerenter'));
            await nextTick();
            expect(innerTextReads).toHaveBeenCalled();
            expect(scrollWidthReads).toHaveBeenCalled();
            expect(getLatestDisabled()).toBe(true);

            // Focusin re-measures when content overflows.
            Object.defineProperty(triggerWrapper.firstElementChild!, 'clientWidth', { configurable: true, get: () => 40 });
            triggerWrapper.dispatchEvent(new Event('focusin'));
            await nextTick();
            expect(getLatestDisabled()).toBe(false);
        } finally {
            if (originalInnerText) {
                Object.defineProperty(HTMLElement.prototype, 'innerText', originalInnerText);
            }
            if (originalScrollWidth) {
                Object.defineProperty(HTMLElement.prototype, 'scrollWidth', originalScrollWidth);
            }
        }
    });

    it('never measures DOM layout when usefulness is always', async () => {
        const scrollWidthReads = vi.fn();
        const originalScrollWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollWidth');
        Object.defineProperty(HTMLElement.prototype, 'scrollWidth', {
            configurable: true,
            get() {
                scrollWidthReads();
                return 80;
            },
        });

        try {
            const { triggerWrapper, getLatestDisabled } = mountTooltip({ usefulness: 'always' });
            triggerWrapper.dispatchEvent(new Event('pointerenter'));
            await nextTick();
            expect(scrollWidthReads).not.toHaveBeenCalled();
            expect(getLatestDisabled()).toBe(false);
        } finally {
            if (originalScrollWidth) {
                Object.defineProperty(HTMLElement.prototype, 'scrollWidth', originalScrollWidth);
            }
        }
    });
});
