<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.updates') }}</legend>
        <SettingsFormField
            v-if="channelState?.supported"
            :label="t('updates.channel')"
            :help="t(systemInstaller ? 'updates.androidChannelHelp' : 'updates.channelHelp')"
        >
            <AppSegmentedControl
                :group-label="t('updates.channel')"
                :model-value="channelState.channel"
                :items="channelOptions"
                :disabled="isChangingChannel || isCheckInProgress || status.phase === 'downloading' || status.phase === 'installing'"
                @update:model-value="selectChannel"
            />
        </SettingsFormField>
        <p
            v-if="channelState?.buildChannel === 'nightly'"
            class="settings-field-hint"
        >
            {{ t('about.version', { version: appVersion }) }}
            <UBadge
                size="xs"
                variant="subtle"
                >{{ t('updates.nightly') }}</UBadge
            >
        </p>
        <!-- Two stable rows in every phase: a status line, then the actions or progress. -->
        <p
            class="settings-updates-status"
            role="status"
            >{{ statusText }}</p
        >
        <div class="settings-updates-actions">
            <template v-if="status.phase === 'downloading'">
                <AppProgressBar
                    class="settings-updates-progress"
                    :value="downloadPercent"
                />
                <UButton
                    v-if="systemInstaller && status.androidCanCancel"
                    :label="t('androidShell.cancel')"
                    color="neutral"
                    variant="outline"
                    :disabled="isChangingChannel"
                    @click="emit('defer')"
                />
            </template>
            <template v-else-if="status.phase === 'downloaded'">
                <UButton
                    :label="t(usesPackageInstaller(status) ? 'updates.systemInstallAction' : 'updates.installAction')"
                    color="primary"
                    :disabled="isChangingChannel"
                    @click="emit('install')"
                />
                <UButton
                    v-if="!systemInstaller"
                    :label="t('updates.skipAction')"
                    color="neutral"
                    variant="outline"
                    :disabled="isChangingChannel"
                    @click="emit('skip')"
                />
            </template>
            <template v-else-if="isDownloadable">
                <UButton
                    :label="t('updates.downloadAction')"
                    color="primary"
                    :disabled="isChangingChannel"
                    @click="emit('download')"
                />
                <UButton
                    v-if="!systemInstaller"
                    :label="t('updates.skipAction')"
                    color="neutral"
                    variant="outline"
                    :disabled="isChangingChannel"
                    @click="emit('skip')"
                />
            </template>
            <UButton
                v-if="canCheck"
                :label="isCheckInProgress ? t('updates.checkingAction') : t('settings.checkForUpdates')"
                color="neutral"
                variant="outline"
                :loading="isCheckInProgress"
                :disabled="isChangingChannel || isCheckInProgress"
                @click="emit('check')"
            />
        </div>
    </fieldset>
</template>

<script setup lang="ts">
import { usesSystemUpdateInstaller } from '@app/utils/platform';
import { isReturningToStable, updateReadyDescription, updateFailureDescription, usesPackageInstaller } from '@app/utils/platformUpdates';
import { clamp } from 'es-toolkit/math';
import type { IAppUpdateChannelState, IAppUpdateStatus, TAppUpdateChannel } from '@contracts/updatesPlatformFeature';
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import SettingsFormField from '@app/components/settings/SettingsFormField.vue';
import AppProgressBar from '@app/components/AppProgressBar.vue';

const {
    isChangingChannel = false,
    isCheckInProgress,
    status,
    channelState,
    appVersion = '',
} = defineProps<{
    channelState?: IAppUpdateChannelState | null;
    appVersion?: string;
    isChangingChannel?: boolean;
    isCheckInProgress: boolean;
    status: IAppUpdateStatus;
}>();

const emit = defineEmits<{
    channel: [value: TAppUpdateChannel];
    check: [];
    download: [];
    defer: [];
    install: [];
    skip: [];
}>();

const { t } = useTypedI18n();
const systemInstaller = usesSystemUpdateInstaller();

const channelOptions = computed(() => [
    { label: t('updates.stable'), value: 'stable' },
    { label: t('updates.nightly'), value: 'nightly' },
]);

function selectChannel(value: string) {
    if ((value === 'stable' || value === 'nightly') && value !== channelState?.channel) {
        emit('channel', value);
    }
}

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
        (status.phase !== 'downloading' || (systemInstaller && status.origin === 'auto')) &&
        status.phase !== 'installing' &&
        (systemInstaller || (status.phase !== 'downloaded' && !isDownloadable.value)),
);
const statusText = computed(() => {
    if (systemInstaller && (status.phase === 'error' || status.phase === 'unsupported')) {
        return updateFailureDescription(status, t);
    }
    if (isReturningToStable(channelState) && (status.phase === 'idle' || status.phase === 'no-update')) {
        return t('updates.waitForStable', { version: appVersion });
    }
    switch (status.phase) {
        case 'downloading':
            return downloadPercent.value === null
                ? t('updates.preparingStatus')
                : t('updates.downloadingDescription', { version: versionLabel.value, percent: downloadPercent.value });
        case 'installing':
            return t(usesPackageInstaller(status) ? 'updates.systemInstalling' : 'updates.restartingStatus');
        case 'downloaded':
            return updateReadyDescription(status, t);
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
