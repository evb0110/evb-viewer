<template>
    <AppModal
        :open="open"
        :title="title"
        header-class="app-updates-dialog-header"
        @update:open="handleOpenUpdate"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ description }}
            </span>
        </template>

        <template #body>
            <div class="app-updates-body">
                <p
                    class="app-updates-text"
                    role="status"
                >
                    {{ description }}
                </p>
                <AppProgressBar
                    v-if="phase === 'checking' && !ready"
                    :value="null"
                    :aria-label="title"
                />
            </div>
        </template>

        <template #footer="{ close }">
            <template v-if="available || ready">
                <AppButton
                    :label="t('updates.deferAction')"
                    color="neutral"
                    variant="ghost"
                    @click="handleDefer"
                />
                <AppButton
                    :label="
                        available ? t('updates.downloadAction') : t(webUpdate ? 'updates.installAction' : 'updates.systemInstallAction')
                    "
                    color="primary"
                    @click="available ? handleDownload() : handleInstall()"
                />
            </template>
            <template v-else>
                <AppButton
                    :label="t('settings.close')"
                    color="neutral"
                    variant="outline"
                    @click="close"
                />
            </template>
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import type { TAppUpdatePhase } from '@contracts/updatesPlatformFeature';
import AppProgressBar from '@app/components/AppProgressBar.vue';

defineProps<{
    open: boolean;
    phase: TAppUpdatePhase;
    title: string;
    description: string;
    available: boolean;
    ready: boolean;
    webUpdate?: boolean;
}>();

const emit = defineEmits<{
    'update:open': [open: boolean];
    defer: [];
    download: [];
    install: [];
}>();

const { t } = useTypedI18n();

function handleOpenUpdate(open: boolean) {
    emit('update:open', open);
}

function handleDefer() {
    emit('defer');
}

function handleDownload() {
    emit('download');
}

function handleInstall() {
    emit('install');
}
</script>

<style scoped>
/* At large Android text sizes the title must not shrink behind the scrollable body. */
:global(.app-updates-dialog-header) {
    flex-shrink: 0;
}

:global(.app-updates-dialog-header .app-modal__title) {
    line-height: var(--app-line-height-tight);
}

.app-updates-text {
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.app-updates-body {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-9xl);
}
</style>
