<template>
    <section
        v-if="instance && instance.state !== 'ready' && statusKey !== dismissedKey"
        class="provider-banner"
        :class="{ 'is-checking': instance.state === 'checking' }"
        :role="instance.state === 'checking' ? 'status' : 'alert'"
    >
        <template v-if="instance.state === 'checking'">
            <AppIcon name="i-ph-circle-notch" />
            <span>{{ t('assistant.checkingInstance', { label: instance.label }) }}</span>
            <span
                v-if="instance.message"
                class="provider-progress"
                >{{ instance.message }}</span
            >
            <AppButton
                :aria-label="t('assistant.refresh')"
                icon="i-ph-arrows-clockwise"
                size="xs"
                color="neutral"
                variant="ghost"
                :disabled="busy"
                @click="emit('refresh')"
            />
        </template>
        <template v-else>
            <header class="provider-header">
                <strong>{{ instance.label }}</strong>
                <AppButton
                    :aria-label="t('assistant.dismissStatus')"
                    icon="i-ph-x"
                    size="xs"
                    color="neutral"
                    variant="ghost"
                    @click="dismissedKey = statusKey"
                />
            </header>
            <p v-if="instance.state === 'disabled'">{{ t('assistant.instanceDisabled') }}</p>
            <p
                v-if="instance.message"
                class="provider-message"
                >{{ instance.message }}</p
            >
            <div class="provider-actions">
                <AppButton
                    :label="t('assistant.refresh')"
                    icon="i-ph-arrows-clockwise"
                    size="xs"
                    color="neutral"
                    variant="ghost"
                    :disabled="busy"
                    @click="emit('refresh')"
                />
            </div>
        </template>
    </section>
</template>

<script setup lang="ts">
import type { IAssistantInstanceStatus } from '@contracts/assistant';
import { useTypedI18n } from '@app/composables/useTypedI18n';

const { instance, busy = false } = defineProps<{
    instance: IAssistantInstanceStatus | null;
    busy?: boolean;
}>();
const emit = defineEmits<{
    refresh: [];
}>();
const { t } = useTypedI18n();
// A dismissed status stays hidden until the instance reports something new.
const dismissedKey = ref<string | null>(null);
const statusKey = computed(() => (instance ? `${instance.id}:${instance.state}:${instance.message ?? ''}` : null));
</script>

<style scoped>
.provider-banner {
    flex: 0 0 auto;
    min-width: 0;
    max-height: var(--app-assistant-banner-max-height);
    margin: var(--app-space-9xl) var(--app-space-9xl) 0;
    padding: var(--app-space-9xl);
    overflow: auto;
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-3xl);
    background: var(--app-bg-elevated);
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    user-select: text;
}

.provider-banner.is-checking {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-lg);
    padding: var(--app-space-sm) 0;
    border: 0;
    background: none;
    color: var(--app-text-muted);
}

.provider-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm);
}

.provider-message {
    margin: var(--app-space-lg) 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
}

.provider-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
}

.provider-progress {
    overflow-wrap: anywhere;
}

.provider-banner a {
    color: var(--app-primary);
    overflow-wrap: anywhere;
}
</style>
