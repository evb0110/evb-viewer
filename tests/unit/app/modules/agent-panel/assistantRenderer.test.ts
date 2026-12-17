// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive, ref, type Component } from 'vue';
import type { IAssistantChat, IAssistantEvent, IAssistantItem, IAssistantState } from '@contracts/assistant';
import type { IAgentAssistantChatScope, IAgentAssistantErrorEnvelope } from '@contracts/agent';
import { requireIsoTimestamp, requireEpochMs } from '@contracts/timestamps';
import { requireTabId } from '@contracts/windowTabs';
import { createAssistantInstance, createAssistantState } from '@tests/helpers/createAgentAssistantStatus';
import AgentAssistantPanel from '@app/modules/agent-panel/components/AgentAssistantPanel.vue';
import AssistantComposer from '@app/modules/agent-panel/components/AssistantComposer.vue';
import AssistantTimeline from '@app/modules/agent-panel/components/AssistantTimeline.vue';
import { STORAGE_KEYS } from '@app/constants/storageKeys';

const api = vi.hoisted(() => ({
    getAssistantState: vi.fn(),
    sendAssistantMessage: vi.fn(),
    interruptAssistant: vi.fn(),
    resetAssistantChat: vi.fn(),
    onAssistantEvent: vi.fn(),
    reportRuntimeError: vi.fn(),
}));
vi.mock('@app/utils/getAgentCapability', () => ({ getAgentCapability: () => api }));
vi.mock('@app/composables/useRuntimeErrorReports', () => ({
    useRuntimeErrorReports: () => ({ reportRuntimeError: api.reportRuntimeError }),
}));
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({ t: (key: string, params?: Record<string, string | number>) => key + (params ? JSON.stringify(params) : '') }),
}));
const scope: IAgentAssistantChatScope = {
    kind: 'document',
    key: 'a',
    title: 'A.pdf',
    tabId: requireTabId('tab-a'),
};
const selection = {
    instanceId: 'codex',
    model: 'gpt',
    effort: 'high',
    speedMode: 'standard',
} as const;
function item(id: string, kind: IAssistantItem['kind'], text: string, extra: Partial<IAssistantItem> = {}): IAssistantItem {
    return {
        id,
        kind,
        text,
        turnId: 'turn',
        status: 'completed',
        createdAt: requireIsoTimestamp('2026-11-12T00:00:00.000Z'),
        ...extra,
    };
}
function chat(items: IAssistantItem[] = []): IAssistantChat {
    return {
        sessionKey: 'codex:a',
        scope,
        instanceId: 'codex',
        model: 'gpt',
        items,
        turn: null,
    };
}
function envelope(
    message: string,
    retryable: boolean,
    code: IAgentAssistantErrorEnvelope['code'] = 'INTERNAL',
): IAgentAssistantErrorEnvelope {
    return {
        code,
        message,
        retryable,
        details: { timestamp: requireEpochMs(Date.now()) },
    };
}
let current: IAssistantState;
let listener: (event: IAssistantEvent) => void;
const dispose = vi.fn();
const unmounts: Array<() => void> = [];
const Button = defineComponent({
    inheritAttrs: false,
    props: {
        label: String,
        disabled: Boolean,
        type: {
            type: String,
            default: 'button',
        },
    },
    setup:
        (props, { attrs, slots }) =>
        () =>
            h(
                'button',
                {
                    ...attrs,
                    type: props.type,
                    disabled: props.disabled,
                },
                [slots.leading?.(), props.label, slots.default?.()],
            ),
});
const Slot = defineComponent({
    props: { open: Boolean },
    setup:
        (props, { slots }) =>
        () =>
            h('div', { 'data-open': String(props.open) }, [slots.default?.(), slots.content?.()]),
});
const Input = defineComponent({
    inheritAttrs: false,
    props: { modelValue: String },
    emits: ['update:modelValue'],
    setup: (props, { attrs, emit, expose }) => {
        const inputRef = ref<HTMLInputElement | null>(null);
        expose({ inputRef });
        return () =>
            h('input', {
                ...attrs,
                ref: inputRef,
                value: props.modelValue,
                onInput: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).value),
            });
    },
});
function mount(
    component: Component = AgentAssistantPanel,
    props: Record<string, unknown> = {
        chatScope: scope,
        activeDocumentName: 'A.pdf',
    },
) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(defineComponent({ setup: () => () => h(component, props) }));
    app.component('AppButton', Button);
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.component('AppTooltip', Slot);
    app.component('AppPopover', Slot);
    app.component('AppInput', Input);
    app.mount(host);
    unmounts.push(() => {
        app.unmount();
        host.remove();
    });
    return host;
}
async function settle() {
    for (let index = 0; index < 6; index++) {
        await nextTick();
    }
}
function button(host: HTMLElement, label: string) {
    const found = [...host.querySelectorAll('button')].find(
        (node) => node.textContent === label || node.getAttribute('aria-label') === label,
    );
    if (!found) {
        throw new Error('Missing button ' + label);
    }
    return found;
}
// The picker lists the open provider's models as options; a provider is chosen in its rail first.
async function pickModel(host: HTMLElement, label: string, instanceLabel?: string) {
    if (instanceLabel) {
        button(host, instanceLabel).click();
        await settle();
    }
    const row = [...host.querySelectorAll<HTMLElement>('[role="option"]')].find(
        (node) => node.querySelector('.row-name')?.firstChild?.textContent === label,
    );
    if (!row) {
        throw new Error('Missing model ' + label);
    }
    row.click();
    await settle();
}
function radio(host: HTMLElement, label: string) {
    const found = [...host.querySelectorAll<HTMLButtonElement>('button[role="radio"]')].find((node) => node.textContent?.trim() === label);
    if (!found) {
        throw new Error('Missing choice ' + label);
    }
    return found;
}
async function draft(host: HTMLElement, text: string) {
    const input = host.querySelector('textarea');
    if (!input) {
        throw new Error('Missing composer');
    }
    input.value = text;
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await settle();
}
beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    current = createAssistantState({ chat: chat() });
    api.getAssistantState.mockImplementation(async () => current);
    api.sendAssistantMessage.mockImplementation(async () => ({
        ok: true,
        state: current,
    }));
    api.interruptAssistant.mockImplementation(async () => current);
    api.resetAssistantChat.mockImplementation(async () => current);
    api.onAssistantEvent.mockImplementation((callback: typeof listener) => {
        listener = callback;
        return dispose;
    });
});
afterEach(() => {
    unmounts.splice(0).forEach((unmount) => unmount());
});

