// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, nextTick, defineComponent, h, reactive } from 'vue';
import { requirePageIndex } from '@contracts/pageNumbers';
import type { IAnnotationPropertyUpdate, IAnnotationSettings, TAnnotationTool } from '@app/types/annotations';
import {
    asAnnotationId,
    type AnnotationEntity,
    type ITextBoxEntity,
    type IShapeEntity,
    type IPlacedImageEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { ANNOTATION_COLOR_SWATCHES } from '@app/constants/pdfColors';
import AppSlider from '@app/components/AppSlider.vue';
import PdfAnnotationStyleEditor from '@app/modules/pdf-viewer/components/PdfAnnotationStyleEditor.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const TooltipStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            h('span', slots.default?.()),
});

const ButtonStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { attrs }) =>
        () =>
            h('button', {
                ...attrs,
                type: 'button',
            }),
});

const SliderStub = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: {
            type: Number,
            default: 0,
        },
        min: {
            type: Number,
            default: 0,
        },
        max: {
            type: Number,
            default: 100,
        },
        step: {
            type: Number,
            default: 1,
        },
        disabled: {
            type: Boolean,
            default: false,
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h('input', {
                ...attrs,
                'data-slider': '',
                type: 'range',
                min: props.min,
                max: props.max,
                step: props.step,
                disabled: props.disabled,
                value: String(props.modelValue),
                onInput: (event: Event) => emit('update:modelValue', Number((event.target as HTMLInputElement).value)),
            }),
});

const IconStub = defineComponent({
    props: {
        name: {
            type: String,
            default: '',
        },
    },
    setup: (props) => () => h('span', { 'data-icon': props.name }),
});

const activeUnmounts = new Set<() => void>();

interface IMountEditorOptions {
    tool?: TAnnotationTool;
    selectedAnnotations?: readonly AnnotationEntity[];
    canRotate?: (delta: -90 | 90) => boolean;
    settings?: IAnnotationSettings;
}

function mountEditor({
    tool = 'text',
    selectedAnnotations = [],
    canRotate = () => true,
    settings = { ...DEFAULT_ANNOTATION_SETTINGS },
}: IMountEditorOptions = {}) {
    const host = document.createElement('div');
    document.body.append(host);
    const updates: Array<{
        key: string;
        value: unknown;
    }> = [];
    const propertyUpdates: IAnnotationPropertyUpdate[] = [];
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfAnnotationStyleEditor, {
                    settings,
                    selectedAnnotations,
                    canRotate,
                    tool,
                    onUpdateProperties: (updates: IAnnotationPropertyUpdate) => propertyUpdates.push(updates),
                    onUpdateSetting: (payload: { key: string; value: unknown }) => updates.push(payload),
                }),
        }),
    );
    app.component('AppTooltip', TooltipStub);
    app.component('AppSlider', AppSlider);
    app.component('USlider', SliderStub);
    app.component('UButton', ButtonStub);
    app.component('UIcon', IconStub);
    app.mount(host);

    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    return {
        host,
        updates,
        propertyUpdates,
    };
}

function entityBase(id: string) {
    return {
        identity: { id: asAnnotationId(id) },
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: 0,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author: null,
    };
}

const rect = {
    left: 0.1,
    top: 0.2,
    width: 0.3,
    height: 0.1,
};

const selectedText: ITextBoxEntity = {
    ...entityBase('text'),
    kind: 'text-box',
    text: 'Text',
    rect,
    rotation: 90,
    fontSize: 18,
    color: '#ef4444',
};
const selectedShape: IShapeEntity = {
    ...entityBase('shape'),
    kind: 'shape',
    tool: 'rectangle',
    rect,
    strokeColor: '#3b82f6',
    strokeWidth: 4,
    fill: '#ef4444',
    opacity: 0.7,
};
const selectedImage: IPlacedImageEntity = {
    ...entityBase('image'),
    kind: 'placed-image',
    rect,
    rotation: 180,
    image: {
        objectNumber: 20,
        generationNumber: 0,
        byteLength: 100,
        sha256: '0'.repeat(64),
    },
};

