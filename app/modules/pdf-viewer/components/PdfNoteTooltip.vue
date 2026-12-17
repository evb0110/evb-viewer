<template>
    <!-- Anchors the tooltip to the active marker and gives its content an id. -->
    <TooltipTrigger
        v-bind="trigger ? { reference: trigger } : {}"
        as-child
    >
        <span hidden />
    </TooltipTrigger>
    <TooltipPortal>
        <!-- Reka reads the described text from the content once; this keeps it
             current as the tooltip moves from marker to marker. -->
        <TooltipContent
            class="app-tooltip-content"
            data-slot="content"
            :aria-label="text"
            side="bottom"
            :side-offset="8"
            :collision-padding="8"
        >
            <span
                class="pdf-note-tooltip-text"
                data-slot="text"
                >{{ text }}</span
            >
        </TooltipContent>
    </TooltipPortal>
</template>

<script setup lang="ts">
import { useEventListener } from '@vueuse/core';
import { injectTooltipProviderContext, injectTooltipRootContext, TooltipContent, TooltipPortal, TooltipTrigger } from 'reka-ui';
import { asAnnotationId, type AnnotationId, type INoteEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';

/**
 * The one tooltip of a page's note markers. A dense page holds thousands of
 * markers, so instead of a Reka tooltip per marker this presenter, rendered
 * inside the page's `TooltipRoot`, follows the marker under the pointer or the
 * keyboard focus and drives that root as Reka's trigger would: it opens after
 * the hover delay or at once on keyboard focus, closes on leave, blur and
 * press, and describes the marker while open. A press or an activation keeps
 * the marker's tooltip closed until the pointer leaves it.
 */
const { container, notes, selectedIds } = defineProps<{
    /** The plane that holds the markers; their events are delegated to it. */
    container: HTMLElement | null;
    notes: ReadonlyMap<AnnotationId, INoteEntity>;
    selectedIds: ReadonlySet<AnnotationId>;
}>();

const { t } = useTypedI18n();
const root = injectTooltipRootContext();
const provider = injectTooltipProviderContext();
const trigger = shallowRef<HTMLElement | null>(null);
const suppressed = shallowRef<HTMLElement | null>(null);
let hovered: HTMLElement | null = null;
let hasPointerMoveOpened = false;
let isPointerDown = false;

const text = computed(() => {
    const id = trigger.value?.dataset.annotationId;
    const contents = (id === undefined ? undefined : notes.get(asAnnotationId(id)))?.contents.trim() ?? '';
    if (!contents) {
        return t('annotations.emptyNote');
    }
    return contents.length <= 60 ? contents : `${contents.slice(0, 57)}...`;
});

function noteFrom(event: Event) {
    const note = event.target instanceof Element ? event.target.closest<HTMLElement>('[data-annotation-kind="note"]') : null;
    return note && container?.contains(note) ? note : null;
}

function present(note: HTMLElement) {
    if (trigger.value !== note) {
        trigger.value = note;
        root.onTriggerChange(note);
    }
}

function suppress(note: HTMLElement) {
    suppressed.value = note;
    if (trigger.value === note) {
        root.onClose();
    }
}

function handlePointerMove(event: PointerEvent) {
    const note = noteFrom(event);
    if (event.pointerType === 'touch' || !note) {
        return;
    }
    if (hovered !== note) {
        hovered = note;
        hasPointerMoveOpened = false;
    }
    if (hasPointerMoveOpened || provider.isPointerInTransitRef.value || suppressed.value === note || root.disabled.value) {
        return;
    }
    present(note);
    root.onTriggerEnter();
    hasPointerMoveOpened = true;
}

function handlePointerOut(event: PointerEvent) {
    const note = noteFrom(event);
    if (!note || (event.relatedTarget instanceof Node && note.contains(event.relatedTarget))) {
        return;
    }
    if (hovered === note) {
        hovered = null;
    }
    hasPointerMoveOpened = false;
    if (suppressed.value === note) {
        suppressed.value = null;
    }
    if (trigger.value === note) {
        root.onTriggerLeave();
    }
}

function handlePointerDown(event: PointerEvent) {
    const note = noteFrom(event);
    if (!note) {
        return;
    }
    if (trigger.value === note && root.open.value && !root.disableClosingTrigger.value) {
        root.onClose();
    }
    if (event.button === 0) {
        suppress(note);
    }
    isPointerDown = true;
    document.addEventListener(
        'pointerup',
        () => {
            setTimeout(() => {
                isPointerDown = false;
            }, 1);
        },
        { once: true },
    );
}

function handleActivation(event: Event) {
    const note = noteFrom(event);
    if (!note) {
        return;
    }
    if (event.type === 'click' && trigger.value === note && !root.disableClosingTrigger.value) {
        root.onClose();
    }
    if (hovered === note) {
        suppress(note);
    }
}

function handleFocusIn(event: FocusEvent) {
    const note = noteFrom(event);
    if (!note || isPointerDown || suppressed.value === note || root.disabled.value) {
        return;
    }
    if (root.ignoreNonKeyboardFocus.value && !note.matches(':focus-visible')) {
        return;
    }
    present(note);
    root.onOpen();
}

function handleFocusOut(event: FocusEvent) {
    const note = noteFrom(event);
    if (note && trigger.value === note) {
        root.onClose();
    }
}

useEventListener(() => container, 'pointermove', handlePointerMove);
useEventListener(() => container, 'pointerout', handlePointerOut);
// Markers stop their own presses, clicks and activation keys, so listen
// before they reach them.
useEventListener(() => container, 'pointerdown', handlePointerDown, { capture: true });
useEventListener(() => container, 'click', handleActivation, { capture: true });
useEventListener(
    () => container,
    'keydown',
    (event: KeyboardEvent) => {
        if (event.key === 'Enter' || event.key === ' ') {
            handleActivation(event);
        }
    },
    { capture: true },
);
useEventListener(() => container, 'focusin', handleFocusIn);
useEventListener(() => container, 'focusout', handleFocusOut);

// Selecting the marker under the pointer closes its tooltip until the pointer leaves.
watch(
    () => selectedIds,
    (ids) => {
        const id = hovered?.dataset.annotationId;
        if (hovered && id !== undefined && ids.has(asAnnotationId(id))) {
            suppress(hovered);
        } else if (!hovered) {
            suppressed.value = null;
        }
    },
);

// The active marker carries the trigger state Reka gives its own triggers.
watch(
    [trigger, root.open, root.stateAttribute],
    ([element, open, state], previous) => {
        const previousElement = previous?.[0];
        if (previousElement && previousElement !== element) {
            previousElement.removeAttribute('aria-describedby');
            previousElement.removeAttribute('data-state');
        }
        if (!element) {
            return;
        }
        if (open && root.contentId) {
            element.setAttribute('aria-describedby', root.contentId);
        } else {
            element.removeAttribute('aria-describedby');
        }
        element.setAttribute('data-state', state);
    },
    { flush: 'post' },
);

// A deleted note takes its tooltip with it.
watch(
    () => {
        const id = trigger.value?.dataset.annotationId;
        return id !== undefined && !notes.has(asAnnotationId(id));
    },
    (removed) => {
        if (removed) {
            root.onClose();
            trigger.value = null;
            hovered = null;
        }
    },
);
</script>

<style scoped>
.pdf-note-tooltip-text {
    white-space: normal;
    overflow: visible;
    overflow-wrap: anywhere;
}
</style>
