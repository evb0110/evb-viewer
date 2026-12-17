// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import SettingsGeneralPanel from '@app/components/settings/SettingsGeneralPanel.vue';
import SettingsViewerDefaultsPanel from '@app/components/settings/SettingsViewerDefaultsPanel.vue';
import AppInput from '@app/components/ui/AppInput.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string, params?: Record<string, string>) => (params?.color ? `${key}:${params.color}` : key) }),
}));
vi.stubGlobal('useTypedI18n', () => ({
    t: (key: string, params?: Record<string, string>) => (params?.color ? `${key}:${params.color}` : key),
}));

const FormFieldStub = defineComponent({
    props: { label: String, help: String, ui: Object },
    setup:
        (props, { slots }) =>
        () =>
            h('div', { class: 'form-field' }, [
                props.label ? h('label', props.label) : null,
                slots.default?.(),
                props.help ? h('p', { class: 'form-help' }, props.help) : null,
            ]),
});

const SelectMenuStub = defineComponent({
    inheritAttrs: false,
    setup: () => () => h('button', { type: 'button', 'aria-haspopup': 'listbox' }),
});

const InputStub = defineComponent({
    inheritAttrs: false,
    props: { modelValue: String },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs }) =>
        () =>
            h('input', { ...attrs, value: props.modelValue }),
});

const RadioGroupStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { attrs }) =>
        () =>
            h('div', { ...attrs, role: 'radiogroup' }),
});

const SwitchStub = defineComponent({
    inheritAttrs: false,
    props: {
        id: String,
        modelValue: Boolean,
        label: String,
        size: String,
        ui: Object,
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h('label', { 'data-ui-switch-wrapper': '' }, [
                h('button', {
                    ...attrs,
                    id: props.id,
                    type: 'button',
                    role: 'switch',
                    'aria-checked': String(props.modelValue),
                    'data-size': props.size,
                    onClick: () => emit('update:modelValue', !props.modelValue),
                }),
                h('span', props.label),
            ]),
});

const CheckboxStub = defineComponent({
    inheritAttrs: false,
    setup: () => () => h('input', { type: 'checkbox', 'data-unexpected-checkbox': '' }),
});

const SWATCHES = ['#ffd43b', '#ff6b6b', '#51cf66', '#339af0'] as const;

const unmounts: Array<() => void> = [];
afterEach(() => {
    unmounts.splice(0).forEach((unmount) => unmount());
});

function mountViewerDefaults(initialColor: string, dir?: 'ltr' | 'rtl') {
    const host = document.createElement('div');
    if (dir) {
        host.dir = dir;
    }
    document.body.append(host);
    const settings = reactive({
        ...DEFAULT_SETTINGS,
        defaultAnnotationColor: initialColor,
    });
    const emitted: string[] = [];
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(SettingsViewerDefaultsPanel, {
                    settings,
                    zoomPresetItems: [],
                    viewModeItems: [],
                    scrollModeItems: [],
                    tabMemoryPolicyItems: [],
                    annotationColorSwatches: SWATCHES,
                    'onUpdate:annotationColor': (value: string) => {
                        emitted.push(value);
                        settings.defaultAnnotationColor = value;
                    },
                }),
        }),
    );
    app.component('AppFormField', FormFieldStub);
    app.component('AppSelect', SelectMenuStub);
    app.component('AppSwitch', SwitchStub);
    app.mount(host);
    unmounts.push(() => {
        app.unmount();
        host.remove();
    });
    return {
        host,
        emitted,
        settings,
    };
}

function getSwatchButtons(host: HTMLElement) {
    return [...host.querySelectorAll<HTMLButtonElement>('.settings-swatch-track [role="radio"]')];
}

async function pressKey(target: HTMLElement, key: string, init: KeyboardEventInit = {}) {
    target.focus();
    const event = new KeyboardEvent('keydown', {
        key,
        bubbles: true,
        cancelable: true,
        ...init,
    });
    target.dispatchEvent(event);
    await nextTick();
    return event;
}

