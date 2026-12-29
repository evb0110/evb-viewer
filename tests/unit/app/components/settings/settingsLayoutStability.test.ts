// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, type Component } from 'vue';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import SettingsGeneralPanel from '@app/components/settings/SettingsGeneralPanel.vue';
import SettingsUpdatesPanel from '@app/components/settings/SettingsUpdatesPanel.vue';
import SettingsViewerDefaultsPanel from '@app/components/settings/SettingsViewerDefaultsPanel.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));
vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));

// The body of one top-level rule, exactly as written in a stylesheet or SFC style block.
function cssRule(file: string, selector: string) {
    const source = readFileSync(file, 'utf8');
    const start = source.indexOf(`\n${selector} {\n`);
    expect(start, `${selector} in ${file}`).toBeGreaterThan(-1);
    return source.slice(start, source.indexOf('\n}', start + 1));
}

function expectDeclaredToken(file: string, name: string) {
    expect(readFileSync(file, 'utf8')).toMatch(new RegExp(`\\n\\s+${name}:`, 'u'));
}

const Button = defineComponent({
    inheritAttrs: false,
    props: { label: String, loading: Boolean, disabled: Boolean },
    setup:
        (props, { attrs }) =>
        () =>
            h('button', { ...attrs, type: 'button', disabled: props.disabled }, props.label),
});
const Input = defineComponent({
    inheritAttrs: false,
    props: { modelValue: String },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h('input', {
                ...attrs,
                value: props.modelValue,
                onInput: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).value),
            }),
});
// AppFormField's contract: the error container renders whenever `error` is not
// `false` and there is an error string or an `error` slot.
const FormField = defineComponent({
    props: { label: String, help: String, error: { type: [String, Boolean], default: undefined } },
    setup:
        (props, { slots }) =>
        () =>
            h('div', { class: 'form-field' }, [
                h('label', props.label),
                slots.default?.(),
                props.help ? h('p', { 'data-slot': 'help' }, props.help) : null,
                props.error !== false && ((typeof props.error === 'string' && props.error) || slots.error)
                    ? h('div', { 'data-slot': 'error' }, slots.error?.({ error: props.error }) ?? props.error)
                    : null,
            ]),
});
const Modal = defineComponent({
    props: { open: Boolean, contentClass: String },
    setup:
        (props, { slots }) =>
        () =>
            props.open
                ? h('div', { role: 'dialog', 'data-content-class': props.contentClass }, [
                      slots.body?.(),
                      slots.footer?.({ close: () => {} }),
                  ])
                : null,
});
const SelectMenu = defineComponent({
    inheritAttrs: false,
    props: { modelValue: [String, Boolean], items: Array },
    setup:
        (_props, { attrs }) =>
        () =>
            h('button', { class: attrs.class, 'aria-haspopup': 'listbox' }),
});
const RadioGroup = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: String,
        items: { type: Array, default: () => [] },
        variant: String,
        orientation: String,
        indicator: String,
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h(
                'div',
                {
                    ...attrs,
                    role: 'radiogroup',
                    'data-variant': props.variant,
                    'data-orientation': props.orientation,
                    'data-indicator': props.indicator,
                },
                (props.items as Array<{ value: string; label: string }>).map((item) =>
                    h(
                        'button',
                        {
                            type: 'button',
                            role: 'radio',
                            'aria-checked': String(props.modelValue === item.value),
                            onClick: () => emit('update:modelValue', item.value),
                        },
                        item.label,
                    ),
                ),
            ),
});
const Passthrough = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('div', slots.default?.()),
});

const unmounts: Array<() => void> = [];
afterEach(() => unmounts.splice(0).forEach((unmount) => unmount()));

