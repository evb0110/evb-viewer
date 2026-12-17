<template>
    <UCollapsible
        v-model:open="shortcutsOpen"
        :unmount-on-hide="false"
        class="settings-details settings-section"
    >
        <template #default="{ open }">
            <button
                type="button"
                class="settings-section-title is-toggle app-disclosure app-inspector-title"
                :aria-expanded="open ? 'true' : 'false'"
            >
                <UIcon
                    :name="open ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                    class="settings-toggle-icon"
                />
                <span>{{ t('settings.shortcuts') }}</span>
            </button>
        </template>

        <template #content>
            <div class="settings-shortcuts-content">
                <p class="settings-field-hint app-inspector-note">
                    {{ description }}
                </p>
                <div class="settings-shortcut-list">
                    <div
                        v-for="item in items"
                        :key="item.id ?? item.label"
                        class="settings-shortcut-row"
                    >
                        <span class="settings-shortcut-label">{{ item.label }}</span>
                        <span class="settings-shortcut-keys">
                            <UKbd
                                v-for="(part, i) in item.keys"
                                :key="i"
                                class="settings-kbd"
                                size="sm"
                                variant="outline"
                                >{{ part }}</UKbd
                            >
                        </span>
                    </div>
                </div>
            </div>
        </template>
    </UCollapsible>
</template>

<script setup lang="ts">
interface ISettingsShortcutItem {
    id?: string;
    label: string;
    keys: string[];
}

defineProps<{
    description: string;
    items: ISettingsShortcutItem[];
}>();

const { t } = useTypedI18n();
const shortcutsOpen = defineModel<boolean>('open', { required: true });
</script>

<style scoped>
.settings-section-title.is-toggle {
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    align-self: flex-start;
    gap: var(--app-space-lg);
    margin: 0;
    padding: 0;
    border: 0;
    border-radius: var(--app-radius-xs);
    background: transparent;
    color: var(--ui-text-highlighted);
    text-align: start;
}

.settings-section-title.is-toggle:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: 2px;

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: 2px;
    }
}

.settings-toggle-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--ui-text-muted);
}

.settings-shortcuts-content {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-6xl);
}

.settings-shortcut-list {
    display: flex;
    flex-direction: column;
}

.settings-shortcut-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm) var(--app-space-9xl);
    padding: var(--app-space-lg) 0;
}

.settings-shortcut-row + .settings-shortcut-row {
    border-block-start: var(--app-hairline-height) solid color-mix(in oklab, var(--ui-border) 55%, transparent);
}

.settings-shortcut-label {
    min-inline-size: 0;
    font-size: var(--app-text-size-body-sm);
    color: var(--ui-text);
}

.settings-shortcut-keys {
    display: inline-flex;
    flex-shrink: 0;
    gap: var(--app-space-2xs);
    white-space: nowrap;
}

.settings-kbd {
    font-family: var(--app-font-mono);
    text-transform: none;
}

@media (pointer: coarse) {
    .settings-section-title.is-toggle {
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
