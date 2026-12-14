<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.updates') }}</legend>
        <!-- Two stable rows in every phase: a status line, then the actions or progress. -->
        <p
            class="settings-updates-status"
            role="status"
            >{{ statusText }}</p
        >
        <div class="settings-updates-actions">
            <AppProgressBar
                v-if="status.phase === 'downloading'"
                class="settings-updates-progress"
                :value="downloadPercent"
            />
            <template v-else-if="status.phase === 'downloaded'">
                <UButton
                    :label="t(systemInstaller ? 'updates.systemInstallAction' : 'updates.installAction')"
                    color="primary"
                    @click="emit('install')"
                />
                <UButton
                    v-if="!systemInstaller"
                    :label="t('updates.skipAction')"
                    color="neutral"
                    variant="outline"
                    @click="emit('skip')"
                />
            </template>
            <template v-else-if="isDownloadable">
                <UButton
                    :label="t('updates.downloadAction')"
                    color="primary"
                    @click="emit('download')"
                />
                <UButton
                    v-if="!systemInstaller"
                    :label="t('updates.skipAction')"
                    color="neutral"
                    variant="outline"
                    @click="emit('skip')"
                />
            </template>
            <UButton
                v-if="canCheck"
                :label="isCheckInProgress ? t('updates.checkingAction') : t('settings.checkForUpdates')"
                color="neutral"
                variant="outline"
                :loading="isCheckInProgress"
                :disabled="isCheckInProgress"
                @click="emit('check')"
            />
        </div>
    </fieldset>
</template>

<script setup lang="ts">
import { usesSystemUpdateInstaller } from '@app/utils/platform';
import { updateReadyDescription } from '@app/utils/platformUpdates';
import { clamp } from 'es-toolkit/math';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import AppProgressBar from '@app/components/AppProgressBar.vue';

const { isCheckInProgress, status } = defineProps<{
    isCheckInProgress: boolean;
    status: IAppUpdateStatus;
}>();

const emit = defineEmits<{
    check: [];
    download: [];
    install: [];
    skip: [];
}>();

const { t } = useTypedI18n();
const systemInstaller = usesSystemUpdateInstaller();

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
// A signed web bundle can already be staged when the user explicitly checks
// for a full app update. Keep that action reachable without discarding it.
const canCheck = computed(
    () =>
        status.phase !== 'downloading' &&
        status.phase !== 'installing' &&
        (systemInstaller || (status.phase !== 'downloaded' && !isDownloadable.value)),
);
const statusText = computed(() => {
    switch (status.phase) {
        case 'downloading':
            return downloadPercent.value === null
                ? t('updates.preparingStatus')
                : t('updates.downloadingDescription', { version: versionLabel.value, percent: downloadPercent.value });
        case 'installing':
            return t(systemInstaller ? 'updates.systemInstalling' : 'updates.restartingStatus');
        case 'downloaded':
            return updateReadyDescription(status, t);
        case 'error':
            if (systemInstaller) {
                return t(status.reason === 'download-failed' ? 'updates.downloadFailed' : 'updates.errorTitle');
            }
            return isDownloadable.value ? t('updates.offerDescription', { version: versionLabel.value }) : '';
        case 'no-update':
            return t('updates.upToDateDescription', { version: versionLabel.value });
        default:
            return isDownloadable.value ? t('updates.offerDescription', { version: versionLabel.value }) : '';
    }
});
</script>

<style scoped>
.settings-updates-status {
    min-block-size: 1lh;
    margin: 0;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-body-sm);
}

.settings-updates-actions {
    --app-settings-action-row-min-height: var(--app-control-height-sm);

    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-md);
    min-block-size: var(--app-settings-action-row-min-height);
}

.settings-updates-progress {
    flex: 1 1 100%;
    max-inline-size: var(--app-content-width-sm);
}
</style>
