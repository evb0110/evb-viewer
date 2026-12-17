<template>
    <div
        data-fatal-runtime-workspace
        class="fatal-runtime-workspace"
        :inert="open"
    >
        <slot />
    </div>
    <dialog
        v-if="open"
        ref="dialogElement"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="fatal-runtime-title"
        :aria-describedby="dialogDescriptionIds"
        class="fatal-runtime-dialog"
        @cancel.prevent
        @keydown="handleDialogKeydown"
    >
        <div class="fatal-runtime-card app-scrollbar app-scroll-region--balanced">
            <AppAlert
                color="error"
                icon="i-ph-warning"
            >
                <template #[alertTitleSlot]>
                    <h1
                        id="fatal-runtime-title"
                        ref="headingElement"
                        tabindex="-1"
                    >
                        {{ title }}
                    </h1>
                </template>
                <template #description>
                    <p id="fatal-runtime-description">
                        {{ description }}
                    </p>
                </template>
            </AppAlert>
            <p
                v-if="shortFailureId"
                id="fatal-runtime-error-id"
                class="fatal-runtime-meta"
            >
                <span class="fatal-runtime-meta-label">{{ errorIdLabel }}</span>
                <code class="fatal-runtime-error-code">{{ shortFailureId }}</code>
            </p>
            <div
                v-if="detail"
                class="fatal-runtime-meta fatal-runtime-detail"
            >
                <p class="fatal-runtime-meta-label">
                    {{ detailLabel }}
                </p>
                <p
                    id="fatal-runtime-detail"
                    class="fatal-runtime-detail-text"
                >
                    {{ detail }}
                </p>
            </div>
            <div class="fatal-runtime-actions">
                <AppButton
                    data-fatal-runtime-action="reload"
                    color="error"
                    icon="i-ph-arrows-clockwise"
                    @click="emit('reload')"
                >
                    {{ reloadLabel }}
                </AppButton>
                <AppButton
                    v-if="detail || failure"
                    data-fatal-runtime-action="copy"
                    color="neutral"
                    variant="soft"
                    :icon="copied ? 'i-ph-check' : 'i-ph-copy'"
                    @click="handleCopy"
                >
                    {{ copyLabel }}
                </AppButton>
            </div>
        </div>
    </dialog>
</template>

<script setup lang="ts">
import { formatFailurePresentationCopy, getFailureErrorId } from '@app/composables/useFailureToast';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';

const {
    copied,
    copyLabel,
    description,
    detail,
    detailLabel,
    errorIdLabel,
    failure = null,
    open,
    reloadLabel,
    title,
} = defineProps<{
    copied: boolean;
    copyLabel: string;
    description: string;
    detail: string | null;
    detailLabel: string;
    errorIdLabel: string;
    failure?: IFailureReceipt | null;
    open: boolean;
    reloadLabel: string;
    title: string;
}>();

const emit = defineEmits<{
    copy: [text?: string];
    reload: [];
}>();

const dialogElement = useTemplateRef<HTMLDialogElement>('dialogElement');
const headingElement = useTemplateRef<HTMLHeadingElement>('headingElement');
const alertTitleSlot = 'title';
const shortFailureId = computed(() => (failure ? getFailureErrorId(failure) : null));
const dialogDescriptionIds = computed(() =>
    ['fatal-runtime-description', shortFailureId.value ? 'fatal-runtime-error-id' : null, detail ? 'fatal-runtime-detail' : null]
        .filter((id) => id !== null)
        .join(' '),
);

function getLocalDetails() {
    return [description, detail].filter((value) => value !== null && value.trim().length > 0).join('\n') || undefined;
}

function handleCopy() {
    const localDetails = getLocalDetails();
    const text = failure
        ? formatFailurePresentationCopy({
              failure,
              title,
              ...(localDetails ? { description: localDetails } : {}),
          })
        : (detail ?? undefined);
    emit('copy', text);
}

