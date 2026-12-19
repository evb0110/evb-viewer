<template>
    <div class="timeline-shell">
        <div
            ref="viewport"
            class="assistant-timeline app-scrollbar"
            role="log"
            :aria-label="t('assistant.conversation')"
            @scroll.passive="handleScroll"
            @click="handleDisclosure"
        >
            <div
                ref="content"
                class="timeline-content"
            >
                <div
                    v-if="!items.length"
                    class="timeline-empty"
                >
                    <h2>{{ t(hasDocument ? 'assistant.emptyDocumentTitle' : 'assistant.emptyWorkspaceTitle') }}</h2>
                    <p>{{
                        documentName
                            ? t('assistant.emptyDocumentDescriptionNamed', { name: documentName })
                            : t(hasDocument ? 'assistant.emptyDocumentDescription' : 'assistant.emptyWorkspaceDescription')
                    }}</p>
                    <slot name="empty" />
                </div>
                <template
                    v-for="row in rows"
                    :key="row.id"
                >
                    <p
                        v-if="running && row.id === activeTurnFirstRowId"
                        class="timeline-working"
                        role="status"
                        >{{ workingStatusText }}</p
                    >
                    <AssistantWorkGroup
                        v-if="row.kind === 'work'"
                        :data-row-id="row.id"
                        :items="row.items"
                        :copied-id="copiedId"
                        @copy="(id, text) => emit('copy', id, text)"
                    />
                    <div
                        v-else-if="row.item.kind === 'system' && row.item.status === 'failed'"
                        :data-row-id="row.id"
                        class="timeline-error"
                        role="alert"
                    >
                        <AppIcon
                            name="i-ph-warning-circle"
                            class="timeline-error-icon"
                        />
                        <p>{{ row.item.errorEnvelope?.message ?? row.item.text }}</p>
                        <AppButton
                            v-if="row.item.errorEnvelope?.retryable"
                            class="timeline-error-action"
                            :label="t('assistant.turnRetry')"
                            icon="i-ph-arrow-counter-clockwise"
                            variant="soft"
                            color="neutral"
                            size="xs"
                            @click="emit('retry', row.item.turnId)"
                        />
                        <AppButton
                            v-else-if="needsAnotherModel(row.item)"
                            class="timeline-error-action"
                            :label="t('assistant.changeModel')"
                            icon="i-ph-caret-up-down"
                            variant="soft"
                            color="neutral"
                            size="xs"
                            @click="emit('change-model')"
                        />
                    </div>
                    <p
                        v-else-if="row.item.kind === 'system'"
                        :data-row-id="row.id"
                        class="timeline-notice"
                        role="status"
                        >{{ row.item.text }}</p
                    >
                    <AssistantMessage
                        v-else
                        :data-row-id="row.id"
                        :item="row.item"
                        :copy-icon="copyIcon(row.id)"
                        :copy-label="copyLabel(row.id)"
                        :copied-id="copiedId"
                        @copy="(id, text) => emit('copy', id, text)"
                        @preview="(images, id) => emit('preview', images, id)"
                    />
                </template>
                <p
                    v-if="running && !activeTurnFirstRowId"
                    class="timeline-working"
                    role="status"
                    >{{ workingStatusText }}</p
                >
            </div>
            <div
                class="timeline-anchor-space"
                :style="{ height: `${anchorSpace}px` }"
            />
        </div>
        <AppButton
            v-if="follow === 'released'"
            class="scroll-to-end"
            :label="t('assistant.scrollToEnd')"
            icon="i-ph-caret-down"
            color="neutral"
            variant="soft"
            size="xs"
            @click="scrollToEnd"
        />
    </div>
</template>

