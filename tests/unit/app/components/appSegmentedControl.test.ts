// @vitest-environment happy-dom

import { afterEach, describe, expect, it } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import AppSlider from '@app/components/AppSlider.vue';

const activeUnmounts = new Set<() => void>();

interface ISegmentedMountOptions {
    dir?: 'ltr' | 'rtl';
    disabled?: boolean;
    groupAttrs?: Record<string, string>;
    items?: ReadonlyArray<{
        ariaLabel?: string;
        attrs?: Record<string, string>;
        label: string;
        value: string;
    }>;
    modelValue?: string;
    nestedDir?: 'ltr' | 'rtl';
    variant?: 'group' | 'tabs';
}

const DEFAULT_ITEMS = [
    { value: '0', label: '0°', attrs: { 'data-rotation': '0' } },
    { value: '90', label: '90°', attrs: { 'data-rotation': '90' } },
    { value: '180', label: '180°', attrs: { 'data-rotation': '180' } },
    { value: '270', label: '270°', attrs: { 'data-rotation': '270' } },
] as const;

function mountSegmented(options: ISegmentedMountOptions = {}) {
    const model = ref(options.modelValue ?? '0');
    const emitted: string[] = [];
    const host = document.createElement('div');
    document.body.append(host);

    const app = createApp(
        defineComponent({
            setup: () => () => {
                const control = h(AppSegmentedControl, {
                    ...(options.groupAttrs ?? {}),
                    disabled: options.disabled ?? false,
                    groupLabel: 'Rotation',
                    items: options.items ?? DEFAULT_ITEMS,
                    modelValue: model.value,
                    variant: options.variant ?? 'group',
                    'onUpdate:modelValue': (value: string) => {
                        emitted.push(value);
                        model.value = value;
                    },
                });
                const inner = options.nestedDir ? h('div', { dir: options.nestedDir }, [control]) : control;
                return options.dir ? h('div', { dir: options.dir }, [inner]) : inner;
            },
        }),
    );
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    const group = () => host.querySelector<HTMLElement>('[role="radiogroup"]')!;
    const radios = () => Array.from(host.querySelectorAll<HTMLButtonElement>('[role="radio"]'));
    const press = (index: number, key: string, init: KeyboardEventInit = {}) => {
        const button = radios()[index]!;
        const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
        button.dispatchEvent(event);
        return event.defaultPrevented;
    };

    return {
        emitted,
        group,
        host,
        model,
        press,
        radios,
    };
}

interface ISliderMountOptions {
    attrs?: Record<string, string>;
    disabled?: boolean;
    max?: number;
    min?: number;
    modelValue?: number;
    step?: number;
}

function mountSlider(options: ISliderMountOptions = {}) {
    const model = ref(options.modelValue ?? 0);
    const disabled = ref(options.disabled);
    const emitted: number[] = [];
    let emitUpdate: ((value: number | number[] | undefined) => void) | null = null;
    const receivedProps: Array<Record<string, unknown>> = [];

    const USliderStub = defineComponent({
        props: {
            color: { type: String, default: undefined },
            disabled: { type: Boolean, default: false },
            max: { type: Number, default: 100 },
            min: { type: Number, default: 0 },
            modelValue: { type: Number, default: 0 },
            size: { type: String, default: undefined },
            step: { type: Number, default: 1 },
        },
        emits: ['update:modelValue'],
        setup(props, { emit }) {
            emitUpdate = (value) => emit('update:modelValue', value);
            return () => {
                receivedProps.push({ ...props });
                return h('div', [h('span', { role: 'slider' })]);
            };
        },
    });

    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(AppSlider, {
                    ...(options.attrs ?? {}),
                    ...(disabled.value !== undefined ? { disabled: disabled.value } : {}),
                    max: options.max ?? 5,
                    min: options.min ?? -5,
                    modelValue: model.value,
                    ...(options.step !== undefined ? { step: options.step } : {}),
                    'onUpdate:modelValue': (value: number) => {
                        emitted.push(value);
                        model.value = value;
                    },
                }),
        }),
    );
    app.component('USlider', USliderStub);
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    return {
        disabled,
        emitFromSlider: (value: number | number[] | undefined) => emitUpdate?.(value),
        emitted,
        model,
        receivedProps,
        root: () => host.querySelector<HTMLElement>('.app-slider')!,
        thumb: () => host.querySelector<HTMLElement>('[role="slider"]')!,
    };
}

afterEach(() => {
    for (const unmount of activeUnmounts) {
        unmount();
    }
});

