// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import { requirePageIndex } from '@contracts/pageNumbers';
import type { IAnnotationPropertyUpdate, IAnnotationSettings, TAnnotationCommentsStatus, TAnnotationTool } from '@app/types/annotations';
import {
    asAnnotationId,
    type AnnotationEntity,
    type ITextBoxEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import AppSlider from '@app/components/AppSlider.vue';
import PdfAnnotationsPanel from '@app/modules/pdf-viewer/components/PdfAnnotationsPanel.vue';

vi.mock('@app/composables/useSettings', () => ({ useSettings: () => ({ settings: { authorName: null } }) }));
const penTabletMode = vi.hoisted(() => ({
    enabled: { value: false },
    setEnabled: vi.fn(),
}));
vi.mock('@app/composables/usePenTabletMode', () => ({ usePenTabletMode: () => penTabletMode }));
vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));
vi.mock('@app/modules/pdf-viewer/components/PdfAnnotationCommentsList.vue', () => ({ default: { render: () => null } }));

const TooltipStub = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('span', slots.default?.()),
});
const ButtonStub = defineComponent({
    setup:
        (_props, { attrs }) =>
        () =>
            h('button', {
                ...attrs,
                type: 'button',
            }),
});
const InputStub = defineComponent({
    setup:
        (_props, { attrs }) =>
        () =>
            h('input', attrs),
});
const IconStub = defineComponent({ setup: () => () => h('span') });

function textBox(overrides: Partial<ITextBoxEntity> = {}): ITextBoxEntity {
    return {
        kind: 'text-box',
        identity: { id: asAnnotationId('selected-text') },
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: 0,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author: null,
        text: 'Selected text',
        rect: {
            left: 0.1,
            top: 0.2,
            width: 0.3,
            height: 0.1,
        },
        rotation: 0,
        fontSize: 14,
        color: '#123456',
        ...overrides,
    };
}

interface IHarnessState {
    commentsStatus: TAnnotationCommentsStatus;
    isVisible: boolean;
    tool: TAnnotationTool;
    selectedAnnotations: AnnotationEntity[];
}

const activeUnmounts = new Set<() => void>();

function mountPanel() {
    const state = reactive<IHarnessState>({
        commentsStatus: 'ready',
        isVisible: true,
        tool: 'select',
        selectedAnnotations: [textBox()],
    });
    const settingUpdates: unknown[] = [];
    const propertyUpdates: IAnnotationPropertyUpdate[] = [];
    const tools: TAnnotationTool[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfAnnotationsPanel, {
                    ...state,
                    keepActive: false,
                    settings: { ...DEFAULT_ANNOTATION_SETTINGS } satisfies IAnnotationSettings,
                    comments: [],
                    onSetTool: (tool: TAnnotationTool) => {
                        tools.push(tool);
                        state.tool = tool;
                    },
                    onUpdateSetting: (update: unknown) => settingUpdates.push(update),
                    onUpdateProperties: (update: IAnnotationPropertyUpdate) => propertyUpdates.push(update),
                }),
        }),
    );
    app.component('AppTooltip', TooltipStub);
    app.component('AppSlider', AppSlider);
    app.component('AppButton', ButtonStub);
    app.component('AppCheckbox', InputStub);
    app.component('AppIcon', IconStub);
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return {
        host,
        state,
        tools,
        settingUpdates,
        propertyUpdates,
    };
}

function inspector(host: HTMLElement) {
    return host.querySelector<HTMLElement>('[data-annotation-inspector]');
}