describe('assistant renderer on instance contract', () => {
    it.each(['error'] as const)('keeps history and sending visible for a selected %s instance', async (state) => {
        current = createAssistantState({
            instances: [
                createAssistantInstance({
                    state,
                    message: 'initialize failed: actual network detail',
                }),
                createAssistantInstance({
                    id: 'other',
                    label: 'Other',
                    state: 'error',
                    message: 'OTHER FAILURE',
                }),
            ],
            chat: chat([item('answer', 'assistant', 'Existing **answer**')]),
        });
        const host = mount();
        await settle();
        expect(host.textContent).toContain('Existing');
        expect(host.querySelector('.provider-banner')?.textContent).not.toContain('OTHER FAILURE');
        expect(host.querySelector('.provider-banner')?.textContent).toContain('initialize failed: actual network detail');
        await draft(host, 'next message');
        const send = host.querySelector<HTMLButtonElement>('.composer-send');
        expect(send?.disabled).toBe(false);
        send?.click();
        await settle();
        expect(api.sendAssistantMessage).toHaveBeenCalledWith(
            expect.objectContaining({
                text: 'next message',
                scope,
                selection,
            }),
        );
    });

    it('applies current-session upserts/deltas/turns and ignores other keys', async () => {
        const host = mount();
        await settle();
        listener({
            type: 'item',
            sessionKey: 'other:a',
            item: item('other', 'assistant', 'WRONG'),
        });
        listener({
            type: 'item',
            sessionKey: 'codex:a',
            item: item('answer', 'assistant', 'Hello'),
        });
        listener({
            type: 'item-delta',
            sessionKey: 'codex:a',
            itemId: 'answer',
            delta: ' world',
        });
        await settle();
        expect(host.textContent).toContain('Hello world');
        listener({
            type: 'item',
            sessionKey: 'codex:a',
            item: item('answer', 'assistant', 'Replaced answer'),
        });
        listener({
            type: 'turn',
            sessionKey: 'codex:a',
            turn: {
                id: 'turn',
                phase: 'thinking',
                startedAtMs: Date.now() - 4000,
                usage: null,
            },
        });
        await settle();
        expect(host.textContent).toContain('Replaced answer');
        expect(host.textContent).not.toContain('WRONG');
        expect(host.querySelectorAll('.assistant-message')).toHaveLength(1);
        expect(host.textContent).toContain('assistant.workingFor');
        listener({
            type: 'turn',
            sessionKey: 'other:a',
            turn: null,
        });
        await settle();
        expect(host.querySelector('.timeline-working')).not.toBeNull();
        unmounts.pop()?.();
        expect(dispose).toHaveBeenCalledOnce();
    });

    it('sends a draft as a steer while running and shows Stop only for an empty composer', async () => {
        current.chat = {
            ...chat(),
            turn: {
                id: 'turn',
                phase: 'streaming',
                startedAtMs: Date.now(),
                usage: null,
            },
        };
        const host = mount();
        await settle();
        button(host, 'assistant.stop').click();
        await settle();
        expect(api.interruptAssistant).toHaveBeenCalledWith({
            scope,
            instanceId: 'codex',
        });
        await draft(host, 'Use page 2');
        button(host, 'assistant.sendSteer').click();
        await settle();
        expect(api.sendAssistantMessage).toHaveBeenCalledWith(expect.objectContaining({ text: 'Use page 2' }));
    });

    it('retries the failed turn with its own message and keeps the draft being typed', async () => {
        current.chat = chat([
            item('first', 'user', 'First question', { turnId: 'turn-1' }),
            item('first-failure', 'system', 'First failed', {
                turnId: 'turn-1',
                status: 'failed',
                errorEnvelope: envelope('First failed', true),
            }),
            item('second', 'user', 'Second question', { turnId: 'turn-2' }),
            item('second-reply', 'assistant', 'Answer', { turnId: 'turn-2' }),
        ]);
        const host = mount();
        await settle();
        await draft(host, 'Half-typed follow-up');
        button(host, 'assistant.turnRetry').click();
        await settle();
        expect(api.sendAssistantMessage).toHaveBeenCalledWith(expect.objectContaining({ text: 'First question' }));
        expect((host.querySelector('.composer-input') as HTMLTextAreaElement).value).toBe('Half-typed follow-up');
    });

    it('does not retry another turn when the failed turn has no message left', async () => {
        current.chat = chat([
            item('orphan-failure', 'system', 'Old failure', {
                turnId: 'trimmed-turn',
                status: 'failed',
                errorEnvelope: envelope('Old failure', true),
            }),
            item('newer', 'user', 'Newer question', { turnId: 'turn-2' }),
        ]);
        const host = mount();
        await settle();
        button(host, 'assistant.turnRetry').click();
        await settle();
        expect(api.sendAssistantMessage).not.toHaveBeenCalled();
    });

    it('shows a failed reply once in the timeline and never also toasts it', async () => {
        const host = mount();
        await settle();
        api.sendAssistantMessage.mockImplementation(async () => ({
            ok: false,
            state: {
                ...current,
                chat: chat([
                    item('failure', 'system', 'Fallback', {
                        status: 'failed',
                        errorEnvelope: envelope('Exact provider failure', true),
                    }),
                ]),
            },
            error: envelope('Exact provider failure', true),
        }));
        await draft(host, 'Try this');
        button(host, 'assistant.send').click();
        await settle();
        expect(host.querySelectorAll('.timeline-error')).toHaveLength(1);
        expect(host.querySelector('.timeline-error')?.textContent).toContain('Exact provider failure');
        expect(api.reportRuntimeError).not.toHaveBeenCalled();
    });

    it('retains a pushed failure when the returned snapshot predates it', async () => {
        const host = mount();
        await settle();
        api.sendAssistantMessage.mockImplementation(async () => {
            const old = createAssistantState({ chat: chat() });
            listener({
                type: 'item',
                sessionKey: 'codex:a',
                item: item('pushed-error', 'system', '', {
                    status: 'failed',
                    errorEnvelope: envelope('Pushed provider failure', true),
                }),
            });
            return {
                ok: false,
                state: old,
                error: envelope('Pushed provider failure', true),
            };
        });
        await draft(host, 'Try this');
        button(host, 'assistant.send').click();
        await settle();
        expect(host.querySelectorAll('.timeline-error')).toHaveLength(1);
        expect(host.querySelector('.timeline-error')?.textContent).toContain('Pushed provider failure');
        expect(api.reportRuntimeError).not.toHaveBeenCalled();
    });

    it('toasts refused sends only when there is no new system reply', async () => {
        api.sendAssistantMessage.mockResolvedValue({
            ok: false,
            state: current,
            error: envelope('Another document is busy', false),
        });
        const host = mount();
        await settle();
        await draft(host, 'Try this');
        button(host, 'assistant.send').click();
        await settle();
        expect(host.querySelector('.timeline-error')).toBeNull();
        expect(api.reportRuntimeError).toHaveBeenCalledOnce();
        expect(api.reportRuntimeError).toHaveBeenCalledWith(expect.objectContaining({ description: 'Another document is busy' }));
        expect(host.querySelector('textarea')?.value).toBe('Try this');
    });

    it('retries only retryable errors with the last user text and original images, and treats completed system rows as notices', async () => {
        const attachments = [
            {
                type: 'image' as const,
                id: 'image',
                name: 'page.png',
                mimeType: 'image/png' as const,
                sizeBytes: 1,
                dataUrl: 'data:image/png;base64,AA==',
            },
        ];
        current.chat = chat([
            item('user', 'user', 'Read this', { attachments }),
            item('error', 'system', 'Fallback', {
                status: 'failed',
                errorEnvelope: envelope('Retry this failure', true),
            }),
            item('notice', 'system', 'Starts with a fresh context'),
        ]);
        const host = mount();
        await settle();
        expect(host.querySelectorAll('.timeline-error button')).toHaveLength(1);
        expect(host.querySelector('.timeline-notice')?.textContent).toContain('Starts with a fresh context');
        button(host, 'assistant.turnRetry').click();
        await settle();
        expect(api.sendAssistantMessage).toHaveBeenCalledWith(
            expect.objectContaining({
                text: 'Read this',
                attachments,
            }),
        );
    });

    it('migrates the old selection and persists model/effort/speed under v2', async () => {
        localStorage.setItem(
            STORAGE_KEYS.ASSISTANT_SELECTION_LEGACY,
            JSON.stringify({
                provider: 'claude',
                model: 'sonnet',
            }),
        );
        current = createAssistantState({
            instances: [
                createAssistantInstance({
                    id: 'claude',
                    driver: 'claude',
                    defaultModel: 'sonnet',
                    models: [
                        {
                            id: 'sonnet',
                            label: 'Sonnet',
                        },
                    ],
                }),
            ],
            selection: null,
        });
        const host = mount();
        await settle();
        expect(host.querySelector('.picker-trigger')?.textContent).toContain('Sonnet');
        expect(JSON.parse(localStorage.getItem(STORAGE_KEYS.ASSISTANT_SELECTION) ?? 'null')).toMatchObject({
            instanceId: 'claude',
            model: 'sonnet',
            speedMode: 'standard',
        });
    });

    it('falls back from a removed instance/model to the main selection and default model', async () => {
        localStorage.setItem(
            STORAGE_KEYS.ASSISTANT_SELECTION,
            JSON.stringify({
                ...selection,
                instanceId: 'removed',
                model: 'old',
            }),
        );
        const host = mount();
        await settle();
        expect(host.querySelector('.picker-trigger')?.textContent).toContain('GPT');
        expect(JSON.parse(localStorage.getItem(STORAGE_KEYS.ASSISTANT_SELECTION) ?? 'null')).toEqual(selection);
    });

    it('switches instance/model/effort/speed atomically through the picker and sends its selection', async () => {
        current.instances.push(
            createAssistantInstance({
                id: 'codex-b',
                label: 'B',
                state: 'warning',
                message: 'B warning',
                models: [
                    {
                        id: 'gpt-b',
                        label: 'GPT B',
                        reasoningEfforts: [
                            {
                                id: 'low',
                                label: 'Low',
                            },
                            {
                                id: 'high',
                                label: 'High',
                            },
                        ],
                        defaultReasoningEffort: 'high',
                        serviceTiers: [
                            {
                                id: 'priority',
                                label: 'Fast',
                            },
                        ],
                    },
                ],
                defaultModel: 'gpt-b',
            }),
        );
        const host = mount();
        await settle();
        await pickModel(host, 'GPT B', 'B');
        radio(host, 'Low').click();
        await settle();
        radio(host, 'assistant.speedFast').click();
        await settle();
        expect(host.querySelector('.picker-trigger')?.getAttribute('aria-label')).toBe('B · GPT B · Low · assistant.speedFast');
        expect(host.querySelector('.trigger-model')?.textContent).toBe('GPT B');
        expect(host.querySelector('.trigger-effort')?.textContent).toBe('Low');
        expect(host.querySelector('.trigger-fast[name="i-ph-lightning-fill"]')).not.toBeNull();
        expect(host.querySelector('.provider-banner')?.textContent).toContain('B warning');
        await draft(host, 'Use B');
        button(host, 'assistant.send').click();
        await settle();
        expect(api.sendAssistantMessage).toHaveBeenCalledWith(
            expect.objectContaining({
                selection: {
                    instanceId: 'codex-b',
                    model: 'gpt-b',
                    effort: 'low',
                    speedMode: 'fast',
                },
            }),
        );
    });

    it('keeps typed text across initial discovery and model changes, preserves per-tab drafts, and clears draft when the same tab opens another document', async () => {
        const first = Promise.withResolvers<IAssistantState>();
        api.getAssistantState.mockReturnValueOnce(first.promise);
        current.instances.push(
            createAssistantInstance({
                id: 'codex-b',
                label: 'B',
                defaultModel: 'gpt-b',
                models: [{ id: 'gpt-b', label: 'GPT B' }],
            }),
        );
        const props = reactive<{ activeTabId?: string; chatScope: IAgentAssistantChatScope }>({
            activeTabId: 'tab-a',
            chatScope: { ...scope, tabId: requireTabId('tab-a') },
        });
        const host = mount(AgentAssistantPanel, props);
        await draft(host, 'Typed before discovery finished');
        first.resolve(current);
        await settle();
        expect(host.querySelector('textarea')?.value).toBe('Typed before discovery finished');
        await pickModel(host, 'GPT B', 'B');
        expect(host.querySelector('textarea')?.value).toBe('Typed before discovery finished');
        // Switching to a second tab keeps each tab's draft completely independent.
        props.activeTabId = 'tab-b';
        props.chatScope = { ...scope, key: 'b', title: 'b.pdf', tabId: requireTabId('tab-b') };
        await settle();
        expect(host.querySelector('textarea')?.value).toBe('');
        await draft(host, 'Draft for tab B');
        // Switching back to tab A restores tab A's draft intact.
        props.activeTabId = 'tab-a';
        props.chatScope = { ...scope, tabId: requireTabId('tab-a') };
        await settle();
        expect(host.querySelector('textarea')?.value).toBe('Typed before discovery finished');
        // Replacing the document in the SAME tab clears that tab's old draft.
        props.chatScope = { ...scope, key: 'c', title: 'c.pdf', tabId: requireTabId('tab-a') };
        await settle();
        expect(host.querySelector('textarea')?.value).toBe('');
    });

    it('retains the committed document and draft through a pending scope handoff', async () => {
        current.chat = chat([item('answer', 'assistant', 'Existing answer')]);
        const props = reactive({
            chatScope: scope,
            isChatScopePending: false,
        });
        const host = mount(AgentAssistantPanel, props);
        await settle();
        await draft(host, 'Keep this draft');
        props.isChatScopePending = true;
        await settle();
        expect(host.textContent).toContain('Existing answer');
        expect(host.querySelector('textarea')?.value).toBe('Keep this draft');
        expect(host.querySelector('.composer-send')?.getAttribute('aria-label')).toBe('assistant.documentPending');
        props.isChatScopePending = false;
        await settle();
        expect(host.querySelector('textarea')?.value).toBe('Keep this draft');
    });

    it('never leaks the previous tab scope or header into another pending tab and preserves background stream updates', async () => {
        api.getAssistantState.mockImplementation(async (request?: { scope?: IAgentAssistantChatScope | null }) => {
            const reqScope = request?.scope ?? null;
            return createAssistantState({
                chat: reqScope
                    ? {
                          sessionKey: `codex:${reqScope.key}`,
                          scope: reqScope,
                          instanceId: 'codex',
                          model: 'gpt-5',
                          items: [],
                          turn: null,
                      }
                    : null,
            });
        });
        const props = reactive<{
            activeTabId: string;
            activeDocumentName: string;
            chatScope: IAgentAssistantChatScope | null;
            isChatScopePending: boolean;
        }>({
            activeTabId: 'tab-a',
            activeDocumentName: 'a.pdf',
            chatScope: { ...scope, key: 'a', title: 'a.pdf', tabId: requireTabId('tab-a') },
            isChatScopePending: false,
        });
        const host = mount(AgentAssistantPanel, props);
        await settle();

        // Switch to tab-b while tab-b is still opening: header and scope must not show tab-a.
        props.activeTabId = 'tab-b';
        props.activeDocumentName = 'b.pdf';
        props.chatScope = null;
        props.isChatScopePending = true;
        await settle();
        expect(host.querySelector('.agent-assistant-title')?.textContent).toBe('b.pdf');
        expect(host.textContent).not.toContain('a.pdf');

        // Tab-b finishes opening, while tab-a streams an assistant answer in the background.
        props.chatScope = { ...scope, key: 'b', title: 'b.pdf', tabId: requireTabId('tab-b') };
        props.isChatScopePending = false;
        await settle();
        listener({
            type: 'item',
            tabId: requireTabId('tab-a'),
            sessionKey: 'codex:a',
            item: item('bg-answer', 'assistant', 'Finished bookmarking A'),
        });
        await settle();
        expect(host.textContent).not.toContain('Finished bookmarking A');

        // Switching back to tab-a displays the background streamed answer immediately.
        api.getAssistantState.mockResolvedValueOnce(
            createAssistantState({
                chat: {
                    ...chat([item('bg-answer', 'assistant', 'Finished bookmarking A')]),
                    sessionKey: 'codex:a',
                    scope: { ...scope, key: 'a', title: 'a.pdf', tabId: requireTabId('tab-a') },
                },
            }),
        );
        props.activeTabId = 'tab-a';
        props.activeDocumentName = 'a.pdf';
        props.chatScope = { ...scope, key: 'a', title: 'a.pdf', tabId: requireTabId('tab-a') };
        await settle();
        expect(host.textContent).toContain('Finished bookmarking A');
    });

    it('drops stale snapshots after switching scope', async () => {
        const first = Promise.withResolvers<IAssistantState>();
        api.getAssistantState.mockReturnValueOnce(first.promise);
        const props = reactive({ chatScope: scope });
        const host = mount(AgentAssistantPanel, props);
        props.chatScope = {
            ...scope,
            key: 'b',
        };
        current.chat = {
            ...chat([item('b', 'assistant', 'New document')]),
            scope: props.chatScope,
            sessionKey: 'codex:b',
        };
        await settle();
        first.resolve(createAssistantState({ chat: chat([item('a', 'assistant', 'STALE')]) }));
        await settle();
        expect(host.textContent).not.toContain('STALE');
        expect(host.textContent).toContain('New document');
    });
});

