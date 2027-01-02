<template>
    <AppModal
        :open="visible"
        :title="confirmDiscard ? t('tabs.unsavedChanges') : t('combinePdf.scanPages')"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :dismissible="!queueMutationLocked"
        :close="!queueMutationLocked"
        @update:open="if (!$event) requestClose();"
    >
        <template
            v-if="isCompactViewport && !queueMutationLocked"
            #close
        >
            <AppButton
                class="app-task-back"
                icon="i-ph-arrow-left"
                :aria-label="t('common.back')"
                variant="ghost"
                color="neutral"
            />
        </template>
        <template #description>
            <span class="app-visually-hidden">{{ t('combinePdf.previewScan') }}</span>
        </template>
        <template #body>
            <div class="camera-body">
                <video
                    v-if="stream"
                    :srcObject="stream"
                    playsinline
                    autoplay
                    muted
                    class="camera-view"
                />
                <p
                    v-if="failed || !canUseCamera"
                    role="status"
                    >{{ t('combinePdf.cameraUnavailable') }}</p
                >
                <div
                    v-if="!queueMutationLocked && !confirmDiscard"
                    class="camera-actions"
                >
                    <AppButton
                        v-if="canUseCamera"
                        data-camera-start
                        :loading="busy"
                        icon="i-ph-scan"
                        :label="stream ? t('combinePdf.takePhoto') : t('combinePdf.startCamera')"
                        @click="stream ? capture() : start()"
                    />
                    <AppButton
                        v-if="hasTorch"
                        color="neutral"
                        :variant="torch ? 'solid' : 'outline'"
                        :aria-pressed="torch"
                        :label="t('combinePdf.torch')"
                        @click="toggleTorch"
                    />
                    <input
                        ref="input"
                        type="file"
                        accept="image/*"
                        capture="environment"
                        hidden
                        data-camera-input
                        @change="onFile"
                    />
                    <AppButton
                        color="neutral"
                        variant="outline"
                        icon="i-ph-image"
                        :label="t('combinePdf.usePhoto')"
                        @click="chooseFile"
                    />
                </div>
                <ol
                    v-if="files.length"
                    class="camera-tray"
                >
                    <li
                        v-for="(page, index) in files"
                        :key="page.id"
                        data-camera-page
                    >
                        <img
                            :src="page.url"
                            alt=""
                            loading="lazy"
                        />
                        <span>{{ index + 1 }}</span>
                        <AppButton
                            color="neutral"
                            variant="ghost"
                            icon="i-ph-x"
                            :disabled="queueMutationLocked || confirmDiscard"
                            :aria-label="t('combinePdf.removeFile') + ' ' + (index + 1)"
                            @click="removePage(page.id)"
                        />
                    </li>
                </ol>
                <div
                    v-if="progress"
                    class="camera-progress"
                    role="status"
                    aria-live="polite"
                    :data-combine-phase="phase"
                >
                    <span>
                        {{ phase === 'opening' ? t('combinePdf.openingTitle') : t('combinePdf.progressTitle') }}
                        <template v-if="phase !== 'opening'">
                            {{ t('combinePdf.progressDetail', { processed: progress.processed, total: progress.total }) }}
                        </template>
                    </span>
                    <AppProgressBar :value="phase === 'opening' ? null : progress.percent" />
                </div>
                <p
                    v-if="invalid || combineError"
                    role="alert"
                    >{{ combineError || t('errors.file.invalid') }}</p
                >
            </div>
        </template>
        <template #footer>
            <AppButton
                v-if="confirmDiscard || phase === 'combining'"
                color="neutral"
                variant="outline"
                :label="t('common.cancel')"
                @click="confirmDiscard ? (confirmDiscard = false) : cancel()"
            />
            <AppButton
                v-if="pendingCombinedResult && !isCombining"
                color="neutral"
                variant="outline"
                icon="i-ph-floppy-disk"
                :label="t('toolbar.saveAs')"
                @click="savePendingAs"
            />
            <AppButton
                v-if="confirmDiscard || (pendingCombinedResult && !isCombining)"
                color="neutral"
                variant="ghost"
                :label="t('combinePdf.discardPending')"
                @click="confirmDiscard ? emit('close') : discardPendingResult()"
            />
            <AppButton
                v-if="!confirmDiscard"
                data-camera-preview
                :disabled="!files.length || busy"
                :loading="isCombining"
                :label="pendingCombinedResult ? t('common.retry') : t('combinePdf.previewScan')"
                @click="preview"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import { useCombinePdfOperation } from '@app/modules/combine/useCombinePdfOperation';