afterEach(() => {
    penTabletMode.enabled.value = false;
    penTabletMode.setEnabled.mockClear();
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

describe('PdfAnnotationsPanel inline inspector', () => {
    it('offers all drawing tools and returns to the selected item when a creation tool is toggled off', async () => {
        const { host, tools } = mountPanel();
        const buttons = [...host.querySelectorAll<HTMLButtonElement>('[role="group"][aria-label="annotations.annotations"] button')];
        expect(buttons.map((button) => button.getAttribute('aria-label'))).toEqual([
            'annotations.select',
            'annotations.draw',
            'annotations.text',
            'annotations.createNotes',
            'annotations.highlight',
            'annotations.underline',
            'annotations.strikethrough',
            'annotations.squiggly',
            'annotations.rectangle',
            'annotations.circle',
            'annotations.line',
            'annotations.arrow',
        ]);
        const highlight = buttons.find((button) => button.getAttribute('aria-label') === 'annotations.highlight')!;
        highlight.click();
        await nextTick();
        expect(highlight.getAttribute('aria-pressed')).toBe('true');
        expect(inspector(host)?.dataset.target).toBe('defaults');
        highlight.click();
        await nextTick();
        expect(highlight.getAttribute('aria-pressed')).toBe('false');
        expect(tools).toEqual(['highlight', 'select']);
        expect(inspector(host)?.dataset.target).toBe('selection');
    });

    it('keeps the repeat control in place but disables it for one-shot notes', async () => {
        const { host, state } = mountPanel();
        expect(host.querySelector<HTMLInputElement>('.annotation-tool-options input')?.disabled).toBe(false);
        state.tool = 'note';
        await nextTick();
        expect(host.querySelector<HTMLInputElement>('.annotation-tool-options input')?.disabled).toBe(true);
        state.tool = 'draw';
        await nextTick();
        expect(host.querySelector<HTMLInputElement>('.annotation-tool-options input')?.disabled).toBe(false);
    });
    it('shows the repeat control on and locked in pen tablet mode, which the next control turns off', async () => {
        penTabletMode.enabled.value = true;
        const { host } = mountPanel();
        const [keepActive, penMode] = host.querySelectorAll<HTMLInputElement>('.annotation-tool-options input');
        expect(keepActive?.getAttribute('model-value')).toBe('true');
        expect(keepActive?.disabled).toBe(true);
        expect(penMode?.dataset.testid).toBe('annotation-pen-tablet-mode');
        expect(penMode?.getAttribute('model-value')).toBe('true');
    });
    it('edits defaults while a creation tool is armed even with an existing selection', async () => {
        const { host, state, settingUpdates, propertyUpdates } = mountPanel();
        state.tool = 'text';
        await nextTick();
        expect(inspector(host)?.dataset.target).toBe('defaults');
        expect(host.querySelector('.style-label')?.textContent).toContain(String(DEFAULT_ANNOTATION_SETTINGS.textSize));
        host.querySelector<HTMLButtonElement>('button[aria-label="annotations.increaseWidth"]')?.click();
        expect(settingUpdates).toEqual([
            {
                key: 'textSize',
                value: DEFAULT_ANNOTATION_SETTINGS.textSize + 1,
            },
        ]);
        expect(propertyUpdates).toEqual([]);
    });
});

/**
 * A DOM environment lays nothing out, so the short-pane contract is read from
 * the declarations that make it: the rule bodies of the panel's own styles.
 */
function readRule(path: string, selector: string) {
    const source = readFileSync(path, 'utf8');
    const style = source.slice(source.indexOf('<style'));
    const match = new RegExp(`\\n${selector.replace('.', '\\.')} \\{([^}]*)\\}`, 'u').exec(style);
    if (!match?.[1]) {
        throw new Error(`Missing ${selector} rule in ${path}`);
    }
    return match[1].replace(/\/\*[\s\S]*?\*\//gu, '');
}

describe('PdfAnnotationsPanel in a short pane', () => {
    const panelPath = 'app/modules/pdf-viewer/components/PdfAnnotationsPanel.vue';
    const listPath = 'app/modules/pdf-viewer/components/PdfAnnotationCommentsList.vue';

    // About 245 px with a tool armed and annotation search open, the list's
    // one-card floor took everything and the inspector scroller collapsed to 0.
    it('reserves an inspector row, lets the list shrink, and scrolls the panel below both floors', () => {
        expect(readRule(panelPath, '.annotation-properties-inline')).toMatch(/min-height: var\(--app-annotation-inspector-min-height\);/u);
        expect(readRule(panelPath, '.annotation-properties-inline')).toMatch(/100% - var\(--app-annotation-list-reserve-height\)/u);
        expect(readRule(listPath, '.notes-list')).toMatch(/min-height: var\(--app-annotation-list-min-height\);/u);
        expect(readRule(panelPath, '.notes-panel')).toMatch(/overflow: hidden auto;/u);
        // While the panel scrolls, the inspector stays on screen and focus
        // scrolling keeps list rows above it.
        expect(readRule(panelPath, '.annotation-properties-inline')).toMatch(/position: sticky;\s+bottom: 0;/u);
        expect(readRule(panelPath, '.notes-panel')).toMatch(
            /scroll-padding-block-end: calc\(var\(--app-annotation-inspector-min-height\)/u,
        );
        const { host } = mountPanel();
        expect(host.querySelector('.notes-panel')?.classList.contains('app-scrollbar')).toBe(true);
        expect(inspector(host)).not.toBeNull();
    });
});
