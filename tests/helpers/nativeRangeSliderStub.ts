import { defineComponent, h } from 'vue';

/** AppSlider as a native range input, for tests about the panels that use it. */
export const NativeRangeSliderStub = defineComponent({
    name: 'AppSlider',
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        max: { type: Number, default: 100 },
        min: { type: Number, default: 0 },
        modelValue: { type: Number, default: 0 },
        step: { type: Number, default: 1 },
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h('input', {
                ...attrs,
                class: ['app-slider', attrs.class],
                disabled: props.disabled,
                max: props.max,
                min: props.min,
                step: props.step,
                type: 'range',
                value: String(props.modelValue),
                onInput: (event: Event) => {
                    // AppSlider emits nothing while disabled.
                    if (!props.disabled && event.target instanceof HTMLInputElement) {
                        emit('update:modelValue', Number(event.target.value));
                    }
                },
            }),
});
