<template>
    <button
        type="button"
        class="window-menu-button"
        :aria-label="t('toolbar.appMenu')"
        aria-haspopup="menu"
        @mousedown.prevent
        @click="showApplicationMenu"
    >
        <AppIcon name="i-ph-list" />
    </button>
</template>

<script setup lang="ts">
import { useEventListener } from '@vueuse/core';
import { guardAsync } from '@app/utils/asyncGuard';
import { getHostCapability } from '@app/utils/getHostCapability';

const { t } = useTypedI18n();

// Electron keeps accelerators on a hidden frame, but has no menu bar to
// reveal on Alt. Only a standalone Alt opens the native application menu.
let pendingAlt = false;
useEventListener(
    'keydown',
    (event) => {
        pendingAlt = event.key === 'Alt' && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.isComposing;
    },
    true,
);
useEventListener(
    'keyup',
    (event) => {
        if (pendingAlt && event.key === 'Alt') {
            showApplicationMenu();
        }
        pendingAlt = false;
    },
    true,
);
useEventListener('pointerdown', cancelAlt, true);
useEventListener('blur', cancelAlt);

function cancelAlt() {
    pendingAlt = false;
}

function showApplicationMenu() {
    guardAsync(getHostCapability().showApplicationMenu(), {
        category: 'user-visible-operation',
        scope: 'shell',
        message: 'Failed to open the application menu',
    });
}
</script>

<style scoped>
.window-menu-button {
    position: absolute;
    inset-inline-start: var(--app-caption-start);
    inset-block-start: 0;
    z-index: var(--app-z-local-overlay);
    display: grid;
    place-items: center;
    width: var(--app-window-menu-size);
    height: calc(var(--app-tabbar-height) - var(--app-hairline-height));
    color: var(--app-text);
    background: transparent;
    border: none;
    font-size: var(--app-icon-size-md);
    -webkit-app-region: no-drag;
}

.window-menu-button:hover {
    background: var(--app-chrome-subtle-hover);
}
</style>