function getRecoveryControls() {
    return Array.from(dialogElement.value?.querySelectorAll<HTMLElement>('[data-fatal-runtime-action]') ?? []).filter(
        (element) => !element.hasAttribute('disabled'),
    );
}

function handleDialogKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        return;
    }
    if (event.key !== 'Tab') {
        return;
    }

    const controls = getRecoveryControls();
    if (controls.length === 0) {
        event.preventDefault();
        headingElement.value?.focus();
        return;
    }

    event.preventDefault();
    const activeIndex = controls.indexOf(document.activeElement as HTMLElement);
    const nextIndex =
        activeIndex < 0
            ? event.shiftKey
                ? controls.length - 1
                : 0
            : (activeIndex + (event.shiftKey ? -1 : 1) + controls.length) % controls.length;
    controls[nextIndex]?.focus();
}

function containDocumentFocus(event: FocusEvent) {
    const target = event.target;
    if (open && target instanceof Node && !dialogElement.value?.contains(target)) {
        headingElement.value?.focus();
    }
}

function removeDocumentFocusGuard() {
    if (typeof document !== 'undefined') {
        document.removeEventListener('focusin', containDocumentFocus);
    }
}

function closeNativeDialog() {
    const dialog = dialogElement.value;
    if (dialog?.open) {
        dialog.close();
    }
}

watch(
    () => open,
    (isOpen, _previous, onCleanup) => {
        if (!isOpen) {
            removeDocumentFocusGuard();
            closeNativeDialog();
            return;
        }
        let cancelled = false;
        onCleanup(() => {
            cancelled = true;
            removeDocumentFocusGuard();
            closeNativeDialog();
        });
        void nextTick(() => {
            if (cancelled || !open || typeof document === 'undefined') {
                return;
            }
            const dialog = dialogElement.value;
            if (!dialog?.open) {
                dialog?.showModal();
            }
            document.addEventListener('focusin', containDocumentFocus);
            headingElement.value?.focus();
        });
    },
    { immediate: true },
);

onBeforeUnmount(() => {
    removeDocumentFocusGuard();
    closeNativeDialog();
});
</script>

<style scoped>
.fatal-runtime-workspace {
    display: contents;
}

.fatal-runtime-meta {
    margin-top: var(--app-space-12xl);
    color: var(--app-text-dimmed);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.fatal-runtime-meta-label {
    color: var(--app-text);
    font-weight: var(--app-font-weight-medium);
}

.fatal-runtime-error-code {
    margin-inline-start: var(--app-space-3xl);
    word-break: break-all;
}

.fatal-runtime-detail {
    border: var(--app-hairline-height) solid var(--app-border);
    border-radius: var(--app-radius-3xl);
    background: var(--app-bg-elevated);
    padding: var(--app-space-12xl);
}

.fatal-runtime-detail-text {
    margin-top: var(--app-space-3xl);
    overflow-wrap: break-word;
}

.fatal-runtime-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-9xl);
    margin-top: var(--app-space-15xl);
}

.fatal-runtime-dialog {
    position: fixed;
    inset: 0;
    z-index: var(--app-z-progress);
    margin: 0;
    display: flex;
    height: 100dvh;
    max-height: none;
    width: 100vw;
    max-width: none;
    align-items: center;
    justify-content: center;
    border: 0;
    background: color-mix(in oklab, var(--app-window-bg) 96%, transparent);
    padding: var(--app-space-16xl);
    backdrop-filter: blur(var(--app-backdrop-blur-sm));
}

.fatal-runtime-dialog::backdrop {
    background: transparent;
}

.fatal-runtime-card {
    max-height: calc(100dvh - var(--app-space-16xl) * 2);
    width: 100%;
    max-width: var(--app-fatal-runtime-card-max-width);
    overflow-y: auto;
    border-radius: var(--app-fatal-runtime-card-radius);
    border: 1px solid var(--app-border);
    background: var(--app-bg);
    padding: var(--app-space-16xl);
    box-shadow: var(--app-shadow-popup);
}
</style>
