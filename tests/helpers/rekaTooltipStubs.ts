import { defineComponent, h, inject, provide, ref, Teleport, type InjectionKey, type Ref } from 'vue';

interface ITooltipStubContext {
    open: Ref<boolean>;
    disabled: () => boolean;
}

const TOOLTIP_STUB_CONTEXT: InjectionKey<ITooltipStubContext> = Symbol('reka-tooltip-stub');

/** Every `disabled` value the stubbed tooltip root rendered with, in order. */
export const rekaTooltipStubState = { observedDisabled: [] as boolean[] };

/**
 * Stand-ins for reka-ui's tooltip primitives: the root opens on hover or focus
 * unless disabled and teleports a `role="tooltip"` element to the body, with
 * no delay timers, pointer-capture or floating positioning to drive in tests.
 */
export const rekaTooltipStubs = {
    TooltipProvider: defineComponent({
        name: 'TooltipProvider',
        setup:
            (_props, { slots }) =>
            () =>
                slots.default?.(),
    }),
    TooltipRoot: defineComponent({
        name: 'TooltipRoot',
        inheritAttrs: false,
        props: { disabled: { type: Boolean, default: false } },
        setup(props, { slots }) {
            const open = ref(false);
            provide(TOOLTIP_STUB_CONTEXT, { open, disabled: () => props.disabled });
            return () => {
                rekaTooltipStubState.observedDisabled.push(props.disabled);
                return h(
                    'span',
                    {
                        'data-tooltip-root': '',
                        'data-disabled': String(props.disabled),
                        onFocusin: () => {
                            open.value = !props.disabled;
                        },
                        onFocusout: () => {
                            open.value = false;
                        },
                        onPointerenter: () => {
                            open.value = !props.disabled;
                        },
                        onPointerleave: () => {
                            open.value = false;
                        },
                    },
                    slots.default?.(),
                );
            };
        },
    }),
    TooltipTrigger: defineComponent({
        name: 'TooltipTrigger',
        props: { asChild: Boolean, reference: { type: Object, default: undefined } },
        setup:
            (_props, { slots }) =>
            () =>
                slots.default?.(),
    }),
    TooltipPortal: defineComponent({
        name: 'TooltipPortal',
        props: { disabled: Boolean },
        setup(_props, { slots }) {
            const context = inject(TOOLTIP_STUB_CONTEXT, null);
            return () => (context?.open.value && !context.disabled() ? h(Teleport, { to: 'body' }, slots.default?.() ?? []) : null);
        },
    }),
    TooltipContent: defineComponent({
        name: 'TooltipContent',
        inheritAttrs: false,
        setup:
            (_props, { slots }) =>
            () =>
                h('div', { 'data-tooltip-content': '', role: 'tooltip' }, slots.default?.()),
    }),
    TooltipArrow: defineComponent({
        name: 'TooltipArrow',
        setup: () => () => null,
    }),
};
