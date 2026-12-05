// @vitest-environment happy-dom
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {createApp, defineComponent, h, nextTick} from 'vue';
import type {IAssistantEvent, IAssistantInstanceConfig} from '@contracts/assistant';
import {createAssistantInstance, createAssistantState} from '@tests/helpers/createAgentAssistantStatus';
import SettingsAgentPanel from '@app/components/settings/SettingsAgentPanel.vue';

const api = vi.hoisted(() => ({
    getAssistantInstances: vi.fn(),
    getAssistantState: vi.fn(),
    saveAssistantInstances: vi.fn(),
    onAssistantEvent: vi.fn(),
}));
vi.mock('@app/utils/getAgentCapability', () => ({getAgentCapability: () => api}));
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({t: (key: string, params?: Record<string, string | number>) => key + (params ? JSON.stringify(params) : '')}),
}));
vi.stubGlobal('useTypedI18n', () => ({
    t: (key: string, params?: Record<string, string | number>) => key + (params ? JSON.stringify(params) : ''),
}));

const configs: IAssistantInstanceConfig[] = [
    {
        id: 'codex',
        driver: 'codex',
        displayName: 'Work account',
        enabled: true,
        customized: true,
        binaryPath: '/bin/custom-codex',
        homePath: '/home/work',
        shadowHomePath: '/home/shadow',
        launchArgs: '',
        launchArgsSecret: true,
        launchArgsConfigured: true,
        environment: [
            {
                name: 'API_KEY',
                value: '',
                secret: true,
                configured: true,
            },
        ],
    },
    {
        id: 'claude',
        driver: 'claude',
        displayName: 'Claude',
        enabled: true,
        customized: false,
    },
];

let event: (value: IAssistantEvent) => void;
const unmounts: Array<() => void> = [];

const Button = defineComponent({
    inheritAttrs: false,
    props: {
        label: String,
        disabled: Boolean,
        icon: String,
    },
    setup:
        (props, {attrs, slots}) =>
        () =>
            h(
                'button',
                {
                    ...attrs,
                    type: 'button',
                    disabled: props.disabled,
                    'data-icon': props.icon,
                },
                [props.label, slots.default?.()],
            ),
});
const Input = defineComponent({
    inheritAttrs: false,
    props: {modelValue: String},
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit}) =>
        () =>
            h('input', {
                ...attrs,
                value: props.modelValue,
                onInput: (e: Event) => emit('update:modelValue', (e.target as HTMLInputElement).value),
            }),
});
const Switch = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: Boolean,
        label: String,
        disabled: Boolean,
    },
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit}) =>
        () =>
            h(
                'button',
                {
                    ...attrs,
                    type: 'button',
                    disabled: props.disabled,
                    'aria-label': (attrs['aria-label'] as string | undefined) ?? props.label,
                    'aria-pressed': String(props.modelValue),
                    onClick: () => emit('update:modelValue', !props.modelValue),
                },
                props.label ?? (attrs['aria-label'] as string | undefined),
            ),
});
const Field = defineComponent({
    props: {
        label: String,
        hint: String,
        error: [String, Boolean],
    },
    setup:
        (props, {slots}) =>
        () =>
            h('label', [h('span', props.label), slots.default?.(), h('span', typeof props.error === 'string' ? props.error : props.hint)]),
});
const Modal = defineComponent({
    props: {
        open: Boolean,
        title: String,
    },
    emits: ['update:open'],
    setup:
        (props, {slots, emit}) =>
        () =>
            props.open
                ? h('div', {role: 'dialog', 'aria-label': props.title}, [
                      slots.body?.(),
                      slots.footer?.({close: () => emit('update:open', false)}),
                  ])
                : null,
});
const PassThrough = defineComponent({
    setup:
        (_props, {slots}) =>
        () =>
            h('div', [slots.default?.(), slots.content?.()]),
});