describe('AppSegmentedControl', () => {
    it('renders radiogroup semantics, forwards item and root attributes, and updates selection on click', async () => {
        const view = mountSegmented({
            groupAttrs: { 'aria-describedby': 'hint-id' },
            items: [
                { value: 'document', label: 'Document', ariaLabel: 'Document settings', attrs: { 'data-settings-tab': 'document' } },
                { value: 'pages', label: 'Page 1', attrs: { 'data-settings-tab': 'pages' } },
            ],
            modelValue: 'document',
            variant: 'tabs',
        });

        expect(view.group().getAttribute('role')).toBe('radiogroup');
        expect(view.group().getAttribute('aria-label')).toBe('Rotation');
        expect(view.group().getAttribute('aria-describedby')).toBe('hint-id');
        expect(view.group().classList.contains('app-segmented--tabs')).toBe(true);

        const [first, second] = view.radios();
        expect(first?.getAttribute('aria-label')).toBe('Document settings');
        expect(first?.getAttribute('aria-checked')).toBe('true');
        expect(first?.getAttribute('data-settings-tab')).toBe('document');
        expect(first?.tabIndex).toBe(0);
        expect(second?.getAttribute('aria-label')).toBe('Page 1');
        expect(second?.getAttribute('aria-checked')).toBe('false');
        expect(second?.tabIndex).toBe(-1);

        second!.click();
        await nextTick();

        expect(view.emitted).toEqual(['pages']);
        expect(first?.getAttribute('aria-checked')).toBe('false');
        expect(first?.tabIndex).toBe(-1);
        expect(second?.getAttribute('aria-checked')).toBe('true');
        expect(second?.tabIndex).toBe(0);
    });

    it('keeps mixed state unselected while preserving keyboard entry on the first option', async () => {
        const view = mountSegmented({ modelValue: '' });

        expect(view.radios().every((button) => button.getAttribute('aria-checked') === 'false')).toBe(true);
        expect(view.radios().every((button) => !button.classList.contains('is-selected'))).toBe(true);
        expect(view.radios().map((button) => button.tabIndex)).toEqual([0, -1, -1, -1]);

        expect(view.press(0, 'ArrowRight')).toBe(true);
        await nextTick();

        expect(view.emitted).toEqual(['90']);
        expect(view.radios()[1]?.getAttribute('aria-checked')).toBe('true');
        expect(document.activeElement).toBe(view.radios()[1]);
    });

    it('supports roving arrow, Home, and End navigation with wrap-around in LTR and ignores modified shortcuts', async () => {
        const view = mountSegmented({ modelValue: '0' });

        expect(view.press(0, 'ArrowLeft')).toBe(true);
        await nextTick();
        expect(view.model.value).toBe('270');
        expect(document.activeElement).toBe(view.radios()[3]);

        expect(view.press(3, 'ArrowRight')).toBe(true);
        await nextTick();
        expect(view.model.value).toBe('0');
        expect(document.activeElement).toBe(view.radios()[0]);

        expect(view.press(0, 'ArrowDown')).toBe(true);
        await nextTick();
        expect(view.model.value).toBe('90');

        expect(view.press(1, 'ArrowUp')).toBe(true);
        await nextTick();
        expect(view.model.value).toBe('0');

        expect(view.press(0, 'End')).toBe(true);
        await nextTick();
        expect(view.model.value).toBe('270');
        expect(document.activeElement).toBe(view.radios()[3]);

        expect(view.press(3, 'Home')).toBe(true);
        await nextTick();
        expect(view.model.value).toBe('0');
        expect(document.activeElement).toBe(view.radios()[0]);

        expect(view.press(0, 'ArrowRight', { altKey: true })).toBe(false);
        expect(view.press(0, 'ArrowRight', { ctrlKey: true })).toBe(false);
        expect(view.press(0, 'ArrowRight', { metaKey: true })).toBe(false);
        expect(view.emitted).toEqual(['270', '0', '90', '0', '270', '0']);
    });

    it('mirrors horizontal arrow keys in RTL and respects nested LTR overrides', async () => {
        const rtlView = mountSegmented({ dir: 'rtl', modelValue: '90' });

        expect(rtlView.press(1, 'ArrowLeft')).toBe(true);
        await nextTick();
        expect(rtlView.model.value).toBe('180');
        expect(document.activeElement).toBe(rtlView.radios()[2]);

        expect(rtlView.press(2, 'ArrowRight')).toBe(true);
        await nextTick();
        expect(rtlView.model.value).toBe('90');
        expect(document.activeElement).toBe(rtlView.radios()[1]);

        const nestedLtrView = mountSegmented({ dir: 'rtl', nestedDir: 'ltr', modelValue: '90' });
        expect(nestedLtrView.press(1, 'ArrowLeft')).toBe(true);
        await nextTick();
        expect(nestedLtrView.model.value).toBe('0');
    });

    it('blocks pointer and keyboard changes when disabled via prop or native :disabled semantics', async () => {
        const direct = mountSegmented({ disabled: true, modelValue: '90' });
        expect(direct.group().getAttribute('aria-disabled')).toBe('true');
        expect(direct.group().classList.contains('is-disabled')).toBe(true);
        expect(direct.radios().every((button) => button.disabled && button.matches(':disabled'))).toBe(true);

        direct.radios()[2]!.click();
        expect(direct.press(1, 'ArrowRight')).toBe(false);
        expect(direct.press(1, 'End')).toBe(false);
        await nextTick();
        expect(direct.emitted).toEqual([]);
        expect(direct.model.value).toBe('90');

        const nativeDisabled = mountSegmented({ modelValue: '90' });
        nativeDisabled.radios()[1]!.disabled = true;
        nativeDisabled.radios()[2]!.disabled = true;
        nativeDisabled.radios()[2]!.click();
        expect(nativeDisabled.press(1, 'ArrowRight')).toBe(false);
        expect(nativeDisabled.press(0, 'ArrowRight')).toBe(false);
        await nextTick();
        expect(nativeDisabled.emitted).toEqual([]);
        expect(nativeDisabled.model.value).toBe('90');
    });
});

