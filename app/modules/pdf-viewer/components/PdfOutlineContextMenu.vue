<template>
    <PdfContextMenuBase
        class="bookmarks-context-menu"
        :visible="visible && Boolean(bookmark)"
        :style="menuStyle"
        variant="panel"
        min-width="var(--app-context-menu-preferred-width)"
        z-index="var(--app-z-menu)"
        :accessible-label="t('bookmarks.actions')"
    >
        <template v-if="bookmark">
            <button
                type="button"
                class="pdf-context-menu__action"
                role="menuitem"
                :disabled="disabled"
                @click="editBookmark(bookmark.id)"
            >
                {{ t('bookmarks.editBookmark') }}
            </button>
            <button
                type="button"
                class="pdf-context-menu__action"
                role="menuitem"
                :disabled="disabled"
                @click="addSiblingAbove(bookmark.id)"
            >
                {{ t('bookmarks.addSiblingAbove') }}
            </button>
            <button
                type="button"
                class="pdf-context-menu__action"
                role="menuitem"
                :disabled="disabled"
                @click="addSiblingBelow(bookmark.id)"
            >
                {{ t('bookmarks.addSiblingBelow') }}
            </button>
            <button
                type="button"
                class="pdf-context-menu__action"
                role="menuitem"
                :disabled="disabled"
                @click="addChild(bookmark.id)"
            >
                {{ t('bookmarks.addChild') }}
            </button>
            <div class="pdf-context-menu__divider" />

            <div class="bookmarks-context-menu-style-block">
                <div
                    v-if="resolvedStyleSummary.targetCount > 1"
                    class="bookmarks-context-menu-style-scope"
                >
                    {{ t('bookmarks.styleSelectedBookmarks', { count: resolvedStyleSummary.targetCount }) }}
                </div>
                <div class="bookmarks-context-menu-style-row">
                    <button
                        type="button"
                        class="bookmarks-style-toggle"
                        :class="styleToggleClass(resolvedStyleSummary.bold)"
                        :disabled="disabled"
                        :aria-pressed="styleTogglePressed(resolvedStyleSummary.bold)"
                        :aria-label="resolvedStyleSummary.bold === 'on' ? t('bookmarks.disableBold') : t('bookmarks.enableBold')"
                        @click="toggleBold(bookmark.id)"
                    >
                        <AppIcon
                            name="i-ph-text-b-bold"
                            class="bookmarks-style-toggle-icon"
                        />
                    </button>
                    <button
                        type="button"
                        class="bookmarks-style-toggle"
                        :class="styleToggleClass(resolvedStyleSummary.italic)"
                        :disabled="disabled"
                        :aria-pressed="styleTogglePressed(resolvedStyleSummary.italic)"
                        :aria-label="resolvedStyleSummary.italic === 'on' ? t('bookmarks.disableItalic') : t('bookmarks.enableItalic')"
                        @click="toggleItalic(bookmark.id)"
                    >
                        <AppIcon
                            name="i-ph-text-italic"
                            class="bookmarks-style-toggle-icon"
                        />
                    </button>
                </div>
                <div class="bookmarks-context-menu-color-row">
                    <button
                        type="button"
                        class="bookmarks-color-swatch bookmarks-color-swatch--default"
                        :class="{ 'is-active': !resolvedStyleSummary.colorMixed && !resolvedStyleSummary.color }"
                        :disabled="disabled"
                        :aria-pressed="!resolvedStyleSummary.colorMixed && !resolvedStyleSummary.color"
                        :aria-label="t('bookmarks.defaultColor')"
                        @click="setColor(bookmark.id, null)"
                    />
                    <button
                        v-for="preset in colorPresets"
                        :key="preset"
                        type="button"
                        class="bookmarks-color-swatch"
                        :class="{ 'is-active': !resolvedStyleSummary.colorMixed && resolvedStyleSummary.color === preset }"
                        :disabled="disabled"
                        :aria-pressed="!resolvedStyleSummary.colorMixed && resolvedStyleSummary.color === preset"
                        :style="{ background: preset }"
                        :aria-label="t('bookmarks.setColor', { color: preset })"
                        @click="setColor(bookmark.id, preset)"
                    />
                </div>
            </div>

            <div class="pdf-context-menu__divider" />
            <button
                type="button"
                class="pdf-context-menu__action pdf-context-menu__action--danger"
                role="menuitem"
                :disabled="disabled"
                @click="removeBookmark(bookmark.id)"
            >
                {{ resolvedRemoveLabel }}
            </button>
        </template>
    </PdfContextMenuBase>
</template>

<script setup lang="ts">
import PdfContextMenuBase from '@app/modules/pdf-viewer/components/PdfContextMenuBase.vue';
import type { IBookmarkStyleSummary, TBookmarkStyleFlagState } from '@app/types/pdfOutline';
import { BOOKMARK_COLOR_PRESETS } from '@app/constants/pdfColors';

