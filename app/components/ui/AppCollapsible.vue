<template>
    <div
        class="app-collapsible"
        :data-state="state"
        data-slot="root"
    >
        <TriggerSlot v-if="slots.default" />
        <div
            :id="contentId"
            ref="content"
            class="app-collapsible__content"
            :class="{ 'is-animating': isAnimating }"
            :hidden.attr="hiddenAttr"
            :data-state="state"
            :style="contentStyle"
            data-slot="content"
            @animationend="handleAnimationEnd"
            @beforematch="handleBeforeMatch"
        >
            <slot
                v-if="unmountOnHide ? isPresent : true"
                name="content"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import { Comment, Fragment, Text, cloneVNode, h, isVNode, useTemplateRef, type VNode } from 'vue';

const {
    open = undefined,
    defaultOpen = false,
    unmountOnHide = true,
} = defineProps<{
    open?: boolean | undefined;
    defaultOpen?: boolean;
    /** Keep hidden content mounted (and its state alive) when false. */
    unmountOnHide?: boolean;
}>();

const emit = defineEmits<{ 'update:open': [value: boolean] }>();
const slots = useSlots();
const contentId = useId();
const contentRef = useTemplateRef<HTMLDivElement>('content');

const internalOpen = ref(defaultOpen);
const isOpen = computed(() => (open !== undefined ? open : internalOpen.value));
const state = computed<'open' | 'closed'>(() => (isOpen.value ? 'open' : 'closed'));
const isPresent = ref(isOpen.value);
const isAnimating = ref(false);
const measuredHeight = ref<number | null>(null);

const hiddenAttr = computed<'' | 'until-found' | undefined>(() => {
    if (isPresent.value) {
        return undefined;
    }
    return unmountOnHide ? '' : 'until-found';
});

const contentStyle = computed(() =>
    measuredHeight.value === null ? undefined : { '--reka-collapsible-content-height': `${measuredHeight.value}px` },
);

function setOpen(next: boolean) {
    if (open === undefined) {
        internalOpen.value = next;
    }
    emit('update:open', next);
}

function toggle() {
    setOpen(!isOpen.value);
}

function hasActiveAnimation(element: HTMLElement): boolean {
    const animationName = getComputedStyle(element).animationName;
    return Boolean(animationName && animationName !== 'none');
}

function measureContentHeight(element: HTMLElement): number {
    const previousAnimation = element.style.animationName;
    element.style.animationName = 'none';
    const height = element.scrollHeight;
    element.style.animationName = previousAnimation;
    return height;
}

watch(isOpen, (nextOpen) => {
    if (nextOpen) {
        isPresent.value = true;
        return;
    }
    const element = contentRef.value;
    if (!element) {
        isAnimating.value = false;
        isPresent.value = false;
        return;
    }
    measuredHeight.value = measureContentHeight(element);
    isAnimating.value = true;
});

watch(
    isOpen,
    (nextOpen) => {
        const element = contentRef.value;
        if (!element) {
            return;
        }
        if (nextOpen) {
            measuredHeight.value = measureContentHeight(element);
            isAnimating.value = true;
            return;
        }
        if (!hasActiveAnimation(element)) {
            isAnimating.value = false;
            isPresent.value = false;
        }
    },
    { flush: 'post' },
);

function handleAnimationEnd(event: AnimationEvent) {
    if (event.target !== contentRef.value) {
        return;
    }
    isAnimating.value = false;
    if (!isOpen.value) {
        isPresent.value = false;
    }
}

function handleBeforeMatch() {
    if (!isOpen.value) {
        setOpen(true);
    }
}

function isIgnorableVNode(vnode: VNode): boolean {
    if (vnode.type === Comment) {
        return true;
    }
    return vnode.type === Text && typeof vnode.children === 'string' && vnode.children.trim().length === 0;
}

function cloneTriggerVNodes(nodes: VNode[], triggerProps: Record<string, unknown>): { nodes: VNode[]; applied: boolean } {
    let applied = false;
    const mapped = nodes.map((node) => {
        if (applied || isIgnorableVNode(node)) {
            return node;
        }
        if (node.type === Fragment && Array.isArray(node.children)) {
            const childVNodes = node.children.filter(isVNode);
            const nested = cloneTriggerVNodes(childVNodes, triggerProps);
            if (nested.applied) {
                applied = true;
                return h(Fragment, node.props, nested.nodes);
            }
            return node;
        }
        applied = true;
        return cloneVNode(node, triggerProps);
    });
    return { nodes: mapped, applied };
}

function TriggerSlot() {
    const rawNodes = slots.default?.({ open: isOpen.value }) ?? [];
    const { nodes } = cloneTriggerVNodes(rawNodes, {
        'aria-controls': contentId,
        'aria-expanded': isOpen.value ? 'true' : 'false',
        'data-state': state.value,
        onClick: toggle,
    });
    return nodes;
}
</script>

<style scoped>
@layer app-primitives {
    .app-collapsible__content.is-animating[data-state='open'] {
        animation: app-collapsible-down var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-collapsible__content.is-animating[data-state='closed'] {
        overflow: hidden;
        animation: app-collapsible-up var(--app-duration-overlay) var(--app-ease-out);
    }

    @media (prefers-reduced-motion: reduce) {
        .app-collapsible__content[data-state] {
            animation: none;
        }
    }
}
</style>
