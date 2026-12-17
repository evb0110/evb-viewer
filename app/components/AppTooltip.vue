<template>
    <TooltipRoot
        v-bind="open === undefined ? {} : { open }"
        :default-open="defaultOpen"
        :delay-duration="delayDuration"
        :disable-hoverable-content="disableHoverableContent"
        :disable-closing-trigger="disableClosingTrigger"
        :disabled="disabled || !isUseful || !(text || slots.content)"
        :ignore-non-keyboard-focus="ignoreNonKeyboardFocus"
        @update:open="updateOpen"
    >
        <TooltipTrigger
            as-child
            :reference="reference"
        >
            <span
                ref="triggerRef"
                class="app-tooltip-trigger"
                :class="tooltipClass"
                @pointerenter="refreshUsefulness"
                @focusin="refreshUsefulness"
            >
                <slot />
            </span>
        </TooltipTrigger>
        <TooltipPortal :disabled="portal === false">
            <TooltipContent
                class="app-tooltip-content"
                data-slot="content"
                v-bind="contentOptions"
            >
                <slot name="content">
                    <span
                        v-if="text"
                        class="app-tooltip-text"
                        data-slot="text"
                        >{{ text }}</span
                    >
                </slot>
                <TooltipArrow
                    v-if="arrow"
                    class="app-tooltip-arrow"
                    rounded
                    data-slot="arrow"
                />
            </TooltipContent>
        </TooltipPortal>
    </TooltipRoot>
</template>

<script setup lang="ts">
import { TooltipArrow, TooltipContent, TooltipPortal, TooltipRoot, TooltipTrigger, type TooltipContentProps } from 'reka-ui';

type TTooltipUsefulness = 'auto' | 'always' | 'overflow' | 'no-text';
type TTooltipClass = string | string[] | Record<string, boolean> | undefined;
type TTooltipObject = TooltipContentProps;
type TTooltipPortal = boolean;

interface IAppTooltipProps {
    text?: string;
    content?: TTooltipObject;
    arrow?: boolean;
    portal?: TTooltipPortal;
    class?: TTooltipClass;
    defaultOpen?: boolean;
    open?: boolean;
    delayDuration?: number;
    disableHoverableContent?: boolean;
    disableClosingTrigger?: boolean;
    disabled?: boolean;
    ignoreNonKeyboardFocus?: boolean;
    usefulness?: TTooltipUsefulness;
}

const {
    text = undefined,
    content = undefined,
    arrow = false,
    portal = true,
    class: tooltipClass = undefined,
    defaultOpen = false,
    open = undefined,
    delayDuration = 700,
    disableHoverableContent = false,
    disableClosingTrigger = false,
    disabled = false,
    ignoreNonKeyboardFocus = true,
    usefulness = 'auto',
} = defineProps<IAppTooltipProps>();

const emit = defineEmits<{ 'update:open': [value: boolean] }>();
const slots = useSlots();

const triggerRef = useTemplateRef<HTMLElement>('triggerRef');
// The trigger wrapper has `display: contents` and no box, so the tooltip is
// placed against its first element, read whenever it positions. Storing that
// element after mount re-rendered every tooltip once more, which made the
// 4,000 note markers of a dense page spend over a second in Vue's queue.
let measuredElement: HTMLElement | undefined;
const reference = shallowRef(createReference());
const measuredUseful = ref<boolean | null>(null);
const isUseful = computed(() => measuredUseful.value ?? usefulness !== 'overflow');
const contentOptions = computed((): TooltipContentProps => ({ side: 'bottom', sideOffset: 8, collisionPadding: 8, ...content }));

function updateOpen(value: boolean) {
    emit('update:open', value);
}

function createReference() {
    return {
        getBoundingClientRect: () => {
            measuredElement = referenceElement();
            return measuredElement?.getBoundingClientRect() ?? new DOMRect();
        },
        get contextElement() {
            return referenceElement();
        },
    };
}

function referenceElement() {
    const root = triggerRef.value;
    const element = root?.firstElementChild;

    return element instanceof HTMLElement ? element : (root ?? undefined);
}

function hasUsefulText(element: HTMLElement) {
    return element.innerText.trim().length > 0;
}

function isElementOverflowing(element: Element) {
    if (!(element instanceof HTMLElement)) {
        return false;
    }

    // Horizontal truncation (text-overflow: ellipsis) can clip by a single
    // pixel (scrollWidth === clientWidth + 1), while fractional line-heights
    // commonly round scrollHeight 1px above clientHeight without clipping.
    return element.scrollWidth > element.clientWidth || element.scrollHeight > element.clientHeight + 1;
}

function hasOverflowingContent(root: HTMLElement) {
    const trigger = root.firstElementChild ?? root;
    if (isElementOverflowing(trigger)) {
        return true;
    }

    return Array.from(trigger.querySelectorAll('*')).some(isElementOverflowing);
}

function refreshUsefulness() {
    const root = triggerRef.value;
    if (!root) {
        measuredUseful.value = null;
        return;
    }

    measuredUseful.value =
        usefulness === 'always' ||
        (usefulness === 'no-text' && !hasUsefulText(root)) ||
        (usefulness === 'overflow' && hasOverflowingContent(root)) ||
        (usefulness === 'auto' && (!hasUsefulText(root) || hasOverflowingContent(root)));
}

watch(
    () => usefulness,
    () => {
        measuredUseful.value = null;
    },
);
// A tooltip that has positioned against an element its trigger then replaced
// takes a new reference, so floating-ui observes the replacement.
onUpdated(() => {
    if (measuredElement && measuredElement !== referenceElement()) {
        measuredElement = undefined;
        reference.value = createReference();
    }
});
</script>

<style scoped>
.app-tooltip-trigger {
    display: contents;
}

@layer app-primitives {
    /* Reka wraps popper content in a positioning div that takes this
       component's scope attribute, so rules for the content root are global. */
    :global(.app-tooltip-content) {
        display: flex;
        align-items: start;
        gap: var(--app-space-sm);
        max-inline-size: var(--app-tooltip-max-inline-size);
        min-block-size: var(--app-control-height-xs);
        transform-origin: var(--reka-tooltip-content-transform-origin);
        padding: var(--app-space-sm) var(--app-space-6xl);
        border-radius: var(--app-radius-xs);
        background-color: var(--app-bg);
        box-shadow:
            0 0 0 var(--app-hairline-height) var(--app-border),
            var(--app-shadow-sm);
        color: var(--app-text-highlighted);
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
        user-select: none;
        pointer-events: auto;
    }

    :global(.app-tooltip-content[data-state='delayed-open']) {
        animation: app-scale-in var(--app-duration-menu) var(--app-ease-out);
    }

    :global(.app-tooltip-content[data-state='closed']) {
        animation: app-scale-out var(--app-duration-menu) var(--app-ease-out);
    }

    .app-tooltip-text {
        white-space: normal;
        overflow: visible;
        overflow-wrap: anywhere;
    }

    .app-tooltip-arrow {
        fill: var(--app-bg);
        stroke: var(--app-border);
    }
}
</style>
