<template>
    <AppToolPageShell
        :title="t('combinePdf.title')"
        :eyebrow="t('combinePdf.pageEyebrow')"
        icon="i-ph-stack-plus"
        :show-back="showBack"
        :show-eyebrow="showEyebrow"
        :show-header="showHeader"
        :embedded="embedded"
        :back-disabled="isCompactViewport && queueMutationLocked"
        :body-scroll="false"
        @close="closePage"
    >
        <div
            class="combine-page"
            data-combine-page
            :class="[files.length > 0 ? 'has-files' : 'is-empty', { 'is-dragging': isDraggingOver && !queueMutationLocked }]"
            @dragenter.prevent="handleDragEnter"
            @dragover.prevent="handleDragOver"
            @dragleave="handleDragLeave"
            @drop.prevent="handleDrop"
        >
            <section
                class="combine-dropzone"
                data-combine-drop-zone
            >
                <input
                    ref="fileInputRef"
                    class="app-visually-hidden"
                    type="file"
                    multiple
                    :accept="COMBINE_FILE_ACCEPT"
                    @change="handleFileInputChange"
                />
                <span
                    class="combine-dropzone-art"
                    aria-hidden="true"
                >
                    <AppIcon
                        name="i-ph-files"
                        class="combine-dropzone-icon"
                    />
                </span>
                <div class="combine-dropzone-copy">
                    <h2>{{ t('combinePdf.dropTitle') }}</h2>
                    <p>{{ t('combinePdf.dropDescription') }}</p>
                </div>
                <AppButton
                    :color="files.length > 0 ? 'neutral' : 'primary'"
                    :variant="files.length > 0 ? 'outline' : 'solid'"
                    icon="i-ph-folder-open"
                    :label="files.length > 0 ? t('combinePdf.addMore') : t('combinePdf.chooseFiles')"
                    :disabled="queueMutationLocked"
                    @click="openFileInput"
                />
            </section>

            <section
                v-if="files.length > 0"
                class="combine-workbench"
                :aria-labelledby="listTitleId"
            >
                <header class="combine-list-header">
                    <div class="combine-list-heading">
                        <h2
                            :id="listTitleId"
                            class="combine-list-title"
                        >
                            {{ t('combinePdf.listTitle') }}
                        </h2>
                        <p class="combine-list-meta">
                            {{ filesLabel }}
                        </p>
                    </div>
                    <div class="combine-list-actions">
                        <AppButton
                            v-if="isCompactViewport"
                            color="neutral"
                            variant="outline"
                            icon="i-ph-folder-open"
                            :label="t('combinePdf.addMore')"
                            :disabled="queueMutationLocked"
                            @click="openFileInput"
                        />
                        <AppButton
                            v-if="pendingCombinedResult && !isCombining"
                            color="neutral"
                            variant="outline"
                            size="sm"
                            icon="i-ph-floppy-disk"
                            :label="t('toolbar.saveAs')"
                            @click="savePendingAs"
                        />
                        <AppButton
                            v-if="pendingCombinedResult && !isCombining"
                            color="neutral"
                            variant="ghost"
                            size="sm"
                            icon="i-ph-x-circle"
                            :label="t('combinePdf.discardPending')"
                            @click="discardPendingResult"
                        />
                        <AppButton
                            v-if="files.length > 0"
                            color="neutral"
                            variant="ghost"
                            size="sm"
                            icon="i-ph-trash"
                            :label="t('combinePdf.clear')"
                            :disabled="queueMutationLocked"
                            @click="clearFiles"
                        />
                    </div>
                </header>

                <p
                    class="app-visually-hidden"
                    role="status"
                    aria-live="polite"
                    >{{ reorderAnnouncement }}</p
                >

                <CombinePdfFileList
                    :files="files"
                    :queue-mutation-locked="queueMutationLocked"
                    @move-file="moveFile"
                    @remove-file="removeFile"
                    @reorder="handleReorder"
                >
                    <template
                        v-if="isCompactViewport"
                        #after-list
                    >
                        <CombinePdfOptions
                            v-model="matchImagePageWidths"
                            :disabled="isCombining"
                            show-hint
                        />
                    </template>
                </CombinePdfFileList>

                <div
                    v-if="progress"
                    class="combine-progress"
                    role="status"
                    aria-live="polite"
                    :data-combine-phase="phase"
                >
                    <div class="combine-progress-copy">
                        <span>{{ phase === 'opening' ? t('combinePdf.openingTitle') : t('combinePdf.progressTitle') }}</span>
                        <span v-if="phase !== 'opening'">
                            {{
                                t('combinePdf.progressDetail', {
                                    processed: progress.processed,
                                    total: progress.total,
                                })
                            }}
                        </span>
                    </div>
                    <AppProgressBar :value="phase === 'opening' ? null : progress.percent" />
                </div>

                <CombinePdfOptions
                    v-if="!isCompactViewport"
                    v-model="matchImagePageWidths"
                    :disabled="isCombining"
                />

                <footer class="combine-actions">
                    <p
                        v-if="!isCompactViewport"
                        class="combine-actions-note"
                        >{{ t('combinePdf.outputHint') }}</p
                    >
                    <div class="combine-actions-buttons">
                        <AppButton
                            v-if="phase === 'combining' && canCancel"
                            color="neutral"
                            variant="outline"
                            icon="i-ph-x"
                            :label="t('common.cancel')"
                            @click="cancelCombine"
                        />
                        <AppButton
                            color="primary"
                            icon="i-ph-stack-plus"
                            :loading="isCombining"
                            :label="primaryActionLabel"
                            @click="combineFiles"
                        />
                    </div>
                </footer>
            </section>
        </div>
    </AppToolPageShell>
