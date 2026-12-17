<template>
    <section
        class="tool-page"
        :aria-labelledby="titleId"
    >
        <header
            v-if="showHeader"
            class="tool-page-header"
        >
            <AppButton
                v-if="showBack"
                color="neutral"
                variant="ghost"
                icon="i-ph-arrow-left"
                icon-class="compact-topbar-icon"
                :aria-label="t('common.back')"
                :disabled="backDisabled"
                @click="close"
            />
            <div class="tool-page-heading">
                <div
                    v-if="showEyebrow"
                    class="tool-page-kicker"
                >
                    <AppIcon
                        :name="icon"
                        class="tool-page-kicker-icon"
                    />
                    <span>{{ eyebrow }}</span>
                </div>
                <h1
                    :id="titleId"
                    class="tool-page-title"
                >
                    {{ title }}
                </h1>
                <p
                    v-if="description"
                    class="tool-page-description"
                >
                    {{ description }}
                </p>
            </div>
        </header>
        <h1
            v-else
            :id="titleId"
            class="app-visually-hidden"
        >
            {{ title }}
        </h1>

        <component
            :is="showHeader && !embedded ? 'main' : 'div'"
            ref="body"
            class="tool-page-body"
            :class="bodyScroll ? 'app-scrollbar app-scroll-region--balanced' : 'tool-page-body--no-scroll'"
        >
            <slot />
        </component>
    </section>
</template>

<script setup lang="ts">
const {
    title,
    eyebrow,
    description = undefined,
    icon,
    showBack = true,
    showEyebrow = true,
    showHeader = true,
    bodyScroll = true,
    embedded = false,
    backDisabled = false,
} = defineProps<{
    title: string;
    eyebrow: string;
    description?: string;
    icon: string;
    showBack?: boolean;
    showEyebrow?: boolean;
    showHeader?: boolean;
    bodyScroll?: boolean;
    embedded?: boolean;
    backDisabled?: boolean;
}>();

const emit = defineEmits<{ close: [] }>();

const { t } = useTypedI18n();
const titleId = useId();
const body = useTemplateRef<HTMLElement>('body');

defineExpose({ body });

function close() {
    emit('close');
}
</script>

<style scoped>
.tool-page {
    display: flex;
    flex: 1;
    min-width: 0;
    min-height: 0;
    flex-direction: column;
    overflow: hidden;
    background: var(--app-start-bg);
    color: var(--app-text);
}

.tool-page-header {
    display: flex;
    align-items: flex-start;
    gap: var(--app-tool-page-header-gap);
    border-bottom: 1px solid var(--app-border);
    background: color-mix(in oklab, var(--app-bg) 86%, var(--app-start-bg) 14%);
    padding: var(--app-tool-page-padding);
}

.tool-page-heading {
    min-width: 0;
}

.tool-page-kicker {
    display: flex;
    align-items: center;
    gap: var(--app-tool-page-kicker-gap);
    color: var(--app-text-muted);
    font-size: var(--app-tool-page-kicker-font-size);
    font-weight: var(--app-font-weight-semibold);
}

.tool-page-kicker-icon {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
}

.tool-page-title {
    margin: var(--app-tool-page-title-margin-top) 0 0;
    color: var(--app-text-highlighted);
    font-size: var(--app-tool-page-title-font-size);
    font-weight: var(--app-font-weight-heading);
    letter-spacing: 0;
    line-height: var(--app-line-height-snug);
}

.tool-page-description {
    max-width: var(--app-measure-readable);
    margin: var(--app-tool-page-description-margin-top) 0 0;
    color: var(--app-text-muted);
    font-size: var(--app-tool-page-description-font-size);
    line-height: var(--app-line-height-body);
}

.tool-page-body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: var(--app-tool-page-padding);
    container-type: inline-size;
}

.tool-page-body--no-scroll {
    overflow: hidden;
}

/* On a phone the header is the page's top app bar: Back where the reader keeps
   its menu icon, a title sized like the other page titles, and the 16px margin. */
html[data-shell-layout='compact'] .tool-page-header {
    align-items: center;
    gap: var(--app-space-sm);
    min-block-size: var(--app-compact-topbar-height);
    padding: 0 var(--app-space-sm);
    background: var(--app-toolbar-bg);
}

html[data-shell-layout='compact'] .tool-page-header > .tool-page-heading:first-child {
    padding-inline-start: calc(var(--app-compact-page-inset) - var(--app-space-sm));
}

html[data-shell-layout='compact'] .tool-page-header :deep(button) {
    justify-content: center;
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}

html[data-shell-layout='compact'] .tool-page-title {
    margin: 0;
    font-size: var(--app-compact-title-size);
    line-height: 1.2;
}

html[data-shell-layout='compact'] .tool-page-body {
    padding-inline: var(--app-compact-page-inset);
}
</style>