describe('composer keyboard and picker', () => {
    it('handles IME, Shift+Enter and ordinary Enter without disabling draft editing during work', async () => {
        const submit = vi.fn();
        const host = mount(AssistantComposer, {
            modelValue: 'Hello',
            images: [],
            instances: current.instances,
            selection,
            sendDisabledReason: '',
            running: true,
            interrupting: false,
            hasDocument: true,
            error: '',
            onSubmit: submit,
        });
        const input = host.querySelector('textarea');
        input?.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Enter',
                isComposing: true,
            }),
        );
        input?.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Enter',
                shiftKey: true,
            }),
        );
        input?.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Enter',
                keyCode: 229,
            }),
        );
        expect(submit).not.toHaveBeenCalled();
        input?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
        expect(submit).toHaveBeenCalledOnce();
        expect(input?.disabled).toBe(false);
    });
});

describe('timeline presentation and following', () => {
    it('groups only contiguous work within one turn and preserves interrupted text', async () => {
        const items = [
            item('user', 'user', 'Question'),
            item('think', 'reasoning', 'Reasoning'),
            item('tool', 'tool', '', {
                toolName: 'read_page',
                toolDetail: 'Page two',
            }),
            item('answer', 'assistant', '**Partial**', { status: 'interrupted' }),
            item('tool2', 'tool', '', { toolName: 'search' }),
        ];
        const host = mount(AssistantTimeline, {
            sessionKey: 'codex:a',
            items,
            turn: null,
            running: false,
            hasDocument: true,
            error: '',
            retryable: false,
            copyIcon: () => 'i-ph-copy',
            copyLabel: () => 'Copy',
            copiedId: null,
        });
        expect(host.querySelectorAll('.work-group')).toHaveLength(2);
        expect(host.querySelector('strong')?.textContent).toBe('Partial');
        expect(host.textContent).toContain('assistant.interrupted');
        expect(host.querySelector('.work-group')?.hasAttribute('open')).toBe(false);
        expect(host.textContent).toContain('Page two');
    });
});