describe('AppSlider', () => {
    it('forwards default and explicit props, class, and accessibility attributes to USlider', () => {
        const defaults = mountSlider({ min: -5, max: 5, modelValue: 0 });
        expect(defaults.receivedProps.at(-1)).toEqual({
            color: 'neutral',
            disabled: false,
            max: 5,
            min: -5,
            modelValue: 0,
            size: 'sm',
            step: 1,
        });
        expect(defaults.root().classList.contains('app-slider')).toBe(true);

        const view = mountSlider({
            attrs: {
                'aria-describedby': 'threshold-note',
                'aria-label': 'B&W threshold',
                'aria-valuetext': '+2',
                class: 'custom-slider',
                'data-testid': 'bw-slider',
            },
            max: 5,
            min: -5,
            modelValue: 2,
            step: 0.5,
        });

        expect(view.receivedProps.at(-1)).toEqual({
            color: 'neutral',
            disabled: false,
            max: 5,
            min: -5,
            modelValue: 2,
            size: 'sm',
            step: 0.5,
        });
        expect(view.root().classList.contains('app-slider')).toBe(true);
        expect(view.root().classList.contains('custom-slider')).toBe(true);
        expect(view.root().getAttribute('aria-label')).toBe('B&W threshold');
        expect(view.root().getAttribute('aria-describedby')).toBe('threshold-note');
        expect(view.root().getAttribute('aria-valuetext')).toBe('+2');
        expect(view.root().getAttribute('data-testid')).toBe('bw-slider');
    });

    it('normalizes finite number and array updates including zero and negative values while ignoring non-finite payloads', async () => {
        const view = mountSlider({ min: -5, max: 5, modelValue: 1, step: 0.5 });

        view.emitFromSlider(0);
        view.emitFromSlider(-1);
        view.emitFromSlider(-5);
        view.emitFromSlider(2.5);
        view.emitFromSlider([4]);
        view.emitFromSlider([0]);
        view.emitFromSlider([-3.5, 2]);
        view.emitFromSlider(undefined);
        view.emitFromSlider([]);
        view.emitFromSlider(Number.NaN);
        view.emitFromSlider(Number.POSITIVE_INFINITY);
        view.emitFromSlider(Number.NEGATIVE_INFINITY);
        view.emitFromSlider([Number.NaN]);
        view.emitFromSlider([Number.POSITIVE_INFINITY]);
        await nextTick();

        expect(view.emitted).toEqual([0, -1, -5, 2.5, 4, 0, -3.5]);
        expect(view.model.value).toBe(-3.5);
        expect(view.receivedProps.at(-1)?.modelValue).toBe(-3.5);
    });

    it('forwards disabled state and suppresses emitted values while disabled', async () => {
        const view = mountSlider({ disabled: true, min: -5, max: 100, modelValue: 40 });

        expect(view.receivedProps.at(-1)?.disabled).toBe(true);

        view.emitFromSlider(50);
        view.emitFromSlider([0]);
        view.emitFromSlider(-5);
        await nextTick();

        expect(view.emitted).toEqual([]);
        expect(view.model.value).toBe(40);
        expect(view.receivedProps.at(-1)?.modelValue).toBe(40);

        view.disabled.value = false;
        await nextTick();
        expect(view.receivedProps.at(-1)?.disabled).toBe(false);

        view.emitFromSlider(0);
        await nextTick();
        expect(view.emitted).toEqual([0]);
        expect(view.model.value).toBe(0);
    });

    it('projects aria-disabled onto the slider thumb when initially disabled and across disabled toggles', async () => {
        const initiallyDisabled = mountSlider({ disabled: true, min: -5, max: 5, modelValue: 0 });
        expect(initiallyDisabled.thumb().getAttribute('aria-disabled')).toBe('true');

        initiallyDisabled.disabled.value = false;
        await nextTick();
        expect(initiallyDisabled.thumb().hasAttribute('aria-disabled')).toBe(false);

        initiallyDisabled.disabled.value = true;
        await nextTick();
        expect(initiallyDisabled.thumb().getAttribute('aria-disabled')).toBe('true');

        const initiallyEnabled = mountSlider({ min: -5, max: 5, modelValue: 0 });
        expect(initiallyEnabled.thumb().hasAttribute('aria-disabled')).toBe(false);

        initiallyEnabled.disabled.value = true;
        await nextTick();
        expect(initiallyEnabled.thumb().getAttribute('aria-disabled')).toBe('true');

        initiallyEnabled.disabled.value = false;
        await nextTick();
        expect(initiallyEnabled.thumb().hasAttribute('aria-disabled')).toBe(false);
    });
});
