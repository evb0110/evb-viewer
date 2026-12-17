// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type Component } from 'vue';
import type { IAssistantItem, IAssistantSelection, IAssistantTurn } from '@contracts/assistant';
import { requireIsoTimestamp } from '@contracts/timestamps';
import { createAssistantInstance } from '@tests/helpers/createAgentAssistantStatus';
import AssistantModelPickerContent from '@app/modules/agent-panel/components/AssistantModelPickerContent.vue';
import AssistantProviderModelPicker from '@app/modules/agent-panel/components/AssistantProviderModelPicker.vue';
import AssistantTimeline from '@app/modules/agent-panel/components/AssistantTimeline.vue';

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

// The body of one top-level rule, exactly as written in an SFC style block.
function cssRule(file: string, selector: string) {
    const source = readFileSync(file, 'utf8');
    const start = source.indexOf(`\n${selector} {\n`);
    expect(start, `${selector} in ${file}`).toBeGreaterThan(-1);
    return source.slice(start, source.indexOf('\n}', start + 1));
}

const Button = defineComponent({
    inheritAttrs: false,
    props: { label: String, icon: String },
    setup:
        (props, { attrs }) =>
        () =>
            h('button', { ...attrs, type: 'button', 'data-icon': props.icon }, props.label),
});
const Slot = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('div', [slots.default?.(), slots.content?.()]),
});

const unmounts: Array<() => void> = [];
afterEach(() => {
    unmounts.splice(0).forEach((unmount) => unmount());
    vi.unstubAllGlobals();
});

function mount(component: Component, props: () => Record<string, unknown>) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(defineComponent({ setup: () => () => h(component, props()) }));
    app.component('AppButton', Button);
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.component('AppTooltip', Slot);
    app.component('AppPopover', Slot);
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

const instances = [
    createAssistantInstance({
        models: [
            { id: 'gpt', label: 'GPT', serviceTiers: [{ id: 'priority', label: 'Fast' }] },
            { id: 'gpt-mini', label: 'GPT Mini' },
        ],
    }),
    createAssistantInstance({ id: 'claude', driver: 'claude', label: 'Claude', models: [{ id: 'sonnet', label: 'Sonnet' }] }),
];

describe('UI-29 the upward model picker keeps one block size', () => {
    it('reserves the footer whether or not the selected model offers Fast', async () => {
        const selection = ref<IAssistantSelection>({ instanceId: 'codex', model: 'gpt-mini', effort: '', speedMode: 'standard' });
        const host = mount(AssistantProviderModelPicker, () => ({ instances, selection: selection.value }));
        await settle();
        const footer = host.querySelector('[data-model-picker-footer]');
        expect(footer).not.toBeNull();
        expect(footer?.querySelector('[role="radiogroup"]')).toBeNull();

        selection.value = { ...selection.value, model: 'gpt' };
        await settle();
        expect(host.querySelector('[data-model-picker-footer]')).toBe(footer);
        expect(footer?.querySelector('[role="radiogroup"]')?.getAttribute('aria-label')).toBe('assistant.speedMode');
    });

    it('sizes the popover as body plus footer, clamped by the available height', () => {
        const picker = 'app/modules/agent-panel/components/AssistantProviderModelPicker.vue';
        const shell = cssRule(picker, '.model-picker');
        expect(shell).toContain('calc(var(--picker-body-height) + var(--app-assistant-picker-footer-height))');
        expect(shell).toContain('var(--reka-popover-content-available-height, 100dvh)');
        expect(cssRule(picker, '.picker-footer')).toContain('height: var(--app-assistant-picker-footer-height);');
        expect(shell).toMatch(/\n\s+--app-assistant-picker-footer-height:/u);
    });
});

describe('UI-30 the image preview centres a portrait image', () => {
    it('centres the preview image inside its figure', () => {
        const rule = cssRule('app/modules/agent-panel/components/AgentAssistantPanel.vue', '.assistant-image-overlay img');
        expect(rule).toContain('display: block;');
        expect(rule).toContain('margin-inline: auto;');
    });
});

