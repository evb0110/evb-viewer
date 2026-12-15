// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, type Component } from 'vue';
import type { IAssistantInstanceConfig } from '@contracts/assistant';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { createAssistantInstance, createAssistantState } from '@tests/helpers/createAgentAssistantStatus';
import SettingsAgentAddProviderModal from '@app/components/settings/SettingsAgentAddProviderModal.vue';
import SettingsAgentPanel from '@app/components/settings/SettingsAgentPanel.vue';
import SettingsGeneralPanel from '@app/components/settings/SettingsGeneralPanel.vue';
import SettingsUpdatesPanel from '@app/components/settings/SettingsUpdatesPanel.vue';
import SettingsViewerDefaultsPanel from '@app/components/settings/SettingsViewerDefaultsPanel.vue';

const agentApi = vi.hoisted(() => ({
    getAssistantInstances: vi.fn(),
    getAssistantState: vi.fn(),
    saveAssistantInstances: vi.fn(),
    onAssistantEvent: vi.fn(),
}));

vi.mock('@app/utils/getAgentCapability', () => ({ getAgentCapability: () => agentApi }));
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
// Nuxt UI's FormField contract: the error container renders whenever `error` is not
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
    props: { open: Boolean, ui: Object },
    setup:
        (props, { slots }) =>
        () =>
            props.open
                ? h('div', { role: 'dialog', 'data-content-class': (props.ui as { content?: string } | undefined)?.content }, [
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
    app.component('UButton', Button);
    app.component('UInput', Input);
    app.component('UFormField', FormField);
    app.component('UModal', Modal);
    app.component('USelectMenu', SelectMenu);
    app.component('URadioGroup', RadioGroup);
    app.component('UBadge', Passthrough);
    app.component('UCheckbox', Passthrough);
    app.component('USwitch', Passthrough);
    app.component('UIcon', defineComponent({ setup: () => () => h('span') }));
    app.component('UProgress', defineComponent({ setup: () => () => h('div', { role: 'progressbar' }) }));
    app.component('UPopover', Passthrough);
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

describe('UI-27 Add Provider modal keeps one bounding box', () => {
    it('uses a fixed, viewport-capped shell height from a declared token', () => {
        const host = mount(SettingsAgentAddProviderModal, { open: true, existingIds: new Set<string>(), disabled: false });
        const contentClass = host.querySelector('[role="dialog"]')?.getAttribute('data-content-class') ?? '';
        const modalFile = 'app/components/settings/SettingsAgentAddProviderModal.vue';
        expect(contentClass).toBe('add-provider-modal-content');
        expect(cssRule(modalFile, ':global(.add-provider-modal-content)')).toContain(
            'height: var(--app-assistant-add-provider-dialog-height);',
        );
        expectDeclaredToken(modalFile, '--app-assistant-add-provider-dialog-height');
    });

    it('keeps the Instance ID error line laid out across validation and driver toggles', async () => {
        const host = mount(SettingsAgentAddProviderModal, { open: true, existingIds: new Set(['codex']), disabled: false });
        const errorSlot = host.querySelector('.add-provider-error-slot');
        expect(errorSlot?.textContent).toBe('');
        expect(cssRule('app/components/settings/SettingsAgentAddProviderModal.vue', '.add-provider-error-slot')).toContain(
            'min-block-size: 1lh',
        );

        const idInput = host.querySelectorAll('input')[1]!;
        idInput.value = 'codex';
        idInput.dispatchEvent(new Event('input'));
        await nextTick();
        const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
        [...dialog.querySelectorAll('button')].at(-1)!.click();
        await nextTick();
        expect(host.querySelector('.add-provider-error-slot')).toBe(errorSlot);
        expect(errorSlot?.textContent).toBe('assistant.invalidInstanceId');

        host.querySelectorAll<HTMLButtonElement>('[role="radio"]')[1]!.click();
        await nextTick();
        expect(host.querySelector('.add-provider-error-slot')).toBe(errorSlot);
        expect(errorSlot?.textContent).toBe('');
    });
});

describe('UI-28 long custom model slugs wrap inside their row', () => {
    const card = 'app/components/settings/SettingsAgentInstanceCard.vue';

    it('lets the label column shrink and breaks unbroken slugs', () => {
        const info = cssRule(card, '.model-row-info');
        expect(info).toContain('min-width: 0;');
        expect(info).toContain('max-width: 100%;');
        expect(cssRule(card, '.model-row-slug')).toContain('overflow-wrap: anywhere;');
        expect(cssRule(card, '.model-row-label')).toContain('overflow-wrap: anywhere;');
        expect(cssRule(card, '.model-row-actions')).toContain('flex-shrink: 0;');
    });
});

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
        const shared = 'app/assets/css/_settings-panel-shared.scss';
        const rule = cssRule(shared, '.settings-select-trigger');
        expect(rule).toContain('inline-size: var(--app-settings-select-inline-size);');
        expect(rule).toContain('max-inline-size: 100%;');
        expectDeclaredToken(shared, '--app-settings-select-inline-size');
    });
});