describe('SettingsViewerDefaultsPanel default annotation color radiogroup', () => {
    it('exposes one tab stop, preserves swatch hooks/labels, and falls back to the first swatch when unmatched', () => {
        const { host } = mountViewerDefaults('#ff6b6b');
        const group = host.querySelector<HTMLElement>('.settings-swatch-track[role="radiogroup"]');
        expect(group?.getAttribute('aria-label')).toBe('settings.defaultAnnotationColor');

        const radios = getSwatchButtons(host);
        expect(radios).toHaveLength(SWATCHES.length);
        expect(radios.map((btn) => btn.tabIndex)).toEqual([-1, 0, -1, -1]);
        expect(radios.map((btn) => btn.getAttribute('aria-checked'))).toEqual(['false', 'true', 'false', 'false']);
        expect(radios.map((btn) => btn.classList.contains('is-active'))).toEqual([false, true, false, false]);
        expect(radios[1]?.getAttribute('aria-label')).toBe('settings.annotationColorLabel:#ff6b6b');
        expect(radios[1]?.style.getPropertyValue('--swatch-color')).toBe('#ff6b6b');

        const fallback = mountViewerDefaults('#000000');
        const fallbackRadios = getSwatchButtons(fallback.host);
        expect(fallbackRadios.map((btn) => btn.tabIndex)).toEqual([0, -1, -1, -1]);
        expect(fallbackRadios.every((btn) => btn.getAttribute('aria-checked') === 'false')).toBe(true);
    });

    it('supports LTR arrow wrapping, Home/End navigation, and moves focus with selection', async () => {
        const { host, emitted } = mountViewerDefaults('#ffd43b', 'ltr');
        const radios = getSwatchButtons(host);

        const rightEvent = await pressKey(radios[0]!, 'ArrowRight');
        expect(rightEvent.defaultPrevented).toBe(true);
        expect(emitted).toEqual(['#ff6b6b']);
        expect(document.activeElement).toBe(radios[1]);
        expect(radios.map((btn) => btn.tabIndex)).toEqual([-1, 0, -1, -1]);

        await pressKey(radios[1]!, 'ArrowDown');
        expect(emitted.at(-1)).toBe('#51cf66');
        expect(document.activeElement).toBe(radios[2]);

        await pressKey(radios[2]!, 'End');
        expect(emitted.at(-1)).toBe('#339af0');
        expect(document.activeElement).toBe(radios[3]);

        await pressKey(radios[3]!, 'ArrowRight');
        expect(emitted.at(-1)).toBe('#ffd43b');
        expect(document.activeElement).toBe(radios[0]);

        await pressKey(radios[0]!, 'ArrowLeft');
        expect(emitted.at(-1)).toBe('#339af0');
        expect(document.activeElement).toBe(radios[3]);

        await pressKey(radios[3]!, 'Home');
        expect(emitted.at(-1)).toBe('#ffd43b');
        expect(document.activeElement).toBe(radios[0]);

        const ignoredEvent = await pressKey(radios[0]!, 'ArrowRight', { metaKey: true });
        expect(ignoredEvent.defaultPrevented).toBe(false);
        expect(emitted.at(-1)).toBe('#ffd43b');
    });

    it('reverses horizontal arrow direction in RTL while keeping vertical and Home/End consistent', async () => {
        const { host, emitted } = mountViewerDefaults('#ff6b6b', 'rtl');
        const radios = getSwatchButtons(host);

        await pressKey(radios[1]!, 'ArrowLeft');
        expect(emitted.at(-1)).toBe('#51cf66');
        expect(document.activeElement).toBe(radios[2]);

        await pressKey(radios[2]!, 'ArrowRight');
        expect(emitted.at(-1)).toBe('#ff6b6b');
        expect(document.activeElement).toBe(radios[1]);

        await pressKey(radios[1]!, 'ArrowUp');
        expect(emitted.at(-1)).toBe('#ffd43b');
        expect(document.activeElement).toBe(radios[0]);
    });

    it('keeps swatch color, checked state, and focus ring distinct in forced-colors mode', () => {
        const source = readFileSync('app/components/settings/SettingsViewerDefaultsPanel.vue', 'utf8');
        expect(source).toContain('@media (forced-colors: active)');
        expect(source).toContain('forced-color-adjust: none;');
        expect(source).toContain('.settings-swatch.is-active {');
        expect(source).toContain('.settings-swatch.is-active:focus-visible {');
    });
});