</template>

<script setup lang="ts">
import { useEventListener } from '@vueuse/core';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import AppToolPageShell from '@app/components/AppToolPageShell.vue';
import { useFailureToast } from '@app/composables/useFailureToast';
import CombinePdfFileList from '@app/modules/combine/components/CombinePdfFileList.vue';
import CombinePdfOptions from '@app/modules/combine/components/CombinePdfOptions.vue';
import type { ICombineFile } from '@app/modules/combine/combineFile';
import { useCombinePdfQueue } from '@app/modules/combine/useCombinePdfQueue';
import { useCombinePdfOperation } from '@app/modules/combine/useCombinePdfOperation';
import { getCombinePdfCapabilities } from '@app/modules/combine/combinePdfFiles';
import { getDocumentKindFromPath } from '@app/utils/supportedDocumentPaths';
import { createBrowserSafeId } from '@app/utils/browserSafe';

const emit = defineEmits<{
    close: [];
    'open-result': [result: TOpenFileResult];
    /** Whether a combine or its result's open is under way. */
    'running-change': [running: boolean];
}>();

function closePage() {
    if (!isCompactViewport.value) {
        cancelCombine();
        emit('close');
    } else if (!queueMutationLocked.value) {
        emit('close');
    }
}

const {
    showBack = true,
    showEyebrow = true,
    showHeader = true,
    embedded = false,
    openResult = undefined,
} = defineProps<{
    showBack?: boolean;
    showEyebrow?: boolean;
    showHeader?: boolean;
    embedded?: boolean;
    openResult?: ((result: TOpenFileResult) => Promise<boolean>) | undefined;
}>();

const { t } = useTypedI18n();
const { presentFailureToast, presentNoticeToast } = useFailureToast();
const { isCompactViewport } = useCompactViewport();
const listTitleId = useId();
const fileInputRef = useTemplateRef<HTMLInputElement>('fileInputRef');
const files = shallowRef<ICombineFile[]>([]);
const matchImagePageWidths = ref(true);
const reorderAnnouncement = ref('');
const isDraggingOver = ref(false);
let dragDepth = 0;
const combineCapabilities = getCombinePdfCapabilities();
const COMBINE_FILE_ACCEPT = combineCapabilities.supportedExtensions.join(',');

const filesLabel = computed(() => t('combinePdf.fileCount', { count: files.value.length }));

function isSupportedCombineFile(file: File) {
    const extension = file.name.toLocaleLowerCase().match(/\.[a-z0-9]+$/u)?.[0] ?? '';
    return combineCapabilities.supportedExtensions.includes(extension) && file.size > 0;
}

function toCombineFile(file: File): ICombineFile {
    return {
        id: createBrowserSafeId(),
        file,
        name: file.name,
        size: file.size,
        kind: getDocumentKindFromPath(file.name),
    };
}

