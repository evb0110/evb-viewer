<template>
    <AppModal
        :open="open"
        :title="dialogTitle"
        @update:open="handleOpenUpdate"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ dialogDescription }}
            </span>
        </template>

        <template #body>
            <p class="dirty-tab-text">
                {{ dialogDescription }}
            </p>
        </template>

        <template #footer="{ close }">
            <AppButton
                :label="t('tabs.discardChanges')"
                class="discard-changes"
                color="error"
                variant="ghost"
                :disabled="isResolving"
                @click="handleDiscard"
            />
            <AppButton
                :label="t('common.cancel')"
                color="neutral"
                variant="ghost"
                @click="close"
            />
            <AppButton
                :label="t('status.saveChanges')"
                color="primary"
                :disabled="isResolving"
                @click="handleSave"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { whenever } from '@vueuse/core';
import type { TDirtyCloseDialogMode } from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';

const {
    mode = 'tab',
    open,
    targetName,
} = defineProps<{
    mode?: TDirtyCloseDialogMode;
    open: boolean;
    targetName: string;
}>();

const emit = defineEmits<{
    'update:open': [open: boolean];
    discard: [];
    save: [];
}>();

const { t } = useTypedI18n();
const isResolving = ref(false);
const dialogTitle = computed(() => (mode === 'window' ? t('tabs.confirmCloseWindowDirtyTitle') : t('tabs.confirmCloseDirtyTitle')));
const dialogDescription = computed(() =>
    mode === 'window' ? t('tabs.confirmCloseWindowDirtyDescription') : t('tabs.confirmCloseDirtyDescription', { name: targetName }),
);

whenever(
    () => open,
    () => {
        isResolving.value = false;
    },
);

function handleOpenUpdate(open: boolean) {
    emit('update:open', open);
}

function handleDiscard() {
    if (isResolving.value) {
        return;
    }
    isResolving.value = true;
    emit('discard');
}

function handleSave() {
    if (isResolving.value) {
        return;
    }
    isResolving.value = true;
    emit('save');
}
</script>

<style scoped>
.discard-changes {
    margin-inline-end: auto;
}

.dirty-tab-text {
    overflow-wrap: anywhere;
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}
</style>
