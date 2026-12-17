<template>
    <AppModal
        :open="open"
        :title="t('errors.file.passwordPromptTitle')"
        :dismissible="!checking"
        :close="{ disabled: checking }"
        @update:open="handleOpenUpdate"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('errors.file.passwordPromptDescription', { name: fileName }) }}
            </span>
        </template>

        <template #body>
            <form
                class="password-form"
                @submit.prevent="handleSubmit"
            >
                <p class="password-text">
                    {{ t('errors.file.passwordPromptDescription', { name: fileName }) }}
                </p>
                <!--
                    The blank help line holds the error's place, so a wrong
                    password does not grow the dialog and move its buttons.
                -->
                <AppFormField
                    :label="t('errors.file.passwordPromptLabel')"
                    :error="errorMessage || false"
                    :help="'\u00A0'"
                >
                    <AppInput
                        ref="passwordInput"
                        v-model="password"
                        type="password"
                        autocomplete="current-password"
                        autofocus
                        :disabled="checking"
                        class="password-input"
                        @keydown.enter.prevent="handleSubmit"
                    />
                </AppFormField>
            </form>
        </template>

        <template #footer>
            <AppButton
                :label="t('common.cancel')"
                color="neutral"
                variant="outline"
                type="button"
                :disabled="checking"
                @click="handleCancel"
            />
            <AppButton
                :label="t('errors.file.passwordPromptOpen')"
                color="primary"
                type="submit"
                :disabled="checking"
                @click="handleSubmit"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import { useDocumentPasswordPrompt } from '@app/modules/workspace-shell/composables/useDocumentPasswordPrompt';

const { t } = useTypedI18n();
const { open, fileName, checking, errorMessage, submitPassword, cancelPasswordPrompt } = useDocumentPasswordPrompt();
const password = ref('');
useBackDismissal(open, () => {
    if (!checking.value) {
        handleCancel();
    }
});
const passwordInput = useTemplateRef<{ inputRef: HTMLInputElement | null }>('passwordInput');

// Clear the field on visibility changes and after a failed password check
// finishes while the dialog stays open (also returning focus).
watch(
    [open, checking],
    ([isOpen, isChecking], [wasOpen, wasChecking]) => {
        const checkEndedWhileOpen = wasChecking && !isChecking && isOpen;
        if (isOpen !== wasOpen || checkEndedWhileOpen) {
            password.value = '';
        }
        if (!checkEndedWhileOpen) {
            return;
        }
        if (open.value && !checking.value) {
            passwordInput.value?.inputRef?.focus();
        }
    },
    { flush: 'post' },
);

function handleOpenUpdate(open: boolean) {
    if (!open) {
        cancelPasswordPrompt();
    }
}

function handleSubmit() {
    if (checking.value) {
        return;
    }
    submitPassword(password.value);
}

function handleCancel() {
    password.value = '';
    cancelPasswordPrompt();
}
</script>

<style scoped>
.password-input {
    width: 100%;
}

.password-text {
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
    overflow-wrap: anywhere;
}

.password-form > * + * {
    margin-top: var(--app-space-12xl);
}
</style>
