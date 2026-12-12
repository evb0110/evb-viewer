// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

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
    setup:
        (_props, { attrs }) =>
        () =>
            h('input', {
                ...attrs,
                'data-slider': '',
                type: 'range',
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
    app.component('UButton', ButtonStub);
    app.component('UIcon', IconStub);
    app.component('USlider', SliderStub);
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
});
