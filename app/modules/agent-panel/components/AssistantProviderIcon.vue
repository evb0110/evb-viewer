<template>
    <span
        class="assistant-provider-mark"
        :class="`is-${provider}`"
    >
        <AppIcon
            :name="provider === 'claude' ? 'evb:provider-claude' : provider === 'pi' ? 'evb:provider-pi' : 'evb:provider-openai'"
            mode="svg"
            class="assistant-provider-icon"
            aria-hidden="true"
            focusable="false"
        />
        <span
            v-if="badge"
            class="assistant-provider-badge"
            :style="badgeStyle"
            aria-hidden="true"
            >{{ badge }}</span
        >
    </span>
</template>

<script setup lang="ts">
import { assistantAccentForegroundColor, normalizeAssistantAccentColor, type TAssistantDriver } from '@contracts/assistant';

const props = defineProps<{
    provider: TAssistantDriver;
    /** Initials that tell a second instance of the provider apart. */
    badge?: string | undefined;
    accentColor?: string | undefined;
}>();

const badgeStyle = computed(() => {
    const accent = normalizeAssistantAccentColor(props.accentColor);
    if (!accent) {
        return undefined;
    }
    return {
        backgroundColor: accent,
        borderColor: accent,
        color: assistantAccentForegroundColor(accent),
    };
});
</script>

<style scoped>
.assistant-provider-mark {
    --app-assistant-claude-mark: #d97757;
    --app-assistant-provider-badge-size: 0.95em;
    --app-assistant-provider-badge-font-size: 0.42em;
}

.assistant-provider-mark {
    position: relative;
    display: inline-flex;
    flex: 0 0 auto;
    align-items: center;
    justify-content: center;
}

/* T3 Code's brand colors: Claude's coral; the OpenAI mark follows the text. */
.is-claude {
    color: var(--app-assistant-claude-mark);
}

.assistant-provider-badge {
    --provider-badge-right: -0.4em;
    --provider-badge-bottom: -0.35em;
    --provider-badge-padding: 0 0.15em;

    position: absolute;
    right: var(--provider-badge-right);
    bottom: var(--provider-badge-bottom);
    display: flex;
    min-width: var(--app-assistant-provider-badge-size);
    height: var(--app-assistant-provider-badge-size);
    align-items: center;
    justify-content: center;
    padding: var(--provider-badge-padding);
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-full);
    background: var(--app-bg);
    color: var(--app-text-muted);
    font-size: var(--app-assistant-provider-badge-font-size);
    font-weight: 600;
    line-height: 1;
}

.assistant-provider-icon {
    display: inline-block;
    width: var(--app-assistant-provider-icon-size);
    height: var(--app-assistant-provider-icon-size);
    flex: 0 0 auto;
}
</style>
