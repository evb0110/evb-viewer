<template>
    <fieldset class="settings-section flex flex-col gap-2.5">
        <legend class="settings-section-title">{{ t('settings.updates') }}</legend>
        <template v-if="status.phase === 'downloading'">
            <p class="settings-updates-status">
                {{
                    downloadPercent === null
                        ? t('updates.preparingStatus')
                        : t('updates.downloadingDescription', {
                              version: versionLabel,
                              percent: downloadPercent,
                          })
                }}
            </p>
            <AppProgressBar :value="downloadPercent" />
        </template>
        <p
            v-else-if="status.phase === 'installing'"
            class="settings-updates-status"
        >
            {{ t('updates.restartingStatus') }}
        </p>
        <template v-else-if="status.phase === 'downloaded'">
            <p class="settings-updates-status">
                {{ t('updates.readyDescription', {version: versionLabel}) }}
            </p>
            <div class="settings-updates-actions">
                <UButton
                    :label="t('updates.installAction')"
                    color="primary"
                    @click="emit('install')"
                />
                <UButton
                    :label="t('updates.skipAction')"
                    color="neutral"
                    variant="outline"
                    @click="emit('skip')"
                />
            </div>
        </template>
        <template v-else-if="isDownloadable">
            <p class="settings-updates-status">
                {{ t('updates.offerDescription', {version: versionLabel}) }}
            </p>
            <div class="settings-updates-actions">
                <UButton
                    :label="t('updates.downloadAction')"
                    color="primary"
                    @click="emit('download')"
                />
                <UButton
                    :label="t('updates.skipAction')"
                    color="neutral"
                    variant="outline"
                    @click="emit('skip')"
                />
            </div>
        </template>
        <template v-else>
            <p
                v-if="status.phase === 'no-update'"
                class="settings-updates-status"
            >
                {{ t('updates.upToDateDescription', {version: versionLabel}) }}
            </p>
            <UButton
                :label="isCheckInProgress ? t('updates.checkingAction') : t('settings.checkForUpdates')"
                color="neutral"
                variant="outline"
                :loading="isCheckInProgress"
                :disabled="isCheckInProgress"
                @click="emit('check')"
            />
        </template>
    </fieldset>
</template>

<script setup lang="ts">
import {clamp} from 'es-toolkit/math';
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';
import AppProgressBar from '@app/components/AppProgressBar.vue';

const {isCheckInProgress, status} = defineProps<{
    isCheckInProgress: boolean;
    status: IAppUpdateStatus;
}>();

const emit = defineEmits<{
    check: [];
    download: [];
    install: [];
    skip: [];
}>();

const {t} = useTypedI18n();

const versionLabel = computed(() => status.version ?? t('updates.unknownVersion'));
// No percentage yet while the download is being prepared: the bar is indeterminate.
const downloadPercent = computed(() => {
    if (typeof status.percent !== 'number' || !Number.isFinite(status.percent)) {
        return null;
    }
    return clamp(Math.round(status.percent), 0, 100);
});
const isDownloadable = computed(
    () => status.phase === 'available' || (status.phase === 'error' && status.reason === 'download-failed' && Boolean(status.version)),
);
</script>

<style scoped>
.settings-updates-status {
    margin: 0;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-body-sm);
}

.settings-updates-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-md);
}
</style>