describe('UI-68 Reset clears stale environment-variable validation errors', () => {
    it('clears an inline env-var error when resetting a customized built-in provider', async () => {
        const customizedCodex: IAssistantInstanceConfig = {
            id: 'codex',
            driver: 'codex',
            displayName: 'Codex',
            enabled: true,
            customized: true,
            binaryPath: '/bin/custom-codex',
            environment: [],
        };
        const resetCodex: IAssistantInstanceConfig = {
            id: 'codex',
            driver: 'codex',
            displayName: 'Codex',
            enabled: true,
            customized: false,
            environment: [],
        };
        agentApi.onAssistantEvent.mockReturnValue(() => undefined);
        agentApi.getAssistantInstances.mockResolvedValue({ ok: true, instances: [customizedCodex] });
        agentApi.getAssistantState.mockResolvedValue(createAssistantState({ instances: [createAssistantInstance({ id: 'codex' })] }));
        agentApi.saveAssistantInstances.mockResolvedValue({ ok: true, instances: [resetCodex] });

        const host = mount(SettingsAgentPanel, {
            assistantPanelEnabled: true,
            status: null,
            isBusy: false,
        });
        await vi.waitFor(() => {
            expect(buttonByText(host, 'assistant.addEnvironment')).toBeTruthy();
        });

        // Add an env var row and commit an invalid name to trigger the inline error.
        buttonByText(host, 'assistant.addEnvironment').click();
        await nextTick();
        const nameInput = host.querySelector<HTMLInputElement>('[aria-label="assistant.environmentName"]')!;
        nameInput.value = '1BAD';
        nameInput.dispatchEvent(new Event('input'));
        nameInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await nextTick();
        expect(host.querySelector('.environment-error')?.textContent).toBe('assistant.invalidEnvironmentName');

        // Reset the customized built-in provider and confirm.
        host.querySelector<HTMLButtonElement>('[aria-label="assistant.resetProvider"]')!.click();
        await nextTick();
        const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
        buttonByText(dialog, 'assistant.resetProvider').click();
        await vi.waitFor(() => {
            expect(host.querySelector('.environment-error')?.textContent).toBe('');
        });
    });

    it('revalidates and clears an inline env-var error when removing an invalid unnamed row while another empty draft row remains', async () => {
        const codex: IAssistantInstanceConfig = {
            id: 'codex',
            driver: 'codex',
            displayName: 'Codex',
            enabled: true,
            customized: false,
            environment: [],
        };
        agentApi.onAssistantEvent.mockReturnValue(() => undefined);
        agentApi.getAssistantInstances.mockResolvedValue({ ok: true, instances: [codex] });
        agentApi.getAssistantState.mockResolvedValue(createAssistantState({ instances: [createAssistantInstance({ id: 'codex' })] }));
        agentApi.saveAssistantInstances.mockClear();

        const host = mount(SettingsAgentPanel, {
            assistantPanelEnabled: true,
            status: null,
            isBusy: false,
        });
        await vi.waitFor(() => {
            expect(buttonByText(host, 'assistant.addEnvironment')).toBeTruthy();
        });

        // Add two draft rows: the first is invalid (value with empty name), the second stays empty.
        buttonByText(host, 'assistant.addEnvironment').click();
        buttonByText(host, 'assistant.addEnvironment').click();
        await nextTick();

        const valueInputs = host.querySelectorAll<HTMLInputElement>('[aria-label="assistant.environmentValue"]');
        expect(valueInputs).toHaveLength(2);
        valueInputs[0]!.value = 'secret-value';
        valueInputs[0]!.dispatchEvent(new Event('input'));
        valueInputs[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await nextTick();
        expect(host.querySelector('.environment-error')?.textContent).toBe('assistant.invalidEnvironmentName');

        // Remove the invalid unnamed row; the remaining empty draft row is valid so the error clears.
        const removeButtons = host.querySelectorAll<HTMLButtonElement>('[aria-label="assistant.removeEnvironment"]');
        expect(removeButtons).toHaveLength(2);
        removeButtons[0]!.click();
        await nextTick();

        expect(host.querySelectorAll('.environment-row')).toHaveLength(1);
        expect(host.querySelector('.environment-error')?.textContent).toBe('');
        expect(agentApi.saveAssistantInstances).not.toHaveBeenCalled();
    });

    it('retains independent env-var validation errors per provider when switching back and forth', async () => {
        const codex: IAssistantInstanceConfig = {
            id: 'codex',
            driver: 'codex',
            displayName: 'Codex',
            enabled: true,
            customized: false,
            environment: [],
        };
        const claude: IAssistantInstanceConfig = {
            id: 'claude',
            driver: 'claude',
            displayName: 'Claude',
            enabled: true,
            customized: false,
            environment: [],
        };
        agentApi.onAssistantEvent.mockReturnValue(() => undefined);
        agentApi.getAssistantInstances.mockResolvedValue({ ok: true, instances: [codex, claude] });
        agentApi.getAssistantState.mockResolvedValue(
            createAssistantState({
                instances: [
                    createAssistantInstance({ id: 'codex' }),
                    createAssistantInstance({ id: 'claude', driver: 'claude', label: 'Claude' }),
                ],
            }),
        );
        agentApi.saveAssistantInstances.mockResolvedValue({
            ok: true,
            instances: [{ ...codex, customized: true, environment: [{ name: 'GOOD_KEY', value: '', secret: false }] }, claude],
        });

        const host = mount(SettingsAgentPanel, {
            assistantPanelEnabled: true,
            status: null,
            isBusy: false,
        });
        await vi.waitFor(() => {
            expect(host.querySelectorAll('.provider-rail-select')).toHaveLength(2);
            expect(buttonByText(host, 'assistant.addEnvironment')).toBeTruthy();
        });

        const [codexTab, claudeTab] = [...host.querySelectorAll<HTMLButtonElement>('.provider-rail-select')];

        // Trigger an invalid-name error on Codex.
        buttonByText(host, 'assistant.addEnvironment').click();
        await nextTick();
        const codexName = host.querySelector<HTMLInputElement>('[aria-label="assistant.environmentName"]')!;
        codexName.value = '1BAD';
        codexName.dispatchEvent(new Event('input'));
        codexName.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await nextTick();
        expect(host.querySelector('.environment-error')?.textContent).toBe('assistant.invalidEnvironmentName');

        // Switch to Claude and trigger a duplicate-name error.
        claudeTab!.click();
        await nextTick();
        expect(host.querySelector('.environment-error')?.textContent).toBe('');
        buttonByText(host, 'assistant.addEnvironment').click();
        buttonByText(host, 'assistant.addEnvironment').click();
        await nextTick();
        const claudeNames = host.querySelectorAll<HTMLInputElement>('[aria-label="assistant.environmentName"]');
        expect(claudeNames).toHaveLength(2);
        claudeNames[0]!.value = 'DUP_KEY';
        claudeNames[0]!.dispatchEvent(new Event('input'));
        claudeNames[1]!.value = 'DUP_KEY';
        claudeNames[1]!.dispatchEvent(new Event('input'));
        claudeNames[1]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await nextTick();
        expect(host.querySelector('.environment-error')?.textContent).toBe('assistant.duplicateEnvironmentName');

        // Switch back to Codex: its own error is still retained.
        codexTab!.click();
        await nextTick();
        expect(host.querySelector('.environment-error')?.textContent).toBe('assistant.invalidEnvironmentName');

        // Fix Codex's draft; only Codex's error clears.
        const fixedCodexName = host.querySelector<HTMLInputElement>('[aria-label="assistant.environmentName"]')!;
        fixedCodexName.value = 'GOOD_KEY';
        fixedCodexName.dispatchEvent(new Event('input'));
        fixedCodexName.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await vi.waitFor(() => {
            expect(host.querySelector('.environment-error')?.textContent).toBe('');
        });

        // Switch back to Claude: Claude's duplicate-name error is still retained.
        claudeTab!.click();
        await nextTick();
        expect(host.querySelector('.environment-error')?.textContent).toBe('assistant.duplicateEnvironmentName');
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
        const sharedRule = cssRule('app/assets/css/_settings-panel-shared.scss', '.settings-section-title');
        expect(sharedRule).toContain('text-transform: none;');
        expect(sharedRule).not.toContain('text-transform: uppercase');

        const modelsLabelRule = cssRule('app/components/settings/SettingsAgentInstanceCard.vue', '.models-group-label');
        expect(modelsLabelRule).toContain('text-transform: none;');
        expect(modelsLabelRule).not.toContain('text-transform: uppercase');

        const swatchTrackRule = cssRule('app/components/settings/SettingsViewerDefaultsPanel.vue', '.settings-swatch-track');
        expect(swatchTrackRule).not.toContain('background:');
        expect(swatchTrackRule).not.toContain('border-radius:');

        const agentCardRule = cssRule('app/components/settings/SettingsAgentPanel.vue', '.settings-agent-card');
        expect(agentCardRule).not.toContain('border:');
        expect(agentCardRule).not.toContain('background:');

        const settingsContentSource = readFileSync('app/components/settings/SettingsContent.vue', 'utf8');
        expect(settingsContentSource).toContain('class="app-inspector-section settings-band"');
        expect(settingsContentSource).not.toContain('settings-card');
    });

    it('keeps SettingsAgentPanel MCP separator outside fieldset legend, aligns card/actions stacking, and avoids negative rail inset', () => {
        agentApi.onAssistantEvent.mockReturnValue(() => undefined);
        agentApi.getAssistantInstances.mockResolvedValue({ ok: true, instances: [] });
        agentApi.getAssistantState.mockResolvedValue(createAssistantState({ instances: [] }));

        const host = mount(SettingsAgentPanel, {
            assistantPanelEnabled: true,
            status: null,
            isBusy: false,
        });
        const mcpSeparator = host.querySelector('.settings-agent-mcp-section');
        expect(mcpSeparator?.tagName).toBe('DIV');
        expect(mcpSeparator?.querySelector(':scope > fieldset > legend')).toBeTruthy();

        const panelFile = 'app/components/settings/SettingsAgentPanel.vue';
        const panelSource = readFileSync(panelFile, 'utf8');
        const mcpSectionRule = cssRule(panelFile, '.settings-agent-mcp-section');
        expect(mcpSectionRule).toContain('border-block-start:');
        expect(mcpSectionRule).not.toContain('background:');
        expect(mcpSectionRule).not.toContain('border-radius:');

        const actionsRule = cssRule(panelFile, '.settings-agent-actions');
        expect(actionsRule).toContain('flex-wrap: wrap;');
        expect(actionsRule).not.toContain('flex-shrink: 0;');

        const wideStackStart = panelSource.indexOf('\n@container (max-width: 42rem) {\n');
        expect(wideStackStart).toBeGreaterThan(-1);
        const wideStackBlock = panelSource.slice(wideStackStart, panelSource.indexOf('\n}\n', wideStackStart + 1));
        expect(wideStackBlock).toContain('.settings-agent-card,');
        expect(wideStackBlock).toContain('flex-direction: column;');
        expect(wideStackBlock).toContain('.settings-agent-actions,');

        const railMainRule = cssRule(panelFile, '.provider-rail-main');
        expect(railMainRule).not.toContain('overflow: hidden');
        expect(railMainRule).toContain('padding-block:');
        expect(railMainRule).toContain('padding-inline:');

        const railSelectRule = cssRule(panelFile, '.provider-rail-select');
        expect(railSelectRule).toContain('inset: 0;');
        expect(railSelectRule).not.toContain('-1');
    });
});
