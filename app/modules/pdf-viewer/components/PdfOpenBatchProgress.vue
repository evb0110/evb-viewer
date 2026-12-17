<template>
    <div
        class="batch-progress"
        role="status"
        aria-live="polite"
    >
        <div class="batch-progress-status">
            <AppSpinner
                size="sm"
                tone="inherit"
            />
            <AppTooltip
                :text="title"
                usefulness="overflow"
            >
                <span class="batch-progress-title">{{ title }}</span>
            </AppTooltip>
        </div>
        <AppTooltip
            v-if="subtitle"
            :text="subtitle"
            usefulness="overflow"
        >
            <p class="batch-progress-subtitle">
                {{ subtitle }}
            </p>
        </AppTooltip>
        <p
            v-if="detail"
            class="batch-progress-detail"
        >
            {{ detail }}
        </p>
        <AppProgressBar
            :value="percent"
            class="batch-progress-bar"
        />
        <p
            class="batch-progress-eta"
            :aria-hidden="etaText ? undefined : 'true'"
        >
            {{ etaText }}
        </p>
        <div
            v-if="primaryActionLabel || secondaryActionLabel"
            class="batch-progress-actions"
        >
            <AppButton
                v-if="primaryActionLabel"
                color="primary"
                variant="soft"
                size="sm"
                icon="i-ph-arrow-square-out"
                :loading="primaryActionLoading"
                :disabled="primaryActionLoading"
                :label="primaryActionLabel"
                @click="emit('primary-action')"
            />
            <AppButton
                v-if="secondaryActionLabel"
                color="neutral"
                variant="ghost"
                size="sm"
                :disabled="primaryActionLoading"
                :label="secondaryActionLabel"
                @click="emit('secondary-action')"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import AppProgressBar from '@app/components/AppProgressBar.vue';
import AppSpinner from '@app/components/AppSpinner.vue';

const {
    title,
    subtitle = null,
    detail = null,
    percent = null,
    etaText = null,
    primaryActionLabel = null,
    primaryActionLoading = false,
    secondaryActionLabel = null,
} = defineProps<{
    title: string;
    subtitle?: string | null | undefined;
    detail?: string | null | undefined;
    percent?: number | null | undefined;
    etaText?: string | null | undefined;
    primaryActionLabel?: string | null | undefined;
    primaryActionLoading?: boolean | undefined;
    secondaryActionLabel?: string | null | undefined;
}>();

const emit = defineEmits<{
    'primary-action': [];
    'secondary-action': [];
}>();
</script>

<style scoped>
.batch-progress {
    --app-empty-state-margin: 2rem;
}

.batch-progress {
    width: min(100%, var(--app-content-width-md));
    margin: var(--app-empty-state-margin) auto;
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-2xl);
    background: var(--app-bg-elevated);
    padding: var(--app-space-9xl) var(--app-space-12xl);
}

.batch-progress-status {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
    color: var(--app-text);
    font-size: var(--app-text-size-body);
}

.batch-progress-title {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.batch-progress-subtitle,
.batch-progress-detail,
.batch-progress-eta {
    min-block-size: 1lh;
    margin: var(--app-space-3xl) 0 0;
    font-size: var(--app-text-size-kicker);
}

.batch-progress-subtitle {
    color: var(--app-text-dimmed);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.batch-progress-detail {
    color: var(--app-text-muted);
}

.batch-progress-bar {
    margin-top: var(--app-space-4xl);
}

.batch-progress-eta {
    color: var(--app-text-dimmed);
}

.batch-progress-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xl);
    margin-top: var(--app-space-6xl);
}
</style>