it('#1608 reports a failed assistant preference write after a model choice', async () => {
    const messages: string[] = [];
    api.reportRuntimeError.mockImplementation((presentation: { title: string; description?: string }) => {
        messages.push([presentation.title, presentation.description].filter(Boolean).join(' '));
    });
    current.instances[0] = createAssistantInstance({
        models: [
            { id: 'gpt', label: 'GPT' },
            { id: 'other', label: 'Other model' },
        ],
        defaultModel: 'gpt',
    });
    const host = mount();
    await settle();
    const write = vi.spyOn(localStorage, 'setItem').mockImplementation(() => {
        throw new DOMException('Assistant preference quota exceeded', 'QuotaExceededError');
    });
    try {
        await pickModel(host, 'Other model');
        expect(host.querySelector('.picker-trigger')?.textContent).toContain('Other model');
        expect(messages.join(' ')).toMatch(/preference|saved|storage|quota/i);
    } finally {
        write.mockRestore();
    }
});
function texts(host: HTMLElement, selector: string) {
    return [...host.querySelectorAll(selector)].map((node) => node.textContent ?? '');
}

describe('failed replies, provider status and presets', () => {
    it('offers Change model instead of Retry when the model cannot run, and opens the picker', async () => {
        current.chat = chat([
            item('user', 'user', 'Add bookmarks'),
            item('failure', 'system', '', {
                status: 'failed',
                errorEnvelope: envelope('The model is not supported with this account.', false, 'MODEL_UNAVAILABLE'),
            }),
        ]);
        const host = mount();
        await settle();
        expect(host.querySelector('.timeline-error')?.textContent).toContain('The model is not supported with this account.');
        expect(host.querySelector('.timeline-error')?.textContent).not.toContain('{');
        expect(texts(host, '.timeline-error button')).toEqual(['assistant.changeModel']);
        const popover = host.querySelector('.picker-trigger')?.parentElement;
        expect(popover?.getAttribute('data-open')).toBe('false');
        button(host, 'assistant.changeModel').click();
        await settle();
        expect(popover?.getAttribute('data-open')).toBe('true');
        expect(api.sendAssistantMessage).not.toHaveBeenCalled();
    });
});