function mount() {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(SettingsAgentPanel, {
        assistantPanelEnabled: true,
        status: null,
        isBusy: false,
    });
    app.component('UButton', Button);
    app.component('UInput', Input);
    app.component('USwitch', Switch);
    app.component('UFormField', Field);
    app.component('UIcon', defineComponent({setup: () => () => h('span')}));
    app.component('UModal', Modal);
    app.component('UPopover', PassThrough);
    app.component('AppTooltip', PassThrough);
    app.mount(host);
    unmounts.push(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

async function settle() {
    for (let i = 0; i < 8; i++) {
        await nextTick();
    }
}

function click(host: HTMLElement, label: string) {
    const target = [...host.querySelectorAll('button')].find(
        (button) => button.textContent?.trim() === label || button.getAttribute('aria-label') === label,
    );
    if (!target) {
        throw new Error('Missing button ' + label);
    }
    target.click();
}

let storedConfigs: IAssistantInstanceConfig[] = [];

beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    storedConfigs = structuredClone(configs);
    api.getAssistantInstances.mockImplementation(async () => ({
        ok: true,
        instances: structuredClone(storedConfigs),
    }));
    api.getAssistantState.mockResolvedValue(
        createAssistantState({
            instances: [
                createAssistantInstance({
                    label: 'Work account',
                    state: 'warning',
                    message: 'Actual probe warning',
                }),
            ],
        }),
    );
    api.saveAssistantInstances.mockImplementation(async (explicit: IAssistantInstanceConfig[]) => {
        const next: IAssistantInstanceConfig[] = [
            ...explicit.map((item) => ({...item, customized: true})),
            ...(explicit.some((item) => item.id === 'codex')
                ? []
                : [{id: 'codex', driver: 'codex' as const, displayName: 'Codex', enabled: true, customized: false}]),
            ...(explicit.some((item) => item.id === 'claude')
                ? []
                : [{id: 'claude', driver: 'claude' as const, displayName: 'Claude', enabled: true, customized: false}]),
        ];
        storedConfigs = structuredClone(next);
        return {
            ok: true,
            instances: structuredClone(next),
        };
    });
    api.onAssistantEvent.mockImplementation((callback) => {
        event = callback;
        return () => {};
    });
});
afterEach(() => unmounts.splice(0).forEach((unmount) => unmount()));