describe('SettingsGeneralPanel author field', () => {
    it('names and describes the author input that keeps its own id with the visible label and help', async () => {
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(SettingsGeneralPanel, {
                        settings: reactive({ ...DEFAULT_SETTINGS }),
                        localeItems: [{ value: 'en', label: 'English', icon: 'i-circle-flags-gb' }],
                        selectedFlagIcon: 'i-circle-flags-gb',
                    }),
            }),
        );
        app.component('AppInput', AppInput);
        app.component('AppIcon', defineComponent({ setup: () => () => null }));
        app.component('AppRadioGroup', RadioGroupStub);
        app.component('AppSelect', SelectMenuStub);
        app.component('AppSwitch', SwitchStub);
        app.component('AppCheckbox', CheckboxStub);
        app.mount(host);
        unmounts.push(() => {
            app.unmount();
            host.remove();
        });

        await nextTick();

        const label = Array.from(host.querySelectorAll('label')).find((element) => element.textContent === 'settings.author');
        const input = host.querySelector<HTMLInputElement>('#settings-author');
        expect(input?.tagName).toBe('INPUT');
        expect(label?.htmlFor).toBe('settings-author');
        expect(host.querySelector(`#${input?.getAttribute('aria-describedby')}`)?.textContent?.trim()).toBe('settings.authorDescription');
    });
});

describe('SettingsGeneralPanel suppress unencrypted save notice switch', () => {
    it('renders as a sm switch with the retained id, label, help text, and update handler', async () => {
        const host = document.createElement('div');
        document.body.append(host);
        const settings = reactive({
            ...DEFAULT_SETTINGS,
            suppressUnencryptedSaveNotice: false,
        });
        const updates: boolean[] = [];
        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(SettingsGeneralPanel, {
                        settings,
                        localeItems: [{ value: 'en', label: 'English', icon: 'i-circle-flags-gb' }],
                        selectedFlagIcon: 'i-circle-flags-gb',
                        'onUpdate:suppressUnencryptedSaveNotice': (value: boolean) => {
                            updates.push(value);
                            settings.suppressUnencryptedSaveNotice = value;
                        },
                    }),
            }),
        );
        app.component('AppFormField', FormFieldStub);
        app.component('AppInput', InputStub);
        app.component('AppRadioGroup', RadioGroupStub);
        app.component('AppSelect', SelectMenuStub);
        app.component('AppSwitch', SwitchStub);
        app.component('AppCheckbox', CheckboxStub);
        app.mount(host);
        unmounts.push(() => {
            app.unmount();
            host.remove();
        });

        expect(host.querySelector('[data-unexpected-checkbox]')).toBeNull();
        const switchButton = host.querySelector<HTMLButtonElement>('#settings-suppress-unencrypted-save-notice[role="switch"]');
        expect(switchButton).not.toBeNull();
        expect(switchButton?.dataset.size).toBe('sm');
        expect(switchButton?.getAttribute('aria-checked')).toBe('false');
        expect(switchButton?.parentElement?.textContent).toContain('settings.suppressUnencryptedSaveNotice');
        expect(switchButton?.closest('.settings-field-control-col')?.querySelector('.settings-field-hint')?.textContent).toBe(
            'settings.suppressUnencryptedSaveNoticeDescription',
        );

        switchButton!.click();
        await nextTick();
        expect(updates).toEqual([true]);
        expect(switchButton?.getAttribute('aria-checked')).toBe('true');
    });
});
