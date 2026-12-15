<template>
    <AppToolPageShell
        ref="page"
        :title="t('settings.title')"
        :eyebrow="t('settings.pageEyebrow')"
        icon="i-ph-gear"
        :show-back="showBack"
        :show-eyebrow="showEyebrow"
        :show-header="showHeader"
        :embedded="embedded"
        @close="emit('close')"
    >
        <div
            ref="content"
            class="settings-page-content"
        >
            <SettingsContent
                :open-disclosures="openDisclosures"
                :focus-updates="presentation?.focusUpdates === true"
                @update:open-disclosures="updateOpenDisclosures"
            />
        </div>
    </AppToolPageShell>
</template>

<script setup lang="ts">
import { useEventListener, useResizeObserver } from '@vueuse/core';
import AppToolPageShell from '@app/components/AppToolPageShell.vue';
import SettingsContent from '@app/components/settings/SettingsContent.vue';
import type { ISettingsPresentation, TSettingsDisclosure } from '@app/types/startSection';

const emit = defineEmits<{
    close: [];
    'save-presentation': [presentation: ISettingsPresentation];
}>();

const {
    showBack = true,
    showEyebrow = true,
    showHeader = true,
    embedded = false,
    presentation,
    startScroll,
} = defineProps<{
    showBack?: boolean;
    showEyebrow?: boolean;
    showHeader?: boolean;
    embedded?: boolean;
    presentation?: ISettingsPresentation | undefined;
    startScroll?: HTMLElement | null | undefined;
}>();

const { t } = useTypedI18n();
const page = useTemplateRef<InstanceType<typeof AppToolPageShell>>('page');
const content = useTemplateRef<HTMLElement>('content');
const body = computed(() => page.value?.body);
const openDisclosures = shallowRef<TSettingsDisclosure[]>([]);
let scrollToRestore: number | null = 0;
watch(
    () => presentation,
    (initial) => {
        if (initial) {
            openDisclosures.value = [...initial.openDisclosures];
            scrollToRestore = initial.focusUpdates ? null : initial.scrollTop;
        }
    },
    { immediate: true, once: true, flush: 'sync' },
);
let lastScrollTop = 0;

function savePresentation() {
    emit('save-presentation', {
        scrollTop: scrollToRestore ?? lastScrollTop,
        openDisclosures: [...openDisclosures.value],
    });
}

function updateOpenDisclosures(next: TSettingsDisclosure[]) {
    openDisclosures.value = next;
    savePresentation();
}

// Start's outer container scrolls on phones; otherwise the tool body scrolls.
function readScrollTop() {
    return Math.max(0, (body.value?.scrollTop ?? 0) + (startScroll?.scrollTop ?? 0));
}

function restoreScroll() {
    if (!body.value || scrollToRestore === null) {
        return;
    }
    body.value.scrollTop = scrollToRestore;
    if (startScroll) {
        startScroll.scrollTop = scrollToRestore - body.value.scrollTop;
    }
    lastScrollTop = readScrollTop();
    if (lastScrollTop >= scrollToRestore - 1) {
        scrollToRestore = null;
    }
}

function rememberScroll() {
    const scrollTop = readScrollTop();
    if (scrollTop !== lastScrollTop) {
        scrollToRestore = null;
        lastScrollTop = scrollTop;
        savePresentation();
    }
}

useEventListener(body, 'scroll', rememberScroll, { passive: true });
useEventListener(() => startScroll, 'scroll', rememberScroll, { passive: true });
// Restoring deep into Settings may need the asynchronously loaded panels to grow first.
useResizeObserver(content, restoreScroll);
onMounted(() => {
    void nextTick(restoreScroll);
});
onBeforeUnmount(() => {
    // Tab activation can reset the DOM before unmount, without dispatching a scroll event.
    savePresentation();
});
</script>

<style scoped>
.settings-page-content {
    width: min(100%, 64rem);
    margin: 0 auto;
}
</style>