const {
    phase,
    isCombining,
    progress,
    combineError,
    combineFailure,
    pendingCombinedResult,
    queueMutationLocked,
    canCancel,
    combine: combineFiles,
    cancel: cancelCombine,
    savePendingAs,
    discardPendingResult,
} = useCombinePdfOperation({
    files,
    matchImagePageWidths,
    openResult: async (result) => {
        if (openResult) {
            return openResult(result);
        }
        emit('open-result', result);
        return true;
    },
    emitOpenResult: (result) => emit('open-result', result),
    onLosses: (losses) => {
        const [title = '', ...rest] = losses.map((key) => t(key));
        presentNoticeToast({ id: 'combine-losses', tone: 'warning', title, description: rest.join(' ') });
    },
    translate: t,
});

const primaryActionLabel = computed(() => {
    if (phase.value === 'combining') {
        return t('combinePdf.combining');
    }
    if (phase.value === 'opening') {
        return t('combinePdf.opening');
    }
    return pendingCombinedResult.value ? t('common.retry') : t('combinePdf.combineCountAction', { count: files.value.length });
});

const queue = useCombinePdfQueue({
    files,
    isMutationLocked: queueMutationLocked,
    isSupported: isSupportedCombineFile,
    toQueueItem: toCombineFile,
});
const { lastRejectedCount } = queue;
function addFiles(fileList: FileList | File[]) {
    combineError.value = null;
    queue.addFiles(fileList);
    if (lastRejectedCount.value > 0) {
        presentNoticeToast({
            tone: 'warning',
            title: t('combinePdf.title'),
            description: t('combinePdf.unsupportedFiles', { count: lastRejectedCount.value }),
        });
    }
}

// A combine, open or save that fails is told once, when it fails; the queue
// stays as it was so the user can retry.
watch([combineError, combineFailure], ([message, failure]) => {
    if (!message) {
        return;
    }
    if (failure) {
        presentFailureToast({
            failure,
            title: t('combinePdf.title'),
            description: message,
        });
    } else {
        presentNoticeToast({
            tone: 'warning',
            title: t('combinePdf.title'),
            description: message,
        });
    }
});

function openFileInput() {
    if (queueMutationLocked.value) {
        return;
    }
    fileInputRef.value?.click();
}

function handleFileInputChange(event: Event) {
    const input = event.target as HTMLInputElement | null;
    if (input?.files) {
        addFiles(input.files);
    }
    if (input) {
        input.value = '';
    }
}

function resetDragOverlay() {
    dragDepth = 0;
    isDraggingOver.value = false;
}

function handleDragEnter() {
    if (queueMutationLocked.value) {
        return;
    }
    dragDepth += 1;
    isDraggingOver.value = true;
}

function handleDragOver(event: DragEvent) {
    if (queueMutationLocked.value) {
        if (event.dataTransfer) {
            event.dataTransfer.dropEffect = 'none';
        }
        return;
    }
    if (event.dataTransfer) {
        event.dataTransfer.dropEffect = 'copy';
    }
}

function handleDragLeave() {
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) {
        isDraggingOver.value = false;
    }
}

function handleDrop(event: DragEvent) {
    resetDragOverlay();
    if (event.dataTransfer?.files) {
        addFiles(event.dataTransfer.files);
    }
}

function handleWindowDragLeave(event: DragEvent) {
    if (
        typeof window !== 'undefined' &&
        (event.clientX <= 0 || event.clientY <= 0 || event.clientX >= window.innerWidth || event.clientY >= window.innerHeight)
    ) {
        resetDragOverlay();
    }
}

function handleDragCancelKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
        resetDragOverlay();
    }
}

const dragCancelTarget = import.meta.client ? window : undefined;

useEventListener(dragCancelTarget, 'dragend', resetDragOverlay);
useEventListener(dragCancelTarget, 'drop', resetDragOverlay);
useEventListener(dragCancelTarget, 'blur', resetDragOverlay);
useEventListener(dragCancelTarget, 'dragleave', handleWindowDragLeave);
useEventListener(dragCancelTarget, 'keydown', handleDragCancelKeydown);

function clearFiles() {
    if (!queue.clearFiles()) {
        return;
    }
    combineError.value = null;
    progress.value = null;
}

function removeFile(index: number) {
    queue.removeFile(index);
}

function announceReorder(position: number) {
    const file = files.value[position];
    if (!file) {
        return;
    }
    reorderAnnouncement.value = t('combinePdf.reorderAnnouncement', {
        name: file.name,
        position: position + 1,
        total: files.value.length,
    });
}