interface IProps {
    visible: boolean;
    x: number;
    y: number;
    bookmark: { id: string } | null;
    styleSummary?: IBookmarkStyleSummary;
    removeLabel?: string;
    disabled?: boolean;
}

const DEFAULT_STYLE_SUMMARY: IBookmarkStyleSummary = {
    targetCount: 1,
    bold: 'off',
    italic: 'off',
    color: null,
    colorMixed: false,
};

const { disabled = false, removeLabel = undefined, styleSummary = undefined, x, y } = defineProps<IProps>();

const emit = defineEmits<{
    edit: [id: string];
    'add-sibling-above': [id: string];
    'add-sibling-below': [id: string];
    'add-child': [id: string];
    'toggle-bold': [id: string];
    'toggle-italic': [id: string];
    'set-color': [
        payload: {
            id: string;
            color: string | null;
        },
    ];
    remove: [id: string];
}>();

const { t } = useTypedI18n();
const resolvedStyleSummary = computed(() => styleSummary ?? DEFAULT_STYLE_SUMMARY);
const resolvedRemoveLabel = computed(() => removeLabel ?? t('bookmarks.removeBookmark'));

const colorPresets = BOOKMARK_COLOR_PRESETS;

function styleToggleClass(state: TBookmarkStyleFlagState) {
    return {
        'is-active': state === 'on',
        'is-mixed': state === 'mixed',
    };
}

function styleTogglePressed(state: TBookmarkStyleFlagState): 'true' | 'false' | 'mixed' {
    if (state === 'mixed') {
        return 'mixed';
    }
    return state === 'on' ? 'true' : 'false';
}

const menuStyle = computed(() => ({
    left: `${x}px`,
    top: `${y}px`,
}));

function editBookmark(id: string) {
    emit('edit', id);
}

function addSiblingAbove(id: string) {
    emit('add-sibling-above', id);
}

function addSiblingBelow(id: string) {
    emit('add-sibling-below', id);
}

function addChild(id: string) {
    emit('add-child', id);
}

function toggleBold(id: string) {
    emit('toggle-bold', id);
}

function toggleItalic(id: string) {
    emit('toggle-italic', id);
}

function setColor(id: string, color: string | null) {
    emit('set-color', {
        id,
        color,
    });
}

function removeBookmark(id: string) {
    emit('remove', id);
}
</script>

<style scoped>
.bookmarks-context-menu-style-block {
    padding: var(--app-space-xs) var(--app-space-sm);
    display: flex;
    flex-direction: column;
    gap: var(--app-space-lg);
}

.bookmarks-context-menu-style-row {
    display: flex;
    gap: var(--app-space-lg);
}

.bookmarks-style-toggle {
    width: var(--app-control-height-xs);
    height: var(--app-control-height-xs);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-sm);
    background: var(--app-bg);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    font-weight: 700;
    cursor: pointer;
}

.bookmarks-style-toggle-icon {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
}

.bookmarks-style-toggle.is-active {
    border-color: var(--app-control-active-border);
    color: var(--app-text-highlighted);
    background: var(--app-control-active-bg);
}

.bookmarks-style-toggle.is-mixed {
    border-style: dashed;
    border-color: var(--app-control-active-border);
    color: var(--app-text);
}

.bookmarks-context-menu-style-scope {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
}

.bookmarks-context-menu-color-row {
    display: flex;
    gap: var(--app-space-lg);
}

.bookmarks-color-swatch {
    width: var(--app-outline-loading-icon-height);
    height: var(--app-outline-loading-icon-height);
    border-radius: var(--app-radius-full);
    border: 1px solid color-mix(in srgb, var(--app-bg-inverted) 16%, transparent 84%);
    cursor: pointer;
}

.bookmarks-color-swatch--default {
    border-color: var(--app-pdf-context-menu-swatch-border);

    /* Hollow swatch with a diagonal slash: the conventional "no color" mark. */
    background:
        linear-gradient(
            to top right,
            transparent calc(50% - 0.5px),
            var(--app-text-muted) calc(50% - 0.5px),
            var(--app-text-muted) calc(50% + 0.5px),
            transparent calc(50% + 0.5px)
        ),
        var(--app-bg);
}

.bookmarks-color-swatch.is-active {
    border-color: var(--app-sidebar-bg);
    box-shadow:
        0 0 0 1px var(--app-sidebar-bg),
        0 0 0 3px var(--app-text);
}

.bookmarks-style-toggle:disabled,
.bookmarks-color-swatch:disabled {
    opacity: var(--app-opacity-disabled);
    cursor: default;
}

.bookmarks-color-swatch:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: 2px;
}
</style>