describe('UI-70 the picker rail keeps its footprint during search', () => {
    it('keeps keyboard picks aligned with visible models as legacy rows expand and search reorders results', async () => {
        const onPick = vi.fn();
        const provider = createAssistantInstance({
            hiddenModels: ['hidden'],
            models: [
                { id: 'old', label: 'Alpha', isLegacy: true },
                { id: 'hidden', label: 'Alpha Hidden' },
                { id: 'new', label: 'Alpha Plus' },
            ],
        });
        const empty = createAssistantInstance({ id: 'empty', models: [] });
        const host = mount(AssistantModelPickerContent, () => ({ instances: [empty, provider], selection: null, onPick }));
        const labels = () => [...host.querySelectorAll('.row-name')].map((node) => node.textContent);
        const jump = (code: string) => window.dispatchEvent(new KeyboardEvent('keydown', { code, ctrlKey: true, cancelable: true }));
        await settle();
        expect(labels()).toEqual(['Alpha Plus']);
        jump('Digit2');
        expect(onPick).not.toHaveBeenCalled();
        host.querySelector<HTMLElement>('.is-more')!.click();
        await nextTick();
        expect(labels()).toEqual(['Alpha Plus', 'Alpha']);
        jump('Digit2');
        expect(onPick).toHaveBeenCalledWith('codex', 'old');

        const input = host.querySelector<HTMLInputElement>('.search-input')!;
        input.value = ' ALPHA ';
        input.dispatchEvent(new Event('input'));
        await nextTick();
        expect(labels()).toEqual(['Alpha', 'Alpha Plus']);
        jump('Digit2');
        expect(onPick).toHaveBeenLastCalledWith('codex', 'new');
    });

    it('keeps the rail with no tab pressed while searching, and a rail tab returns to its list', async () => {
        const host = mount(AssistantModelPickerContent, () => ({
            instances,
            selection: { instanceId: 'codex', model: 'gpt', effort: '', speedMode: 'standard' },
        }));
        await settle();
        const rail = host.querySelector('.picker-rail');
        const column = host.querySelector('.picker-list-column');
        expect(host.querySelector('[data-rail-tab="codex"]')?.getAttribute('aria-pressed')).toBe('true');

        const search = host.querySelector<HTMLInputElement>('.search-input')!;
        search.value = 's';
        search.dispatchEvent(new Event('input'));
        await settle();
        expect(host.querySelector('.picker-rail')).toBe(rail);
        expect(rail?.classList).toContain('is-searching');
        expect(column?.classList).toContain('has-rail');
        expect(host.querySelectorAll('[data-rail-tab][aria-pressed="true"]')).toHaveLength(0);
        expect(host.querySelector('.rail-indicator')).toBeNull();
        expect([...host.querySelectorAll('.row-name')].map((node) => node.textContent)).toContain('Sonnet');

        host.querySelector<HTMLButtonElement>('[data-rail-tab="claude"]')!.click();
        await settle();
        expect(search.value).toBe('');
        expect(host.querySelector('[data-rail-tab="claude"]')?.getAttribute('aria-pressed')).toBe('true');
        expect([...host.querySelectorAll('.row-name')].map((node) => node.textContent)).toEqual(['Sonnet']);
    });
});