<script setup lang="ts">
import { useIntervalFn, useResizeObserver } from '@vueuse/core';
import type { IAssistantItem, IAssistantTurn } from '@contracts/assistant';
import type { TAssistantComposerImage } from '@app/modules/agent-panel/utils/assistantImageAttachments';
import type { IAssistantTimelineScrollState } from '@app/composables/useAssistantTabStore';
import AssistantMessage from '@app/modules/agent-panel/components/AssistantMessage.vue';
import AssistantWorkGroup from '@app/modules/agent-panel/components/AssistantWorkGroup.vue';
import { useTypedI18n } from '@app/composables/useTypedI18n';
const { sessionKey, items, turn, running, hasDocument, documentName, savedScroll, copyIcon, copyLabel, copiedId } = defineProps<{
    sessionKey: string | null;
    items: IAssistantItem[];
    turn: IAssistantTurn | null;
    running: boolean;
    hasDocument: boolean;
    documentName?: string | null | undefined;
    savedScroll?: IAssistantTimelineScrollState | null | undefined;
    copyIcon: (id: string) => string;
    copyLabel: (id: string) => string;
    copiedId: string | null;
}>();
const emit = defineEmits<{
    copy: [id: string, text: string];
    preview: [images: TAssistantComposerImage[] | undefined, id: string];
    retry: [turnId: string | null];
    'change-model': [];
    'update:scroll': [state: IAssistantTimelineScrollState];
}>();
const { t } = useTypedI18n();
const viewport = useTemplateRef<HTMLElement>('viewport');
const content = useTemplateRef<HTMLElement>('content');
const now = ref(Date.now());
const elapsed = computed(() => Math.max(0, Math.floor((now.value - (turn?.startedAtMs ?? now.value)) / 1000)));
const workingStatusText = computed(() => {
    const base = t('assistant.workingFor', { seconds: elapsed.value });
    const retry = turn?.retry;
    if (!retry) {
        return base;
    }
    const detail =
        retry.errorStatus !== null
            ? t('assistant.retryingStatus', { status: retry.errorStatus, attempt: retry.attempt, max: retry.maxRetries })
            : t('assistant.retryingConnection', { attempt: retry.attempt, max: retry.maxRetries });
    return `${base} · ${detail}`;
});
const { pause, resume } = useIntervalFn(
    () => {
        now.value = Date.now();
    },
    1000,
    { immediate: false },
);
watch(
    () => running,
    (isRunning) => {
        now.value = Date.now();
        if (isRunning) {
            resume();
        } else {
            pause();
        }
    },
    { immediate: true },
);
type TTimelineRow =
    | {
          kind: 'work';
          id: string;
          items: IAssistantItem[];
      }
    | {
          kind: 'item';
          id: string;
          item: IAssistantItem;
      };
const rows = computed(() => {
    const result: TTimelineRow[] = [];
    for (const item of items) {
        if (item.kind === 'tool' || item.kind === 'reasoning') {
            const previous = result.at(-1);
            if (previous?.kind === 'work' && previous.items[0]?.turnId === item.turnId) {
                previous.items.push(item);
            } else {
                result.push({
                    kind: 'work',
                    id: item.id,
                    items: [item],
                });
            }
        } else {
            result.push({
                kind: 'item',
                id: item.id,
                item,
            });
        }
    }
    return result;
});
const activeTurnFirstRowId = computed(
    () =>
        rows.value.find((row) =>
            row.kind === 'work' ? row.items[0]?.turnId === turn?.id : row.item.kind !== 'user' && row.item.turnId === turn?.id,
        )?.id,
);
// A model or setup the provider cannot run is fixed in the picker, not by resending.
function needsAnotherModel(item: IAssistantItem) {
    return item.errorEnvelope?.code === 'MODEL_UNAVAILABLE' || item.errorEnvelope?.code === 'INSTALL_MISSING';
}