function moveFile(index: number, delta: -1 | 1) {
    if (queueMutationLocked.value) {
        return;
    }
    const targetIndex = index + delta;
    if (targetIndex < 0 || targetIndex >= files.value.length) {
        return;
    }

    if (!queue.moveFile(index, targetIndex)) {
        return;
    }
    announceReorder(targetIndex);
}

function handleReorder(fromIndex: number, toIndex: number) {
    if (queueMutationLocked.value) {
        return;
    }
    if (!queue.moveFile(fromIndex, toIndex)) {
        return;
    }
    announceReorder(toIndex);
}

watch(queueMutationLocked, (busy) => emit('running-change', busy), { immediate: true });
onBeforeUnmount(() => {
    cancelCombine();
    emit('running-change', false);
});
</script>

<style scoped>
.combine-page {
    --app-start-dropzone-border: color-mix(in oklab, var(--app-border) 78%, var(--app-primary) 22%);
    --app-start-dropzone-bg: color-mix(in oklab, var(--app-bg) 96%, var(--app-primary) 4%);
    --app-combine-rail-min-width: 20rem;
    --app-combine-dropzone-min-height: 22rem;
    --app-combine-empty-dropzone-min-height: 22.5rem;
    --app-combine-workbench-min-height: 28rem;
    --app-combine-compact-dropzone-padding: var(--app-space-5xl) var(--app-space-8xl) var(--app-space-5xl) var(--app-space-9xl);
    --app-combine-compact-dropzone-icon-size: 1.15rem;
    --app-combine-compact-copy-gap: 0.05rem;
}

html.dark .combine-page {
    --app-start-dropzone-border: color-mix(in oklab, var(--app-border) 70%, var(--app-primary) 30%);
    --app-start-dropzone-bg: color-mix(in oklab, var(--app-bg-elevated) 78%, var(--app-primary) 8%);
}

.combine-page {
    display: grid;
    align-items: stretch;
    gap: var(--app-start-main-gap);
    width: min(100%, var(--app-content-width-xl));
    height: 100%;
    min-height: 0;
    margin: 0 auto;
}

.combine-page.is-empty {
    grid-template-columns: minmax(0, 1fr);
    width: min(100%, var(--app-content-width-lg));
}

.combine-page.has-files {
    grid-template-columns: minmax(var(--app-combine-rail-min-width), 0.6fr) minmax(0, 1fr);
}

.combine-dropzone,
.combine-workbench {
    background: var(--app-start-card-bg);
}

.combine-dropzone {
    position: sticky;
    top: 0;
    display: flex;
    align-self: start;
    min-height: var(--app-combine-dropzone-min-height);
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-12xl);
    padding: var(--app-space-15xl);
    border: var(--app-hairline-height) dashed;
    border-radius: var(--app-start-panel-radius);
    border-color: var(--app-start-dropzone-border);
    background: var(--app-start-dropzone-bg);
    text-align: center;
    transition:
        border-color var(--app-transition-fast),
        background-color var(--app-transition-fast);
}

.combine-page.is-empty .combine-dropzone {
    min-height: var(--app-combine-empty-dropzone-min-height);
}

.combine-page.is-empty .combine-dropzone-copy h2 {
    font-family: var(--app-font-display);
    font-size: var(--app-text-size-display);
    font-weight: normal;
    line-height: var(--app-line-height-snug);
}

.combine-page.is-empty .combine-dropzone-copy {
    max-width: var(--app-content-width-sm);
}

.combine-page.is-dragging .combine-dropzone {
    border-color: var(--app-primary);
    background: color-mix(in oklab, var(--app-bg) 88%, var(--app-primary) 12%);
}

.combine-dropzone-art {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--app-text-dimmed);
    transition: color var(--app-transition-fast);
}

.combine-page.is-dragging .combine-dropzone-art {
    color: var(--app-primary);
}

.combine-dropzone-icon {
    width: var(--app-control-height-sm);
    height: var(--app-control-height-sm);
}

.combine-dropzone-copy {
    display: flex;
    max-width: var(--app-content-width-xs);
    flex-direction: column;
    gap: var(--app-space-md);
}

.combine-dropzone-copy h2 {
    margin: 0;
    color: var(--app-text-highlighted);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: 0;
    text-transform: none;
}

.combine-dropzone-copy p {
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

.combine-workbench {
    display: flex;
    min-width: 0;
    min-height: var(--app-combine-workbench-min-height);
    max-height: 100%;
    flex-direction: column;
    overflow: hidden;
}

.combine-list-header {
    display: flex;
    flex: 0 0 auto;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-start-recent-header-gap);
    padding: var(--app-start-recent-header-padding);
}

