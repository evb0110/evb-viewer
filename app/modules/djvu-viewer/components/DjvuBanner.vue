<template>
    <div class="djvu-banner-anchor">
        <div class="djvu-banner">
            <div class="djvu-banner-content">
                <AppIcon
                    name="i-ph-info"
                    class="djvu-banner-icon"
                />
                <AppTooltip
                    :text="t('djvu.bannerHint')"
                    usefulness="overflow"
                >
                    <span class="djvu-banner-text">
                        {{ t('djvu.bannerHint') }}
                    </span>
                </AppTooltip>
                <div class="djvu-banner-actions">
                    <AppButton
                        :label="t('djvu.convertToPdf')"
                        class="djvu-banner-convert"
                        data-focus-restore="djvu-convert"
                        variant="soft"
                        color="primary"
                        size="xs"
                        @click="convert"
                    />
                    <AppButton
                        icon="i-ph-x"
                        variant="ghost"
                        color="neutral"
                        size="xs"
                        :aria-label="t('common.close')"
                        class="djvu-banner-close"
                        @click="dismiss"
                    />
                </div>
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
const { t } = useTypedI18n();

const emit = defineEmits<{
    convert: [];
    dismiss: [];
}>();

function convert() {
    emit('convert');
}

function dismiss() {
    emit('dismiss');
}
</script>

<style scoped>
.djvu-banner-anchor {
    position: relative;
    height: 0;
    z-index: var(--app-z-document-status);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .djvu-banner-anchor {
        height: auto;
        flex: none;
        margin-block-start: var(--app-compact-topbar-inset);
    }
}

.djvu-banner {
    position: absolute;
    top: var(--app-space-lg);
    left: 50%;
    transform: translateX(-50%);
    container-name: djvu-banner;
    container-type: inline-size;
    inline-size: min(90%, 54rem);
    pointer-events: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .djvu-banner {
        position: static;
        inset-block-start: auto;
        transform: none;
        inline-size: 100%;
    }
}

.djvu-banner-content {
    display: flex;
    align-items: center;
    gap: var(--app-space-xl);
    inline-size: fit-content;
    max-inline-size: 100%;
    margin-inline: auto;
    pointer-events: auto;
    padding: var(--app-space-sm) var(--app-space-lg);
    background: color-mix(in srgb, var(--app-bg-elevated) 88%, transparent);
    backdrop-filter: blur(var(--app-backdrop-blur-md));
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-full);
    box-shadow: var(--app-shadow-popup);
    font-size: var(--app-text-size-body-sm);
    line-height: var(--app-line-height-snug);
    white-space: nowrap;
}

html.app-low-graphics .djvu-banner-content {
    backdrop-filter: none;
}

.djvu-banner-icon {
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    color: var(--app-primary);
    flex-shrink: 0;
}

.djvu-banner-text {
    flex: 1;
    min-width: 0;
    padding-block: var(--app-space-2xs);
    color: var(--app-text-muted);
    font-variant-numeric: tabular-nums;
    line-height: var(--app-line-height-body);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.djvu-banner-actions {
    display: flex;
    flex-shrink: 0;
    align-items: center;
    gap: var(--app-space-sm);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .djvu-banner-actions :deep(button) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        white-space: normal;
    }

    html[data-shell-runtime='browser'] .djvu-banner-convert {
        grid-column: 2 / -1;
        grid-row: 2;
        justify-content: center;
    }
}

.djvu-banner-close {
    flex-shrink: 0;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .djvu-banner-close {
        grid-column: 3;
        grid-row: 1;
    }
}

@container djvu-banner (max-width: 19rem) {
    .djvu-banner-content {
        display: grid;
        grid-template-columns: auto minmax(0, 1fr);
        row-gap: var(--app-space-sm);
        border-radius: var(--app-radius-xl);
        white-space: normal;
    }

    .djvu-banner-text {
        white-space: normal;
        overflow: visible;
        overflow-wrap: anywhere;
    }

    .djvu-banner-actions {
        grid-column: 2;
        flex-wrap: wrap;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .djvu-banner-content {
        display: grid;
        grid-template-columns: auto minmax(0, 1fr) auto;
        gap: var(--app-space-xs) var(--app-space-sm);
        inline-size: 100%;
        padding: var(--app-space-xs) var(--app-space-md);
        border-radius: 0;
        box-shadow: none;
        white-space: normal;
    }

    html[data-shell-runtime='browser'] .djvu-banner-text {
        overflow: visible;
        overflow-wrap: anywhere;
        white-space: normal;
    }

    html[data-shell-runtime='browser'] .djvu-banner-actions {
        display: contents;
    }
}

@container djvu-banner (min-width: 35rem) {
    /* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
    @media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
        html[data-shell-runtime='browser'] .djvu-banner-content {
            display: flex;
        }

        html[data-shell-runtime='browser'] .djvu-banner-actions {
            display: flex;
        }
    }
}
</style>