/*
 * The one owner of this viewport's position, after T3 Code's timeline follow rules
 * (apps/web/src/components/chat/timelineViewport.ts and useTimelineFollow.ts@0b6f482dc5,
 * MIT, T3 Tools Inc.). Following keeps the live end in view. A reader who moves up
 * off the end releases it (a clamp after the view grows lands on the end), and only
 * returning to the end re-arms it. A newly sent message is anchored near the top:
 * space below it lets the reply grow in view until it fills the viewport, after
 * which following tracks the reply's end.
 */
const END_BAND = 48;
const follow = ref<'following' | 'released'>('following');
let lastScrollTop = 0;
let anchorId: string | null = null;
const anchorSpace = ref(0);
let lastEmittedFollow: IAssistantTimelineScrollState['follow'] | null = null;
let lastEmittedScrollTop: number | null = null;
function resetEmittedScrollState() {
    lastEmittedFollow = null;
    lastEmittedScrollTop = null;
}
function emitScrollState() {
    const element = viewport.value;
    if (!element) {
        return;
    }
    const nextFollow = follow.value;
    const nextScrollTop = element.scrollTop;
    if (lastEmittedFollow === nextFollow && lastEmittedScrollTop === nextScrollTop) {
        return;
    }
    lastEmittedFollow = nextFollow;
    lastEmittedScrollTop = nextScrollTop;
    emit('update:scroll', {
        follow: nextFollow,
        scrollTop: nextScrollTop,
    });
}
function handleScroll() {
    const element = viewport.value;
    if (!element) {
        return;
    }
    const gap = element.scrollHeight - element.clientHeight - element.scrollTop;
    if (element.scrollTop < lastScrollTop && gap > 1) {
        follow.value = 'released';
    } else if (gap < END_BAND) {
        follow.value = 'following';
    }
    lastScrollTop = element.scrollTop;
    emitScrollState();
}
function scrollToEnd() {
    follow.value = 'following';
    if (viewport.value) {
        viewport.value.scrollTop = viewport.value.scrollHeight;
        lastScrollTop = viewport.value.scrollTop;
        emitScrollState();
    }
}
function restoreSavedScroll() {
    resetEmittedScrollState();
    const element = viewport.value;
    if (!element) {
        return;
    }
    if (savedScroll && savedScroll.follow === 'released') {
        follow.value = 'released';
        element.scrollTop = savedScroll.scrollTop;
        lastScrollTop = element.scrollTop;
        return;
    }
    scrollToEnd();
}
// Opening or closing a disclosure keeps it under the pointer: following pauses until the
// next frame's layout, then releases only if the view has actually moved off the end.
let disclosurePending = false;
let disclosureFrame: number | null = null;
let isUnmounted = false;

function cancelDisclosureFrame() {
    if (disclosureFrame !== null) {
        cancelAnimationFrame(disclosureFrame);
        disclosureFrame = null;
    }
}