import { useDocumentCamera } from '@app/modules/combine/useDocumentCamera';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { createBrowserSafeId } from '@app/utils/browserSafe';

const props = defineProps<{ visible: boolean; openResult: (result: TOpenFileResult) => Promise<boolean> }>();
const emit = defineEmits<{ close: []; 'running-change': [running: boolean] }>();
const { t } = useTypedI18n();
const { isCompactViewport } = useCompactViewport();
const input = useTemplateRef<HTMLInputElement>('input');
const files = shallowRef<Array<{ id: string; file: File; name: string; url: string }>>([]);
const invalid = ref(false);
const confirmDiscard = ref(false);
const { canUseCamera, busy, failed, stream, hasTorch, torch, start, capture, stop, toggleTorch } = useDocumentCamera(
    toRef(props, 'visible'),
    addPage,
);
const {
    combine,
    isCombining,
    phase,
    progress,
    combineError,
    pendingCombinedResult,
    queueMutationLocked,
    savePendingAs,
    discardPendingResult,
    cancel,
} = useCombinePdfOperation({
    files,
    openResult: props.openResult,
    emitOpenResult: () => emit('close'),
    translate: t,
});
watch(queueMutationLocked, (running) => emit('running-change', running), { flush: 'sync' });
useBackDismissal(() => props.visible && isCompactViewport.value && !queueMutationLocked.value, requestClose);

function requestClose() {
    if (!queueMutationLocked.value) {
        if (files.value.length) {
            confirmDiscard.value = !confirmDiscard.value;
        } else {
            emit('close');
        }
    }
}

function chooseFile() {
    stop();
    input.value?.click();
}

function onFile() {
    const source = input.value;
    const file = source?.files?.[0];
    if (source && file) {
        addPage(file);
        source.value = '';
    }
}

function addPage(blob: Blob) {
    if (queueMutationLocked.value) {
        return;
    }
    const extension = new Map([
        ['image/jpeg', 'jpg'],
        ['image/png', 'png'],
        ['image/webp', 'webp'],
    ]).get(blob.type);
    invalid.value = !extension || !blob.size;
    if (invalid.value) {
        return;
    }
    combineError.value = null;
    const id = createBrowserSafeId();
    const file = new File([blob], `scan-${id}.${extension}`, { type: blob.type });
    files.value = [...files.value, { id, file, name: file.name, url: URL.createObjectURL(file) }];
}

function removePage(id: string) {
    files.value = files.value.filter((page) => page.id !== id);
}

watch(
    files,
    (current, previous) => {
        const kept = new Set(current.map((page) => page.id));
        for (const page of previous) {
            if (!kept.has(page.id)) {
                URL.revokeObjectURL(page.url);
            }
        }
    },
    { flush: 'sync' },
);

async function preview() {
    stop();
    await combine();
    if (!files.value.length) {
        emit('close');
    }
}

onScopeDispose(() => {
    cancel();
    emit('running-change', false);
    for (const page of files.value) {
        URL.revokeObjectURL(page.url);
    }
});
</script>

<style scoped>
.camera-body {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-md);
}

.camera-view {
    width: 100%;
    max-height: 40dvh;
    object-fit: contain;
}

.camera-actions,
.camera-tray,
.camera-tray li {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.camera-actions {
    flex-wrap: wrap;
}

.camera-progress {
    display: grid;
    gap: var(--app-space-xs);
}

.camera-tray {
    overflow-x: auto;
}

.camera-tray li {
    flex: none;
    flex-direction: column;
}

.camera-tray img {
    width: calc(2 * var(--app-document-icon-width));
    height: calc(2 * var(--app-document-icon-height));
    object-fit: contain;
}

@media (width <= 640px), (pointer: coarse) {
    .camera-actions :deep(button),
    .camera-tray :deep(button) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