function mount(component: Component, props: Record<string, unknown>) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(component, props);
    app.component('AppButton', Button);
    app.component('AppInput', Input);
    app.component('AppFormField', FormField);
    app.component('AppModal', Modal);
    app.component('AppSelect', SelectMenu);
    app.component('AppRadioGroup', RadioGroup);
    app.component('AppBadge', Passthrough);
    app.component('AppCheckbox', Passthrough);
    app.component('AppSwitch', Passthrough);
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.component('AppPopover', Passthrough);
    app.component('AppTooltip', Passthrough);
    app.mount(host);
    unmounts.push(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

function buttonByText(host: HTMLElement, text: string) {
    const found = [...host.querySelectorAll('button')].find((node) => node.textContent === text);
    if (!found) {
        throw new Error(`Missing button ${text}`);
    }
    return found;
}

describe('UI-65 Updates keeps a two-row layout in every phase', () => {
    const base: IAppUpdateStatus = { phase: 'idle', origin: 'manual', version: '2.0.0', percent: null, message: null };

    it.each<[string, Partial<IAppUpdateStatus>, boolean, string[]]>([
        ['idle', { phase: 'idle' }, false, ['settings.checkForUpdates']],
        ['checking', { phase: 'checking' }, true, ['updates.checkingAction']],
        ['no-update', { phase: 'no-update' }, false, ['settings.checkForUpdates']],
        ['available', { phase: 'available' }, false, ['updates.downloadAction', 'updates.skipAction']],
        ['downloading', { phase: 'downloading', percent: 40 }, false, []],
        ['downloaded', { phase: 'downloaded' }, false, ['updates.installAction', 'updates.skipAction']],
        ['installing', { phase: 'installing' }, false, []],
    ])('renders the status line and the action row while %s', (_phase, patch, isCheckInProgress, actions) => {
        const host = mount(SettingsUpdatesPanel, { status: { ...base, ...patch }, isCheckInProgress });
        const fieldset = host.querySelector('fieldset')!;
        const rows = [...fieldset.children].filter((node) => node.tagName !== 'LEGEND');
        expect(rows.map((node) => node.className)).toEqual(['settings-updates-status', 'settings-updates-actions']);
        expect([...rows[1]!.querySelectorAll('button')].map((node) => node.textContent)).toEqual(actions);
    });

    it('keeps Check for Updates in the same row when the result line appears', async () => {
        const host = mount(SettingsUpdatesPanel, { status: base, isCheckInProgress: false });
        const actions = host.querySelector('.settings-updates-actions');
        expect(buttonByText(host, 'settings.checkForUpdates').parentElement).toBe(actions);
        unmounts.splice(0).forEach((unmount) => unmount());
        const after = mount(SettingsUpdatesPanel, { status: { ...base, phase: 'no-update' }, isCheckInProgress: false });
        expect(after.querySelector('.settings-updates-status')?.textContent).toBe('updates.upToDateDescription');
        expect(buttonByText(after, 'settings.checkForUpdates').parentElement?.className).toBe('settings-updates-actions');
        const panel = 'app/components/settings/SettingsUpdatesPanel.vue';
        expect(cssRule(panel, '.settings-updates-status')).toContain('min-block-size: 1lh;');
        expect(cssRule(panel, '.settings-updates-actions')).toContain('min-block-size: var(--app-settings-action-row-min-height);');
        expectDeclaredToken(panel, '--app-settings-action-row-min-height');
    });
});

describe('UI-69 Viewer Defaults selects share one trigger width', () => {
    it('gives every select the shared, field-bounded trigger class', () => {
        const host = mount(SettingsViewerDefaultsPanel, {
            settings: DEFAULT_SETTINGS,
            zoomPresetItems: [],
            viewModeItems: [],
            scrollModeItems: [],
            tabMemoryPolicyItems: [],
            annotationColorSwatches: [],
        });
        const triggers = [...host.querySelectorAll('[aria-haspopup="listbox"]')];
        expect(triggers).toHaveLength(4);
        expect(triggers.every((node) => node.classList.contains('settings-select-trigger'))).toBe(true);
        const shared = 'app/assets/css/settings-panel-shared.css';
        const rule = cssRule(shared, '.settings-select-trigger');
        expect(rule).toContain('inline-size: var(--app-settings-select-inline-size);');
        expect(rule).toContain('max-inline-size: 100%;');
        expectDeclaredToken(shared, '--app-settings-select-inline-size');
    });
});

describe('Refined flat Settings layout invariants', () => {
    it.each([false, true])('unifies Theme and UI scale with Windows help %s', (showWindowsScaleHelp) => {
        const themes: string[] = [];
        const scales: string[] = [];
        const host = mount(SettingsGeneralPanel, {
            settings: DEFAULT_SETTINGS,
            localeItems: [{ value: 'en', label: 'English', icon: 'i-circle-flags-gb' }],
            selectedFlagIcon: 'i-circle-flags-gb',
            showWindowsScaleHelp,
            'onUpdate:theme': (value: string) => themes.push(value),
            'onUpdate:uiScale': (value: string) => scales.push(value),
        });

        expect([...host.querySelectorAll('[data-slot="help"]')].some((node) => node.textContent === 'settings.uiScaleDescription')).toBe(
            showWindowsScaleHelp,
        );
        const groups = [...host.querySelectorAll<HTMLElement>('[role="radiogroup"]')];
        expect(groups).toHaveLength(2);
        expect(groups.every((group) => group.dataset.variant === 'table')).toBe(true);
        expect(groups.every((group) => group.dataset.orientation === 'horizontal')).toBe(true);
        expect(groups.every((group) => group.dataset.indicator === 'hidden')).toBe(true);

        const themeRadios = [...groups[0]!.querySelectorAll<HTMLButtonElement>('[role="radio"]')];
        const scaleRadios = [...groups[1]!.querySelectorAll<HTMLButtonElement>('[role="radio"]')];
        expect(themeRadios).toHaveLength(2);
        expect(scaleRadios).toHaveLength(5);

        themeRadios[1]!.click();
        scaleRadios[4]!.click();
        expect(themes).toEqual(['dark']);
        expect(scales).toEqual(['large']);
    });

    it('keeps section titles sentence case and removes card-in-card framing from Settings', () => {
        const sharedRule = cssRule('app/assets/css/settings-panel-shared.css', '.settings-section-title');
        expect(sharedRule).toContain('text-transform: none;');
        expect(sharedRule).not.toContain('text-transform: uppercase');

        const swatchTrackRule = cssRule('app/components/settings/SettingsViewerDefaultsPanel.vue', '.settings-swatch-track');
        expect(swatchTrackRule).not.toContain('background:');
        expect(swatchTrackRule).not.toContain('border-radius:');

        const settingsContentSource = readFileSync('app/components/settings/SettingsContent.vue', 'utf8');
        expect(settingsContentSource).toContain('class="app-inspector-section settings-band"');
        expect(settingsContentSource).not.toContain('settings-card');
    });
});