describe('provider instance settings', () => {
    it('merges live statuses, preserves secret placeholders and commits empty configured secrets unchanged', async () => {
        const host = mount();
        await settle();
        expect(host.textContent).toContain('Actual probe warning');
        expect(host.textContent).toContain('/bin/codex');
        expect(host.querySelectorAll('input[type="password"]')).toHaveLength(2);
        expect([...host.querySelectorAll<HTMLInputElement>('input[type="password"]')].every((input) => input.value === '')).toBe(true);
        expect(host.textContent).toContain('assistant.secretConfigured');

        // Commit a display-name edit; secret fields remain empty and untouched default slots stay omitted.
        const nameInput = host.querySelector<HTMLInputElement>('input[aria-label="assistant.displayName"]')!;
        nameInput.value = 'Work updated';
        nameInput.dispatchEvent(new Event('input', {bubbles: true}));
        nameInput.dispatchEvent(new Event('blur'));
        await settle();

        expect(api.saveAssistantInstances).toHaveBeenCalledWith([
            expect.objectContaining({
                id: 'codex',
                displayName: 'Work updated',
                launchArgs: '',
                launchArgsSecret: true,
                environment: [
                    {
                        name: 'API_KEY',
                        value: '',
                        secret: true,
                        configured: true,
                    },
                ],
            }),
        ]);

        event({
            type: 'instances',
            instances: [
                createAssistantInstance({
                    state: 'error',
                    message: 'New real failure',
                }),
            ],
        });
        await settle();
        expect(host.textContent).toContain('New real failure');
    });

    it('toggles instance enablement immediately and resets a modified default instance via confirmation', async () => {
        const host = mount();
        await settle();
        click(host, 'assistant.enableProvider{"name":"Work account"}');
        await settle();
        expect(api.saveAssistantInstances).toHaveBeenCalledWith([
            expect.objectContaining({
                id: 'codex',
                enabled: false,
            }),
        ]);

        click(host, 'assistant.resetProvider');
        await settle();
        const dialog = host.querySelector('[role="dialog"]')!;
        expect(dialog).not.toBeNull();
        click(dialog as HTMLElement, 'assistant.resetProvider');
        await settle();
        expect(api.saveAssistantInstances).toHaveBeenLastCalledWith([]);
    });

    it('refreshes an unauthenticated instance and renders CLI sign-in guidance without in-app sign-in buttons', async () => {
        api.getAssistantState.mockResolvedValue(
            createAssistantState({
                instances: [
                    createAssistantInstance({
                        label: 'Work account',
                        state: 'error',
                        auth: 'unauthenticated',
                        message: 'Codex CLI is not authenticated. Run `codex login` and refresh status.',
                    }),
                ],
            }),
        );
        const host = mount();
        await settle();
        expect(host.textContent).toContain('Run `codex login`');
        expect(host.textContent).not.toContain('assistant.signIn');
        expect(host.textContent).not.toContain('assistant.signInDeviceCode');
        click(host, 'assistant.refresh');
        await settle();
        expect(api.getAssistantState).toHaveBeenLastCalledWith({
            selection: {
                instanceId: 'codex',
                model: 'gpt',
                effort: 'medium',
                speedMode: 'standard',
            },
            probe: true,
        });
    });

    it('shows save errors without replacing the edited list', async () => {
        const host = mount();
        await settle();
        api.saveAssistantInstances.mockResolvedValue({
            ok: false,
            instances: [],
            error: 'Secure storage unavailable',
        });
        click(host, 'assistant.enableProvider{"name":"Work account"}');
        await settle();
        expect(host.querySelector('[role="alert"]')?.textContent).toBe('Secure storage unavailable');
        expect(host.querySelectorAll('[role="listitem"]')).toHaveLength(2);
    });

    it('preserves environment row element identity on removal and omits uiId when saving', async () => {
        storedConfigs = [
            {
                ...configs[0]!,
                environment: [
                    {
                        name: 'FIRST_VAR',
                        value: 'one',
                        secret: false,
                    },
                    {
                        name: 'SECOND_VAR',
                        value: 'two',
                        secret: false,
                    },
                ],
            },
        ];
        const host = mount();
        await settle();

        click(host, 'assistant.addEnvironment');
        await settle();
        const rowsBefore = [...host.querySelectorAll<HTMLElement>('.environment-row')];
        expect(rowsBefore).toHaveLength(3);
        const thirdNameInput = rowsBefore[2]!.querySelector<HTMLInputElement>('input[aria-label="assistant.environmentName"]')!;
        thirdNameInput.value = 'THIRD_VAR';
        thirdNameInput.dispatchEvent(new Event('input', {bubbles: true}));
        await settle();

        const secondRowNode = rowsBefore[1]!;
        const thirdRowNode = rowsBefore[2]!;
        const removeFirstButton = rowsBefore[0]!.querySelector<HTMLButtonElement>('button[aria-label="assistant.removeEnvironment"]')!;
        removeFirstButton.click();
        await settle();

        const rowsAfter = [...host.querySelectorAll<HTMLElement>('.environment-row')];
        expect(rowsAfter).toHaveLength(2);
        expect(rowsAfter[0]).toBe(secondRowNode);
        expect(rowsAfter[1]).toBe(thirdRowNode);

        const savedInstances = api.saveAssistantInstances.mock.calls.at(-1)?.[0] as IAssistantInstanceConfig[];
        expect(savedInstances[0]?.environment).toEqual([
            {
                name: 'SECOND_VAR',
                value: 'two',
                secret: false,
            },
            {
                name: 'THIRD_VAR',
                value: '',
                secret: false,
            },
        ]);
        expect(savedInstances[0]?.environment?.every((entry) => !('uiId' in entry))).toBe(true);
    });

    it('adds a custom provider with a derived unique ID and lets a second swatch press clear the accent', async () => {
        const host = mount();
        await settle();
        click(host, 'assistant.addProvider');
        await settle();
        const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
        expect(dialog).not.toBeNull();
        const inputs = [...dialog.querySelectorAll<HTMLInputElement>('input')];
        inputs[0]!.value = 'Proxy B';
        inputs[0]!.dispatchEvent(new Event('input', {bubbles: true}));
        await settle();
        expect(inputs[1]!.value).toBe('codex_proxy_b');
        const swatch = dialog.querySelector<HTMLButtonElement>('button[aria-label="#2563eb"]')!;
        expect(swatch.getAttribute('aria-pressed')).toBe('false');
        swatch.click();
        await nextTick();
        expect(swatch.getAttribute('aria-pressed')).toBe('true');
        swatch.click();
        await nextTick();
        expect(swatch.getAttribute('aria-pressed')).toBe('false');
        click(dialog, 'assistant.addProvider');
        await settle();
        expect(api.saveAssistantInstances).toHaveBeenLastCalledWith(
            expect.arrayContaining([
                expect.objectContaining({
                    id: 'codex_proxy_b',
                    driver: 'codex',
                    displayName: 'Proxy B',
                    enabled: true,
                }),
            ]),
        );
        expect(storedConfigs.find((instance) => instance.id === 'codex_proxy_b')?.accentColor).toBeUndefined();
    });

    it('shows the stored accent as pressed in Edit Provider and clears it with the separate action', async () => {
        storedConfigs[0]!.accentColor = '#2563eb';
        const host = mount();
        await settle();
        const swatch = host.querySelector<HTMLButtonElement>('button[aria-label="#2563eb"]')!;
        expect(swatch.getAttribute('aria-pressed')).toBe('true');
        swatch.click();
        await settle();
        expect(swatch.getAttribute('aria-pressed')).toBe('true');
        expect(api.saveAssistantInstances).not.toHaveBeenCalled();

        click(host, 'assistant.clearAccentColor');
        await settle();
        expect(swatch.getAttribute('aria-pressed')).toBe('false');
        expect(storedConfigs.find((instance) => instance.id === 'codex')?.accentColor).toBeUndefined();
    });

    it('merges against latest stored instances so a concurrent window edit does not delete another provider', async () => {
        const host = mount();
        await settle();
        // Another window adds a new provider after this window loaded.
        storedConfigs.push({
            id: 'codex_other',
            driver: 'codex',
            displayName: 'Other Window',
            enabled: true,
            customized: true,
        });
        const nameInput = host.querySelector<HTMLInputElement>('input[aria-label="assistant.displayName"]')!;
        nameInput.value = 'Renamed Work';
        nameInput.dispatchEvent(new Event('input', {bubbles: true}));
        nameInput.dispatchEvent(new Event('blur'));
        await settle();
        expect(api.saveAssistantInstances).toHaveBeenLastCalledWith(
            expect.arrayContaining([
                expect.objectContaining({id: 'codex', displayName: 'Renamed Work'}),
                expect.objectContaining({id: 'codex_other', displayName: 'Other Window'}),
            ]),
        );
    });

    it('keeps saved environment variables intact when an invalid draft exists during an unrelated edit, and rejects duplicates', async () => {
        const host = mount();
        await settle();
        click(host, 'assistant.addEnvironment');
        await settle();
        const rows = [...host.querySelectorAll<HTMLElement>('.environment-row')];
        const newNameInput = rows[1]!.querySelector<HTMLInputElement>('input[aria-label="assistant.environmentName"]')!;
        newNameInput.value = 'INVALID-NAME';
        newNameInput.dispatchEvent(new Event('input', {bubbles: true}));
        newNameInput.dispatchEvent(new FocusEvent('focusout', {bubbles: true}));
        await settle();
        expect(host.querySelector('[role="alert"]')?.textContent).toContain('assistant.invalidEnvironmentName');
        expect(api.saveAssistantInstances).not.toHaveBeenCalled();

        // Editing Display name saves acknowledged API_KEY without stripping it or saving INVALID-NAME.
        const nameInput = host.querySelector<HTMLInputElement>('input[aria-label="assistant.displayName"]')!;
        nameInput.value = 'Work Renamed';
        nameInput.dispatchEvent(new Event('input', {bubbles: true}));
        nameInput.dispatchEvent(new Event('blur'));
        await settle();
        expect(api.saveAssistantInstances).toHaveBeenLastCalledWith([
            expect.objectContaining({
                id: 'codex',
                displayName: 'Work Renamed',
                environment: [expect.objectContaining({name: 'API_KEY', secret: true, configured: true})],
            }),
        ]);

        // Duplicate name is also rejected without saving.
        newNameInput.value = 'API_KEY';
        newNameInput.dispatchEvent(new Event('input', {bubbles: true}));
        newNameInput.dispatchEvent(new FocusEvent('focusout', {bubbles: true}));
        await settle();
        expect(host.querySelector('[role="alert"]')?.textContent).toContain('assistant.duplicateEnvironmentName');
        expect(api.saveAssistantInstances).toHaveBeenCalledTimes(1);
    });

    it('supports marking launch args sensitive and radio keyboard navigation in Add provider modal', async () => {
        const host = mount();
        await settle();
        click(host, 'assistant.addProvider');
        await settle();
        const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
        const radioGroup = dialog.querySelector<HTMLElement>('[role="radiogroup"]')!;
        const radios = [...radioGroup.querySelectorAll<HTMLButtonElement>('[role="radio"]')];
        expect(radios[0]!.tabIndex).toBe(0);
        expect(radios[1]!.tabIndex).toBe(-1);
        radioGroup.dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowRight', bubbles: true}));
        await settle();
        expect(radios[1]!.getAttribute('aria-checked')).toBe('true');
        expect(radios[1]!.tabIndex).toBe(0);

        const inputs = [...dialog.querySelectorAll<HTMLInputElement>('input')];
        inputs[0]!.value = 'Secret Claude';
        inputs[0]!.dispatchEvent(new Event('input', {bubbles: true}));
        const argsInput = inputs[inputs.length - 1]!;
        argsInput.value = '--token=synthetic';
        argsInput.dispatchEvent(new Event('input', {bubbles: true}));
        click(dialog, 'assistant.secret');
        await settle();
        click(dialog, 'assistant.addProvider');
        await settle();
        expect(api.saveAssistantInstances).toHaveBeenLastCalledWith(
            expect.arrayContaining([
                expect.objectContaining({
                    id: 'claude_secret_claude',
                    driver: 'claude',
                    launchArgs: '--token=synthetic',
                    launchArgsSecret: true,
                }),
            ]),
        );
    });

    it('keeps unsaved text drafts intact across background status events and handles prototype-named provider IDs', async () => {
        storedConfigs = [
            {
                id: 'constructor',
                driver: 'codex',
                displayName: 'Constructor',
                enabled: true,
                customized: true,
            },
        ];
        const host = mount();
        await settle();

        const argsInput = host.querySelector<HTMLInputElement>('input[aria-label="assistant.launchArgs"]')!;
        argsInput.value = '--draft-before-lock';
        argsInput.dispatchEvent(new Event('input', {bubbles: true}));
        await settle();

        event({
            type: 'instances',
            instances: [
                createAssistantInstance({
                    id: 'constructor',
                    label: 'Constructor',
                    state: 'ready',
                }),
            ],
        });
        await settle();
        expect(host.querySelector<HTMLInputElement>('input[aria-label="assistant.launchArgs"]')?.value).toBe('--draft-before-lock');

        // Adding an environment row on a provider whose ID is `constructor` does not throw.
        click(host, 'assistant.addEnvironment');
        await settle();
        expect(host.querySelectorAll('.environment-row')).toHaveLength(1);
    });

    it('lets the user add and delete an opt-in Pi provider instance with PI_CODING_AGENT_DIR hints', async () => {
        const host = mount();
        await settle();

        click(host, 'assistant.addProvider');
        await settle();
        const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
        expect(dialog).toBeTruthy();

        const piRadio = [...dialog.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find((button) =>
            button.textContent?.includes('Pi'),
        );
        expect(piRadio).toBeTruthy();
        piRadio!.click();
        await settle();
        expect(dialog.textContent).toContain('assistant.piHomePath');
        expect(dialog.querySelector('input[placeholder="~/.pi/agent"]')).toBeTruthy();

        const submitButton = [...dialog.querySelectorAll<HTMLButtonElement>('button')].find(
            (button) => button.textContent?.trim() === 'assistant.addProvider',
        )!;
        submitButton.click();
        await settle();

        expect(api.saveAssistantInstances).toHaveBeenCalledWith(
            expect.arrayContaining([
                expect.objectContaining({
                    driver: 'pi',
                    displayName: 'Pi',
                    enabled: true,
                }),
            ]),
        );

        // The newly selected Pi instance is deletable (not a fixed built-in default slot).
        expect(host.querySelector('button[aria-label="assistant.deleteInstance"]')).toBeTruthy();
    });
});