function handleDisclosure(event: MouseEvent) {
    if (follow.value !== 'following' || !(event.target instanceof Element) || !event.target.closest('summary')) {
        return;
    }
    disclosurePending = true;
    cancelDisclosureFrame();
    disclosureFrame = requestAnimationFrame(() => {
        disclosureFrame = null;
        void layout();
    });
}
function measureAnchorSpace() {
    const element = viewport.value;
    const body = content.value;
    const anchor =
        anchorId && body
            ? [...body.querySelectorAll<HTMLElement>('[data-row-id]')].find((node) => node.dataset.rowId === anchorId)
            : undefined;
    if (!element || !body || !anchor) {
        return 0;
    }
    const viewportHeight = element.getBoundingClientRect().height || element.clientHeight;
    const bodyRect = body.getBoundingClientRect();
    const bodyHeight = bodyRect.height || body.offsetHeight;
    const top = anchor.getBoundingClientRect().top - bodyRect.top;
    const gap = Number.parseFloat(getComputedStyle(body).paddingTop) || 0;
    if (top <= gap + 1) {
        return 0;
    }
    return Math.max(0, Math.floor(viewportHeight - (bodyHeight - top) - gap));
}
async function layout() {
    if (isUnmounted) {
        return;
    }
    const nextAnchorSpace = measureAnchorSpace();
    if (anchorSpace.value !== nextAnchorSpace) {
        anchorSpace.value = nextAnchorSpace;
        await nextTick();
        if (isUnmounted) {
            return;
        }
    }
    const element = viewport.value;
    if (disclosurePending && element) {
        disclosurePending = false;
        if (element.scrollHeight - element.clientHeight - element.scrollTop > 1) {
            follow.value = 'released';
            lastScrollTop = element.scrollTop;
            return;
        }
    }
    if (follow.value === 'following') {
        scrollToEnd();
    }
}
const latestUser = computed(() => items.findLast((item) => item.kind === 'user') ?? null);
watch(
    () => [sessionKey, latestUser.value?.id, running, turn?.id, items.length, items.at(-1)?.id, items.at(-1)?.status] as const,
    ([session, userId], [previousSession, previousUserId]) => {
        const resetSession = session !== previousSession;
        const user = userId && userId !== previousUserId ? latestUser.value : null;
        if (resetSession) {
            anchorId = null;
            disclosurePending = false;
            cancelDisclosureFrame();
            restoreSavedScroll();
            return;
        }
        if (user && (user === items.at(-1) || (running && user.turnId === turn?.id))) {
            anchorId = userId ?? null;
            disclosurePending = false;
            cancelDisclosureFrame();
            follow.value = 'following';
        }
        void layout();
    },
    { flush: 'post' },
);
useResizeObserver([content, viewport], () => {
    void layout();
});
onMounted(restoreSavedScroll);
onBeforeUnmount(() => {
    isUnmounted = true;
    cancelDisclosureFrame();
});
</script>

<style scoped>
.timeline-shell {
    --app-assistant-error-bg: color-mix(in srgb, var(--app-error) 8%, transparent);
    --app-assistant-error-border: color-mix(in srgb, var(--app-error) 28%, transparent);
}

.timeline-shell {
    position: relative;
    flex: 1 1 auto;
    min-height: 0;
}

.assistant-timeline {
    height: 100%;
    overflow: hidden auto;
    overscroll-behavior: contain;
    scrollbar-gutter: stable;
}

.timeline-content {
    padding: var(--app-space-12xl) var(--app-space-9xl);
}

.timeline-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-3xl);
    padding-block: var(--app-space-16xl);
    color: var(--app-text-muted);
    text-align: center;
    font-size: var(--app-text-size-body);
}

.timeline-empty h2 {
    color: var(--app-text);
    font-family: var(--app-font-display);
    font-weight: normal;
    font-size: var(--app-text-size-title-lg);
    text-wrap: balance;
}

.timeline-empty p {
    margin: 0 0 var(--app-space-3xl);
    line-height: var(--app-line-height-text);
    overflow-wrap: anywhere;
    text-wrap: pretty;
}

.timeline-error {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    align-items: start;
    gap: var(--app-space-lg) var(--app-space-3xl);
    margin-bottom: var(--app-space-12xl);
    padding: var(--app-space-3xl) var(--app-space-9xl);
    border: 1px solid var(--app-assistant-error-border);
    border-radius: var(--app-radius-2xl);
    background: var(--app-assistant-error-bg);
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
}

.timeline-error p {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    user-select: text;
}

.timeline-error-icon {
    margin-top: var(--app-space-xs);
    color: var(--app-error);
}

.timeline-error-action {
    grid-column: 2;
    justify-self: start;
}

.timeline-working {
    padding-block: var(--app-space-lg);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    font-variant-numeric: tabular-nums;
}

.scroll-to-end {
    position: absolute;
    bottom: var(--app-space-3xl);
    left: 50%;
    transform: translateX(-50%);
    border-radius: var(--app-radius-full);
}

.timeline-notice {
    padding-block: var(--app-space-3xl);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    user-select: text;
}
</style>