describe('timeline viewport', () => {
    it('only intercepts plain Cmd/Ctrl+C for selected assistant text, ignoring Shift+Cmd+C and Ctrl+Cmd+C', async () => {
        current = createAssistantState({ chat: chat([item('answer', 'assistant', 'Selectable assistant text')]) });
        const write = vi.fn(async () => {});
        const execCommand = vi.fn(() => true);
        const previousClipboard = Object.getOwnPropertyDescriptor(window.navigator, 'clipboard');
        const previousExecCommand = Object.getOwnPropertyDescriptor(document, 'execCommand');
        Object.defineProperty(window.navigator, 'clipboard', {
            configurable: true,
            value: { write },
        });
        Object.defineProperty(document, 'execCommand', {
            configurable: true,
            value: execCommand,
        });
        const host = mount();
        await settle();
        try {
            const message = host.querySelector('.assistant-message')!;
            const range = document.createRange();
            range.selectNodeContents(message);
            const selectionObj = document.getSelection();
            selectionObj?.removeAllRanges();
            selectionObj?.addRange(range);

            for (const init of [
                { key: 'C', code: 'KeyC', metaKey: true, shiftKey: true },
                { key: 'C', code: 'KeyC', ctrlKey: true, shiftKey: true },
                { key: 'c', code: 'KeyC', ctrlKey: true, metaKey: true },
                { key: 'c', code: 'KeyC', metaKey: true, altKey: true },
            ]) {
                const event = new KeyboardEvent('keydown', { ...init, bubbles: true, cancelable: true });
                message.dispatchEvent(event);
                expect(event.defaultPrevented, JSON.stringify(init)).toBe(false);
            }
            expect(write).not.toHaveBeenCalled();
            expect(execCommand).not.toHaveBeenCalled();

            const copyEvent = new KeyboardEvent('keydown', {
                key: 'c',
                code: 'KeyC',
                metaKey: true,
                bubbles: true,
                cancelable: true,
            });
            message.dispatchEvent(copyEvent);
            expect(copyEvent.defaultPrevented).toBe(true);
            await settle();
            expect(write.mock.calls.length + execCommand.mock.calls.length).toBeGreaterThan(0);
        } finally {
            document.getSelection()?.removeAllRanges();
            if (previousClipboard) {
                Object.defineProperty(window.navigator, 'clipboard', previousClipboard);
            } else {
                Reflect.deleteProperty(window.navigator, 'clipboard');
            }
            if (previousExecCommand) {
                Object.defineProperty(document, 'execCommand', previousExecCommand);
            } else {
                Reflect.deleteProperty(document, 'execCommand');
            }
        }
    });

    it('clears model selection instead of falling back to hidden models when all models on a provider are hidden', async () => {
        const { resolveAssistantSelection } = await import('@app/modules/agent-panel/utils/assistantSelectionPreference');
        const codexHidden = createAssistantInstance({
            id: 'codex',
            models: [
                { id: 'gpt-6', label: 'GPT-6' },
                { id: 'gpt-6-mini', label: 'GPT-6 Mini' },
            ],
            hiddenModels: ['gpt-6', 'gpt-6-mini'],
            defaultModel: null,
        });
        const claudeVisible = createAssistantInstance({
            id: 'claude',
            driver: 'claude',
            models: [{ id: 'sonnet', label: 'Sonnet' }],
            defaultModel: 'sonnet',
        });
        // Explicit selection on codex with all models hidden clears model instead of picking a hidden model.
        expect(
            resolveAssistantSelection(
                { instanceId: 'codex', model: 'gpt-6', effort: 'medium', speedMode: 'standard' },
                [codexHidden, claudeVisible],
                null,
            ),
        ).toMatchObject({ instanceId: 'codex', model: '' });
        // Unspecified selection prefers the provider that has visible models.
        expect(resolveAssistantSelection(null, [codexHidden, claudeVisible], null)).toMatchObject({
            instanceId: 'claude',
            model: 'sonnet',
        });
    });

    it('renders transport and HTTP retry progress on the active turn indicator', async () => {
        const host = mount();
        await settle();
        listener({
            type: 'turn',
            sessionKey: 'codex:a',
            turn: {
                id: 'turn-retry',
                phase: 'thinking',
                startedAtMs: Date.now(),
                usage: null,
                retry: {
                    attempt: 2,
                    maxRetries: 10,
                    delayMs: 4000,
                    errorStatus: null,
                    error: 'unknown',
                },
            },
        });
        await settle();
        expect(host.querySelector('.timeline-working')?.textContent).toContain('assistant.retryingConnection{"attempt":2,"max":10}');

        listener({
            type: 'turn',
            sessionKey: 'codex:a',
            turn: {
                id: 'turn-retry',
                phase: 'thinking',
                startedAtMs: Date.now(),
                usage: null,
                retry: {
                    attempt: 3,
                    maxRetries: 10,
                    delayMs: 8000,
                    errorStatus: 503,
                    error: 'overloaded',
                },
            },
        });
        await settle();
        expect(host.querySelector('.timeline-working')?.textContent).toContain(
            'assistant.retryingStatus{"status":503,"attempt":3,"max":10}',
        );
    });
});