describe('assistant timeline', () => {
    function stubViewport(viewport: HTMLElement, size: { scrollHeight: number; clientHeight: number }) {
        let top = 0;
        Object.defineProperties(viewport, {
            scrollHeight: { configurable: true, get: () => size.scrollHeight },
            clientHeight: { configurable: true, get: () => size.clientHeight },
            scrollTop: {
                configurable: true,
                get: () => top,
                set: (value: number) => {
                    top = Math.max(0, Math.min(value, size.scrollHeight - size.clientHeight));
                },
            },
        });
    }

    function mountTimeline(items: IAssistantItem[], copiedId = ref<string | null>(null)) {
        const copied = vi.fn((id: string) => {
            copiedId.value = id;
        });
        const host = mount(AssistantTimeline, () => ({
            sessionKey: 'codex:a',
            items,
            turn: null,
            running: false,
            hasDocument: true,
            copyIcon: () => 'i-ph-copy',
            copyLabel: () => 'Copy',
            copiedId: copiedId.value,
            onCopy: copied,
        }));
        return { host, copied };
    }

    it('UI-71 stays following after a disclosure when everything still fits', async () => {
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            queueMicrotask(() => callback(0));
            return 0;
        });
        const { host } = mountTimeline([item('user', 'user', 'Question'), item('tool', 'tool', '', { toolName: 'read_page' })]);
        await settle();
        const size = { scrollHeight: 400, clientHeight: 400 };
        stubViewport(host.querySelector<HTMLElement>('.assistant-timeline')!, size);

        host.querySelector<HTMLElement>('.work-summary')!.click();
        await settle();
        expect(host.querySelector('.scroll-to-end')).toBeNull();

        // The opened entries now reach below the view: following releases and offers Scroll to end.
        size.scrollHeight = 900;
        host.querySelector<HTMLElement>('.work-summary')!.click();
        await settle();
        expect(host.querySelector('.scroll-to-end')).not.toBeNull();
    });

    it('UI-71 cancels a pending disclosure check when a new user message explicitly follows to the end', async () => {
        const frames: FrameRequestCallback[] = [];
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            frames.push(callback);
            return frames.length;
        });
        vi.stubGlobal('cancelAnimationFrame', (id: number) => {
            if (id >= 1 && id <= frames.length) {
                frames[id - 1] = () => undefined;
            }
        });
        const timelineItems = ref<IAssistantItem[]>([
            item('user-1', 'user', 'Question'),
            item('tool-1', 'tool', '', { toolName: 'read_page' }),
        ]);
        const host = mount(AssistantTimeline, () => ({
            sessionKey: 'codex:a',
            items: timelineItems.value,
            turn: null,
            running: false,
            hasDocument: true,
            copyIcon: () => 'i-ph-copy',
            copyLabel: () => 'Copy',
            copiedId: null,
        }));
        await settle();
        const viewport = host.querySelector<HTMLElement>('.assistant-timeline')!;
        const size = { scrollHeight: 400, clientHeight: 400 };
        stubViewport(viewport, size);

        // Clicking the disclosure schedules a follow-check on the next animation frame.
        host.querySelector<HTMLElement>('.work-summary')!.click();
        expect(frames).toHaveLength(1);

        // Before that frame runs, a new user message arrives and grows the timeline below the viewport.
        size.scrollHeight = 900;
        timelineItems.value = [...timelineItems.value, item('user-2', 'user', 'Follow-up', { turnId: 'turn-2' })];
        await settle();
        for (const frame of frames.splice(0)) {
            frame(0);
        }
        await settle();

        expect(host.querySelector('.scroll-to-end')).toBeNull();
        expect(viewport.scrollTop).toBe(500);
    });

    it('UI-73 swaps the icon and name of the same code-block Copy button once copied', async () => {
        const fence = 'Run:\n\n```sh\nls -la\n```';
        const { host, copied } = mountTimeline([
            item('answer', 'assistant', fence),
            item('think', 'reasoning', fence, { turnId: 'turn-2' }),
        ]);
        await settle();
        const codeButtons = () => [...host.querySelectorAll<HTMLButtonElement>('.markdown-code-header button')];
        const [messageButton, reasoningButton] = codeButtons();
        expect(messageButton?.getAttribute('aria-label')).toBe('assistant.copyCode');
        expect(messageButton?.dataset.icon).toBe('i-ph-copy');

        messageButton!.click();
        await settle();
        expect(copied).toHaveBeenLastCalledWith('answer:code-0', 'ls -la');
        expect(codeButtons()[0]).toBe(messageButton);
        expect(messageButton?.getAttribute('aria-label')).toBe('assistant.copyMessageCopied');
        expect(messageButton?.dataset.icon).toBe('i-ph-check');
        expect(reasoningButton?.dataset.icon).toBe('i-ph-copy');

        reasoningButton!.click();
        await settle();
        expect(copied).toHaveBeenLastCalledWith('think:code-0', 'ls -la');
        expect(reasoningButton?.dataset.icon).toBe('i-ph-check');
        expect(messageButton?.dataset.icon).toBe('i-ph-copy');
    });

    it('skips synchronous layout measurements on streamed text deltas and still anchors new user messages', async () => {
        const history: IAssistantItem[] = Array.from({ length: 998 }, (_, index) =>
            item(`notice-${index}`, 'system', `Step ${index}`, { turnId: `turn-${Math.floor(index / 50)}` }),
        );
        const timelineItems = ref<IAssistantItem[]>(history);
        const turn = ref<IAssistantTurn | null>(null);
        const running = ref(false);
        const host = mount(AssistantTimeline, () => ({
            sessionKey: 'codex:a',
            items: timelineItems.value,
            turn: turn.value,
            running: running.value,
            hasDocument: true,
            copyIcon: () => 'i-ph-copy',
            copyLabel: () => 'Copy',
            copiedId: null,
        }));
        await settle();

        const viewport = host.querySelector<HTMLElement>('.assistant-timeline')!;
        const content = host.querySelector<HTMLElement>('.timeline-content')!;
        const size = { scrollHeight: 1600, clientHeight: 400 };
        stubViewport(viewport, size);

        // Anchor an active turn with a streaming reply so anchorId is active before text chunks arrive (1,000 items total).
        running.value = true;
        turn.value = { id: 'turn-active', phase: 'streaming', startedAtMs: 0, usage: null };
        timelineItems.value.push(item('user-active', 'user', 'Active question', { turnId: 'turn-active' }));
        await settle();
        timelineItems.value.push(item('reply-active', 'assistant', 'Start', { turnId: 'turn-active', status: 'streaming' }));
        await settle();
        expect(timelineItems.value).toHaveLength(1000);

        const rectSpy = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
            if (this === viewport) {
                return DOMRect.fromRect({ x: 0, y: 0, width: 320, height: 400 });
            }
            if (this === content) {
                return DOMRect.fromRect({ x: 0, y: 0, width: 320, height: 1600 });
            }
            if (this instanceof HTMLElement && this.dataset.rowId === 'user-next') {
                return DOMRect.fromRect({ x: 0, y: 1450, width: 320, height: 40 });
            }
            return DOMRect.fromRect({ x: 0, y: 1200, width: 320, height: 40 });
        });

        try {
            const streamingReply = timelineItems.value.at(-1)!;
            for (let step = 0; step < 50; step++) {
                streamingReply.text += ` token-${step}`;
                await nextTick();
            }

            expect(rectSpy).not.toHaveBeenCalled();
            expect(host.querySelector('[data-row-id="reply-active"]')?.textContent).toContain('token-49');

            // Scroll up to release following, then append a new user item and verify anchor/following still runs.
            viewport.scrollTop = 600;
            viewport.dispatchEvent(new Event('scroll'));
            await nextTick();
            expect(host.querySelector('.scroll-to-end')).not.toBeNull();

            turn.value = { id: 'turn-next', phase: 'thinking', startedAtMs: 0, usage: null };
            timelineItems.value.push(item('user-next', 'user', 'Next question', { turnId: 'turn-next' }));
            await settle();

            expect(rectSpy).toHaveBeenCalled();
            expect(host.querySelector<HTMLElement>('.timeline-anchor-space')?.style.height).toBe('250px');
            expect(host.querySelector('.scroll-to-end')).toBeNull();
            expect(viewport.scrollTop).toBe(1200);
        } finally {
            rectSpy.mockRestore();
        }
    });
});
