<template>
    <Teleport to="body">
        <Transition name="app-toast-dismiss-all">
            <div
                v-if="showDismissAll"
                class="app-toast-dismiss-all"
            >
                <button
                    type="button"
                    class="app-toast-dismiss-all-button"
                    @click="handleDismissAll"
                >
                    <AppIcon
                        name="i-ph-x"
                        class="app-toast-dismiss-all-icon"
                        aria-hidden="true"
                    />
                    <span>{{ t('common.dismissAll') }}</span>
                </button>
            </div>
        </Transition>
    </Teleport>
</template>

<script setup lang="ts">
import { dismissAllToasts, getDismissibleToasts } from '@app/composables/useFailureToast';

const toast = useToast();
const { t } = useTypedI18n();

const showDismissAll = computed(() => getDismissibleToasts(toast.toasts.value).length >= 2);

watch(
    showDismissAll,
    (visible) => {
        if (typeof document !== 'undefined') {
            document.documentElement.toggleAttribute('data-toast-dismiss-all', visible);
        }
    },
    { immediate: true, flush: 'sync' },
);
onScopeDispose(() => {
    if (typeof document !== 'undefined') {
        document.documentElement.removeAttribute('data-toast-dismiss-all');
    }
});

function handleDismissAll() {
    dismissAllToasts(toast);
}
</script>

<style scoped>
.app-toast-dismiss-all {
    position: fixed;
    right: var(--app-toast-edge-gutter);
    bottom: var(--app-toast-bottom-offset);
    z-index: var(--app-z-toast);
    display: flex;
    justify-content: flex-end;
    pointer-events: none;
}

.app-toast-dismiss-all-button {
    pointer-events: auto;
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
    height: var(--app-toast-dismiss-all-height);
    padding: 0 var(--app-space-9xl);
    border: var(--app-hairline-height) solid var(--app-border);
    border-radius: var(--app-radius-full);
    background: var(--app-bg);
    color: var(--app-text-toned);
    box-shadow: var(--app-shadow-popup);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-tight);
    white-space: nowrap;
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast),
        color var(--app-transition-fast);
}

.app-toast-dismiss-all-button:hover {
    background: var(--app-toolbar-control-hover-bg);
    color: var(--app-text-highlighted);
}

.app-toast-dismiss-all-button:active {
    background: var(--app-chrome-hover);
}

.app-toast-dismiss-all-button:focus-visible {
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
    outline-offset: var(--app-space-xs);
}

.app-toast-dismiss-all-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: 0 0 auto;
}

.app-toast-dismiss-all-enter-active,
.app-toast-dismiss-all-leave-active {
    transition:
        opacity var(--app-transition-standard),
        transform var(--app-transition-standard);
}

.app-toast-dismiss-all-enter-from,
.app-toast-dismiss-all-leave-to {
    opacity: 0;
    transform: translateY(var(--app-space-sm));
}

.app-toast-dismiss-all-leave-active .app-toast-dismiss-all-button {
    pointer-events: none;
}

@media (forced-colors: active) {
    .app-toast-dismiss-all-button:focus-visible {
        outline: 2px solid Highlight;
        outline-offset: var(--app-space-xs);
    }
}

@media (prefers-reduced-motion: reduce) {
    .app-toast-dismiss-all-button,
    .app-toast-dismiss-all-enter-active,
    .app-toast-dismiss-all-leave-active {
        transition: none;
    }

    .app-toast-dismiss-all-enter-from,
    .app-toast-dismiss-all-leave-to {
        transform: none;
    }
}
</style>
