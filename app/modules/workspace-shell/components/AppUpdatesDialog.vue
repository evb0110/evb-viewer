<template>
    <UModal
        :open="open"
        :title="title"
        :ui="systemInstaller ? androidDialogUi : {}"
        @update:open="handleOpenUpdate"
    >
        <template #description>
            <span class="sr-only">
                {{ description }}
            </span>
        </template>

        <template #body>
            <div class="flex flex-col gap-3">
                <p class="text-sm text-muted">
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
                <UButton
                    :label="t('updates.deferAction')"
                    color="neutral"
                    variant="outline"
                    @click="handleDefer"
                />
                <UButton
                    v-if="!systemInstaller"
                    :label="t('updates.skipAction')"
                    color="neutral"
                    variant="outline"
                    @click="handleSkip"
                />
                <UButton
                    :label="
                        available
                            ? t('updates.downloadAction')
                            : t(systemInstaller && !webUpdate ? 'updates.systemInstallAction' : 'updates.installAction')
                    "
                    color="primary"
                    @click="available ? handleDownload() : handleInstall()"
                />
            </template>
            <template v-else>
                <UButton
                    :label="t('settings.close')"
                    color="neutral"
                    variant="outline"
                    @click="close"
                />
            </template>
        </template>
    </UModal>
</template>

<script setup lang="ts">
import { usesSystemUpdateInstaller } from '@app/utils/platform';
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
    skip: [];
    install: [];
}>();

const { t } = useTypedI18n();
const systemInstaller = usesSystemUpdateInstaller();
// At large Android text sizes the title must not shrink behind the scrollable body.
const androidDialogUi = {
    header: 'shrink-0',
    title: 'leading-tight',
} as const;

function handleOpenUpdate(open: boolean) {
    emit('update:open', open);
}

function handleDefer() {
    emit('defer');
}

function handleSkip() {
    emit('skip');
}

function handleDownload() {
    emit('download');
}

function handleInstall() {
    emit('install');
}
</script>