function changeNumber(host: HTMLElement, label: string, value: string) {
    const input = host.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
    if (!input) {
        throw new Error(`Missing selected property ${label}`);
    }
    input.value = value;
    input.dispatchEvent(new Event('change', { bubbles: true }));
}

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

describe('PdfAnnotationStyleEditor', () => {
    it('restores the accepted selected font size after a rejected change', async () => {
        const { host } = mountEditor({ selectedAnnotations: [selectedText] });
        const input = host.querySelector<HTMLInputElement>('input[aria-label="annotations.textSize"]')!;
        input.value = '72';
        input.dispatchEvent(new Event('change', { bubbles: true }));
        await nextTick();
        expect(input.value).toBe(String(selectedText.fontSize));
    });

    it('emits canonical text properties without changing creation defaults', () => {
        const { host, updates, propertyUpdates } = mountEditor({
            tool: 'select',
            selectedAnnotations: [selectedText],
        });
        expect(host.querySelector<HTMLInputElement>('input[aria-label="annotations.textSize"]')?.value).toBe('18');
        host.querySelector<HTMLButtonElement>('button[aria-label="#22c55e"]')?.click();
        changeNumber(host, 'annotations.textSize', '26');
        host.querySelector<HTMLButtonElement>('[data-annotation-rotate="cw"]')?.click();
        expect(propertyUpdates).toEqual([{ color: '#22c55e' }, { fontSize: 26 }, { rotationDelta: 90 }]);
        expect(updates).toEqual([]);
    });

    it('keeps mixed orientations explicit and disables turns that cannot fit', () => {
        const { host, propertyUpdates } = mountEditor({
            selectedAnnotations: [selectedText, selectedImage],
            canRotate: (delta) => delta === -90,
        });
        expect(host.querySelector('[data-annotation-rotation-value]')?.textContent?.trim()).toBe('annotations.mixedValues');
        const clockwise = host.querySelector<HTMLButtonElement>('[data-annotation-rotate="cw"]')!;
        expect(clockwise.disabled).toBe(true);
        clockwise.click();
        expect(propertyUpdates).toEqual([]);
        host.querySelector<HTMLButtonElement>('[data-annotation-rotate="ccw"]')?.click();
        expect(propertyUpdates).toEqual([{ rotationDelta: -90 }]);
    });

    it('shows mixed values without choosing one selected object as the default', () => {
        const { host, updates, propertyUpdates } = mountEditor({
            tool: 'select',
            selectedAnnotations: [
                selectedShape,
                {
                    ...selectedShape,
                    ...entityBase('second-shape'),
                    strokeColor: '#ef4444',
                    strokeWidth: 8,
                    opacity: 0.5,
                },
            ],
        });
        for (const label of ['annotations.stroke', 'annotations.opacity']) {
            const input = host.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
            expect(input?.value).toBe('');
            expect(input?.placeholder).toBe('annotations.mixedValues');
        }
        expect(host.querySelector('button[aria-pressed="true"]')).toBeNull();
        changeNumber(host, 'annotations.stroke', '6');
        changeNumber(host, 'annotations.opacity', '45');
        expect(propertyUpdates).toEqual([{ strokeWidth: 6 }, { opacity: 0.45 }]);
        expect(updates).toEqual([]);
    });

    it('does not emit a property mutation when a mixed number field is left empty', () => {
        const { host, propertyUpdates } = mountEditor({
            tool: 'select',
            selectedAnnotations: [
                selectedShape,
                {
                    ...selectedShape,
                    ...entityBase('second-shape'),
                    strokeWidth: 8,
                },
            ],
        });
        changeNumber(host, 'annotations.stroke', '');
        expect(propertyUpdates).toEqual([]);
    });

    describe('color swatch grid', () => {
        function readSwatchCells(host: HTMLElement) {
            return [...host.querySelectorAll('.swatch-row > *')].map((cell) => {
                const swatch = cell.matches('button') ? cell : cell.querySelector('button');
                return swatch?.getAttribute('aria-label') ?? (cell.matches('[data-swatch-custom-slot]') ? 'reserved' : '?');
            });
        }

        // Underline's default color is not a preset. The custom swatch used to be
        // prepended, so picking a preset removed it and moved every swatch 28 px.
        it('keeps every preset in its cell when a preset replaces a custom color', async () => {
            const settings = reactive<IAnnotationSettings>({
                ...DEFAULT_ANNOTATION_SETTINGS,
                underlineColor: '#2563eb',
            });
            const { host, updates } = mountEditor({
                tool: 'underline',
                settings,
            });
            const before = readSwatchCells(host);
            expect(before).toEqual([...ANNOTATION_COLOR_SWATCHES, '#2563eb']);
            expect(host.querySelector('[data-swatch-custom]')?.getAttribute('aria-pressed')).toBe('true');

            host.querySelector<HTMLButtonElement>('button[aria-label="#22c55e"]')?.click();
            expect(updates).toEqual([
                {
                    key: 'underlineColor',
                    value: '#22c55e',
                },
            ]);
            settings.underlineColor = '#22c55e';
            await nextTick();

            expect(readSwatchCells(host)).toEqual([...ANNOTATION_COLOR_SWATCHES, 'reserved']);
            expect(host.querySelector('button[aria-label="#22c55e"]')?.getAttribute('aria-pressed')).toBe('true');
        });

        it("puts a selected annotation's custom color in the trailing cell", () => {
            const { host } = mountEditor({
                tool: 'select',
                selectedAnnotations: [
                    {
                        ...selectedText,
                        color: '#2563EB',
                    },
                ],
            });
            expect(readSwatchCells(host)).toEqual([...ANNOTATION_COLOR_SWATCHES, '#2563EB']);
        });

        it('keeps all 10 swatch cells on one row at default width and wraps in narrower containers', () => {
            const source = readFileSync('app/modules/pdf-viewer/components/PdfAnnotationStyleEditor.vue', 'utf8');
            const style = source.slice(source.indexOf('<style'));
            expect(style).toMatch(/container-type:\s*inline-size;/u);
            expect(style).toMatch(
                /\.swatch-row\s*\{[^}]*grid-template-columns:\s*repeat\(10,\s*minmax\(0,\s*var\(--app-annotation-color-control-size\)\)\);/u,
            );
            expect(style).toMatch(
                /@container\s*\(max-width:\s*14\.5rem\)\s*\{\s*\.swatch-row\s*\{[^}]*repeat\(auto-fill,\s*var\(--app-annotation-color-control-size\)\)/u,
            );
        });
    });

    it('edits note defaults through noteColor without emitting a selected property change', () => {
        const { host, updates, propertyUpdates } = mountEditor({ tool: 'note' });
        host.querySelector<HTMLButtonElement>('button[aria-label="#22c55e"]')?.click();
        expect(updates).toEqual([
            {
                key: 'noteColor',
                value: '#22c55e',
            },
        ]);
        expect(propertyUpdates).toEqual([]);
    });

    it('uses aligned step-button AppSlider controls for thickness and opacity with exact readouts and bounds', async () => {
        const settings = reactive<IAnnotationSettings>({
            ...DEFAULT_ANNOTATION_SETTINGS,
            inkThickness: 3,
            inkOpacity: 0.42,
        });
        const { host, updates } = mountEditor({
            tool: 'draw',
            settings,
        });

        const sliderRows = [...host.querySelectorAll('.style-row-slider')];
        expect(sliderRows).toHaveLength(2);
        for (const row of sliderRows) {
            const control = row.querySelector('.style-slider-control');
            expect(control).not.toBeNull();
            expect(control?.querySelectorAll('button.style-step-button')).toHaveLength(2);
            expect(control?.querySelector('input[data-slider]')).not.toBeNull();
        }

        const visibleLabels = sliderRows.map((row) => row.querySelector('.style-row-header > span:first-child')?.textContent?.trim());
        expect(visibleLabels).toEqual(['annotations.drawThickness', 'annotationProperties.opacity']);

        const widthSlider = host.querySelector<HTMLInputElement>('input[data-slider][aria-label="annotations.drawThickness"]');
        const opacitySlider = host.querySelector<HTMLInputElement>('input[data-slider][aria-label="annotations.opacity"]');
        expect(widthSlider).not.toBeNull();
        expect(opacitySlider).not.toBeNull();
        expect(widthSlider?.value).toBe('3');
        expect(opacitySlider?.value).toBe('42');
        expect(opacitySlider?.step).toBe('1');
        expect(host.querySelector('[data-annotation-width-value]')?.textContent?.trim()).toBe('3');
        expect(host.querySelector('[data-annotation-opacity-value]')?.textContent?.trim()).toBe('42%');

        const decreaseWidth = host.querySelector<HTMLButtonElement>('button[aria-label="annotations.decreaseWidth"]')!;
        const increaseWidth = host.querySelector<HTMLButtonElement>('button[aria-label="annotations.increaseWidth"]')!;
        const decreaseOpacity = host.querySelector<HTMLButtonElement>('button[aria-label="annotations.decreaseOpacity"]')!;
        const increaseOpacity = host.querySelector<HTMLButtonElement>('button[aria-label="annotations.increaseOpacity"]')!;
        expect(decreaseWidth.disabled).toBe(false);
        expect(increaseWidth.disabled).toBe(false);
        expect(decreaseOpacity.disabled).toBe(false);
        expect(increaseOpacity.disabled).toBe(false);

        widthSlider!.value = '5';
        widthSlider!.dispatchEvent(new Event('input', { bubbles: true }));
        opacitySlider!.value = '80';
        opacitySlider!.dispatchEvent(new Event('input', { bubbles: true }));
        decreaseOpacity.click();
        settings.inkOpacity = 0.41;
        await nextTick();
        expect(host.querySelector('[data-annotation-opacity-value]')?.textContent?.trim()).toBe('41%');
        increaseOpacity.click();

        expect(updates).toEqual([
            {
                key: 'inkThickness',
                value: 5,
            },
            {
                key: 'inkOpacity',
                value: 0.8,
            },
            {
                key: 'inkOpacity',
                value: 0.41,
            },
            {
                key: 'inkOpacity',
                value: 0.42,
            },
        ]);

        settings.inkOpacity = 0.01;
        settings.inkThickness = 1;
        await nextTick();
        expect(host.querySelector('[data-annotation-opacity-value]')?.textContent?.trim()).toBe('1%');
        expect(decreaseWidth.disabled).toBe(true);
        expect(increaseWidth.disabled).toBe(false);
        expect(decreaseOpacity.disabled).toBe(false);

        updates.length = 0;
        decreaseWidth.click();
        decreaseOpacity.click();
        expect(updates).toEqual([
            {
                key: 'inkOpacity',
                value: 0,
            },
        ]);

        settings.inkOpacity = 0;
        await nextTick();
        expect(decreaseOpacity.disabled).toBe(true);
        updates.length = 0;
        decreaseOpacity.click();
        expect(updates).toEqual([]);

        settings.inkOpacity = 0.99;
        settings.inkThickness = 24;
        await nextTick();
        expect(increaseWidth.disabled).toBe(true);
        expect(increaseOpacity.disabled).toBe(false);
        increaseWidth.click();
        increaseOpacity.click();
        expect(updates).toEqual([
            {
                key: 'inkOpacity',
                value: 1,
            },
        ]);

        settings.inkOpacity = 1;
        await nextTick();
        expect(increaseOpacity.disabled).toBe(true);
        expect(host.querySelector('[data-annotation-opacity-value]')?.textContent?.trim()).toBe('100%');

        const markerButton = [...host.querySelectorAll<HTMLButtonElement>('.draw-style-button')].find(
            (button) => button.textContent?.trim() === 'annotations.marker',
        )!;
        expect(markerButton.getAttribute('aria-pressed')).toBe('true');
        updates.length = 0;
        markerButton.click();
        expect(updates).toEqual([
            {
                key: 'inkThickness',
                value: 6,
            },
            {
                key: 'inkOpacity',
                value: 0.42,
            },
        ]);
    });

    it('commits defaults fill on live input and selection fill on change with accessible No fill state', async () => {
        const settings = reactive<IAnnotationSettings>({
            ...DEFAULT_ANNOTATION_SETTINGS,
            shapeFillColor: 'transparent',
        });
        const defaults = mountEditor({
            tool: 'rectangle',
            settings,
        });

        const defaultFillInput = defaults.host.querySelector<HTMLInputElement>('input[type="color"][aria-label="annotations.fillColor"]')!;
        const defaultNoFillButton = [...defaults.host.querySelectorAll<HTMLButtonElement>('button')].find(
            (button) => button.textContent?.trim() === 'annotations.noFill',
        )!;
        expect(defaultNoFillButton.getAttribute('aria-pressed')).toBe('true');
        expect(defaultFillInput.getAttribute('aria-description')).toBe('annotations.noFill');
        expect(defaultFillInput.getAttribute('aria-describedby')).toBeNull();

        defaultFillInput.value = '#22c55e';
        defaultFillInput.dispatchEvent(new Event('input', { bubbles: true }));
        expect(defaults.updates).toEqual([
            {
                key: 'shapeFillColor',
                value: '#22c55e',
            },
        ]);

        settings.shapeFillColor = '#22c55e';
        await nextTick();
        expect(defaultNoFillButton.getAttribute('aria-pressed')).toBe('false');
        expect(defaultFillInput.getAttribute('aria-description')).toBeNull();
        expect(defaultFillInput.value).toBe('#22c55e');

        defaultNoFillButton.click();
        expect(defaults.updates[1]).toEqual({
            key: 'shapeFillColor',
            value: 'transparent',
        });

        const selected = mountEditor({
            tool: 'select',
            selectedAnnotations: [selectedShape],
        });
        const selectedFillInput = selected.host.querySelector<HTMLInputElement>('input[type="color"][aria-label="annotations.fillColor"]')!;
        const selectedNoFillButton = [...selected.host.querySelectorAll<HTMLButtonElement>('button')].find(
            (button) => button.textContent?.trim() === 'annotations.noFill',
        )!;
        expect(selectedNoFillButton.getAttribute('aria-pressed')).toBe('false');
        expect(selectedFillInput.value).toBe('#ef4444');

        selectedFillInput.value = '#f59e0b';
        selectedFillInput.dispatchEvent(new Event('input', { bubbles: true }));
        expect(selected.propertyUpdates).toEqual([]);

        selectedFillInput.dispatchEvent(new Event('change', { bubbles: true }));
        selectedNoFillButton.click();
        expect(selected.propertyUpdates).toEqual([{ fill: '#f59e0b' }, { fill: null }]);
    });

    it('distinguishes mixed shape fills from explicit no-fill selection visibly and accessibly', () => {
        const mixed = mountEditor({
            tool: 'select',
            selectedAnnotations: [
                selectedShape,
                {
                    ...selectedShape,
                    ...entityBase('second-shape'),
                    fill: '#22c55e',
                },
            ],
        });
        const mixedFillInput = mixed.host.querySelector<HTMLInputElement>('input[type="color"][aria-label="annotations.fillColor"]')!;
        const mixedNoFillButton = [...mixed.host.querySelectorAll<HTMLButtonElement>('button')].find(
            (button) => button.textContent?.trim() === 'annotations.noFill',
        )!;
        const mixedLabelId = mixedFillInput.getAttribute('aria-describedby');
        expect(mixedNoFillButton.getAttribute('aria-pressed')).toBe('false');
        expect(mixedFillInput.getAttribute('aria-description')).toBeNull();
        expect(mixedLabelId).toBeTruthy();
        expect(mixed.host.querySelector(`#${CSS.escape(mixedLabelId!)}`)?.textContent?.trim()).toBe('annotations.mixedValues');
        expect(mixed.host.querySelector('[data-fill-state]')?.getAttribute('data-fill-state')).toBe('mixed');

        const empty = mountEditor({
            tool: 'select',
            selectedAnnotations: [
                {
                    ...selectedShape,
                    fill: null,
                },
            ],
        });
        const emptyFillInput = empty.host.querySelector<HTMLInputElement>('input[type="color"][aria-label="annotations.fillColor"]')!;
        const emptyNoFillButton = [...empty.host.querySelectorAll<HTMLButtonElement>('button')].find(
            (button) => button.textContent?.trim() === 'annotations.noFill',
        )!;
        expect(emptyNoFillButton.getAttribute('aria-pressed')).toBe('true');
        expect(emptyFillInput.getAttribute('aria-description')).toBe('annotations.noFill');
        expect(emptyFillInput.getAttribute('aria-describedby')).toBeNull();
        expect(empty.host.querySelector('[data-fill-state]')?.getAttribute('data-fill-state')).toBe('empty');
    });
});