.combine-list-heading {
    min-width: 0;
}

.combine-list-title {
    margin: 0;
    color: var(--app-text-highlighted);
    font-family: var(--app-font-display);
    font-size: var(--app-text-size-title-lg);
    font-weight: normal;
    letter-spacing: 0;
    text-transform: none;
}

.combine-list-meta {
    margin: var(--app-space-3xs) 0 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
}

.combine-list-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--app-start-recent-controls-gap);
}

.combine-progress {
    display: flex;
    flex-shrink: 0;
    flex-direction: column;
    gap: var(--app-space-2xl);
    border-top: 1px solid var(--app-start-row-divider);
    padding: var(--app-start-footer-padding);
}

.combine-progress-copy {
    display: flex;
    justify-content: space-between;
    gap: var(--app-start-panel-gap);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    font-variant-numeric: tabular-nums;
}

.combine-progress-copy span:first-child {
    color: var(--app-text);
    font-weight: var(--app-font-weight-semibold);
}

.combine-option {
    flex-shrink: 0;
    border-top: 1px solid var(--app-start-row-divider);
    padding: var(--app-start-footer-padding);
}

.combine-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-start-panel-gap);
    flex-shrink: 0;
    position: sticky;
    bottom: 0;
    margin-top: auto;
    border-top: 1px solid var(--app-start-row-divider);
    background: var(--app-start-bg);
    padding: var(--app-start-footer-padding);
}

.combine-actions-note {
    flex: 1 1 auto;
    min-width: 0;
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

.combine-actions-buttons {
    display: flex;
    flex: 0 0 auto;
    align-items: center;
    gap: var(--app-start-recent-controls-gap);
}

@container (max-width: 991px) {
    .combine-page.has-files {
        grid-template-columns: minmax(0, 1fr);
        grid-template-rows: auto minmax(0, 1fr);
    }

    .combine-page.has-files .combine-workbench {
        min-height: 0;
    }

    .combine-page.has-files .combine-dropzone {
        position: static;
        min-height: 0;
        flex-direction: row;
        align-items: center;
        justify-content: flex-start;
        gap: var(--app-space-8xl);
        padding: var(--app-combine-compact-dropzone-padding);
        text-align: left;
    }

    .combine-page.has-files .combine-dropzone-art {
        flex: 0 0 auto;
    }

    .combine-page.has-files .combine-dropzone-icon {
        width: var(--app-combine-compact-dropzone-icon-size);
        height: var(--app-combine-compact-dropzone-icon-size);
    }

    .combine-page.has-files .combine-dropzone-copy {
        max-width: none;
        min-width: 0;
        flex: 1 1 auto;
        gap: var(--app-combine-compact-copy-gap);
    }

    .combine-page.has-files .combine-dropzone-copy p {
        display: none;
    }

    .combine-page.has-files .combine-dropzone :deep(button) {
        flex: 0 0 auto;
    }
}

@container (max-width: 520px) {
    .combine-list-header {
        align-items: stretch;
        flex-direction: column;
    }

    .combine-list-actions {
        justify-content: flex-start;
    }
}

@container (max-width: 430px) {
    .combine-actions {
        align-items: stretch;
        flex-direction: column;
        gap: var(--app-space-3xl);
    }

    .combine-actions-buttons {
        justify-content: flex-end;
        flex-wrap: wrap;
    }
}

html[data-shell-layout='compact'] .combine-page {
    &.has-files {
        grid-template-columns: minmax(0, 1fr);
        grid-template-rows: minmax(0, 1fr);
    }

    &.has-files .combine-dropzone {
        display: none;
    }

    &.is-empty .combine-dropzone {
        min-height: 0;
    }

    &.is-empty .combine-dropzone-art {
        display: none;
    }

    .combine-workbench {
        min-height: 0;
    }

    @container (max-width: 520px) {
        .combine-list-header {
            gap: var(--app-space-3xl);
        }

        .combine-list-actions :deep(button) {
            flex: 1 1 auto;
            justify-content: center;
        }
    }

    & :deep(button:not([role='switch'])) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }

    .combine-actions {
        position: static;
    }

    .combine-actions-buttons {
        width: 100%;
    }

    .combine-actions-buttons :deep(button) {
        flex: 1;
        justify-content: center;
    }
}
</style>
