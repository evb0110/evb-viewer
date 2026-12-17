<template>
    <AppModal
        :open="open"
        :title="t('assistant.addProvider')"
        content-class="add-provider-modal-content"
        @update:open="emit('update:open', $event)"
    >
        <template #description>
            <span class="app-visually-hidden">{{ t('assistant.addProviderDescription') }}</span>
        </template>

        <template #body>
            <div class="add-provider-form">
                <p class="settings-field-hint">{{ t('assistant.addProviderDescription') }}</p>

                <div class="add-provider-section">
                    <span class="settings-field-label">{{ t('assistant.driver') }}</span>
                    <div
                        class="driver-grid"
                        role="radiogroup"
                        :aria-label="t('assistant.driver')"
                        @keydown="handleDriverKeydown"
                    >
                        <button
                            v-for="(option, index) in driverOptions"
                            :key="option.value"
                            :ref="(el) => setDriverButtonRef(index, el)"
                            type="button"
                            role="radio"
                            class="driver-option"
                            :class="{ 'is-selected': driver === option.value }"
                            :aria-checked="driver === option.value"
                            :tabindex="driver === option.value ? 0 : -1"
                            @click="selectDriver(option.value)"
                        >
                            <AssistantProviderIcon
                                class="driver-option-icon"
                                :provider="option.value"
                            />
                            <span>{{ option.label }}</span>
                        </button>
                    </div>
                </div>

                <div class="add-provider-section">
                    <AppFormField :label="t('assistant.displayName')">
                        <div class="display-name-row">
                            <SettingsAgentAccentSwatches
                                :selected-color="accentColor"
                                @select="accentColor = accentColor === $event ? '' : $event"
                            />
                            <AppInput
                                v-model="displayName"
                                :placeholder="driverLabel"
                                autocomplete="off"
                                class="add-provider-input"
                            />
                        </div>
                    </AppFormField>

                    <!-- The error line is always laid out, so showing or clearing it never moves the form. -->
                    <AppFormField
                        :label="t('assistant.instanceId')"
                        :error="showIdError ? idError : ''"
                    >
                        <AppInput
                            :model-value="effectiveId"
                            :placeholder="derivedId || `${driver}_custom`"
                            autocomplete="off"
                            class="add-provider-input font-mono"
                            @update:model-value="customIdOverride = String($event)"
                        />
                        <template #error="{ error }">
                            <span class="add-provider-error-slot">{{ error }}</span>
                        </template>
                    </AppFormField>
                </div>

                <div class="add-provider-section">
                    <span class="settings-section-title">{{ t('assistant.runtime') }}</span>
                    <AppFormField
                        :label="t('assistant.binaryPath')"
                        :hint="t(driverCopy.binaryPathHint)"
                    >
                        <AppInput
                            v-model="binaryPath"
                            :placeholder="driver"
                            autocomplete="off"
                            class="add-provider-input font-mono"
                        />
                    </AppFormField>
                    <AppFormField
                        :label="t(driverCopy.homePathLabel)"
                        :hint="t(driverCopy.homePathHint)"
                    >
                        <AppInput
                            v-model="homePath"
                            :placeholder="driverCopy.homePathPlaceholder"
                            autocomplete="off"
                            class="add-provider-input font-mono"
                        />
                    </AppFormField>
                    <AppFormField
                        v-if="driver === 'codex'"
                        :label="t('assistant.shadowHomePath')"
                        :hint="t('assistant.shadowHomePathHint')"
                    >
                        <AppInput
                            v-model="shadowHomePath"
                            placeholder="~/.codex-evb/personal"
                            autocomplete="off"
                            class="add-provider-input font-mono"
                        />
                    </AppFormField>
                    <AppFormField
                        :label="t('assistant.launchArgs')"
                        :hint="t(driverCopy.launchArgsHint)"
                    >
                        <div class="launch-args-row">
                            <AppInput
                                v-model="launchArgs"
                                :type="launchArgsSecret ? 'password' : 'text'"
                                autocomplete="off"
                                class="add-provider-input font-mono"
                            />
                            <AppTooltip :text="t(launchArgsSecret ? 'assistant.sensitiveStored' : 'assistant.plainText')">
                                <AppButton
                                    :aria-label="t('assistant.secret')"
                                    :aria-pressed="launchArgsSecret"
                                    :icon="launchArgsSecret ? 'i-ph-lock' : 'i-ph-lock-open'"
                                    color="neutral"
                                    variant="ghost"
                                    size="xs"
                                    :disabled="disabled"
                                    @click="launchArgsSecret = !launchArgsSecret"
                                />
                            </AppTooltip>
                        </div>
                    </AppFormField>
                </div>
            </div>
        </template>

        <template #footer="{ close }">
            <AppButton
                :label="t('common.cancel')"
                color="neutral"
                variant="outline"
                :disabled="disabled"
                @click="close"
            />
            <AppButton
                :label="t('assistant.addProvider')"
                :disabled="disabled"
                @click="submit"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import {
    ASSISTANT_DRIVER_LABELS,
    ASSISTANT_INSTANCE_ID_PATTERN,
    deriveAvailableAssistantInstanceId,
    normalizeAssistantAccentColor,
    type IAssistantInstanceConfig,
    type TAssistantDriver,
} from '@contracts/assistant';
import { AssistantProviderIcon } from '@app/modules/agent-panel/public/component-exports/assistantProviderIcon';
import { useTypedI18n } from '@app/composables/useTypedI18n';
import SettingsAgentAccentSwatches from './SettingsAgentAccentSwatches.vue';

const props = defineProps<{
    open: boolean;
    existingIds: ReadonlySet<string>;
    disabled: boolean;
}>();

const emit = defineEmits<{
    'update:open': [open: boolean];
    create: [instance: IAssistantInstanceConfig];
}>();

const { t } = useTypedI18n();

// A fixed shell height capped by the window: switching drivers or showing the
// Instance ID error scrolls inside the body instead of resizing the centred modal.

const driverOptions = [
    { value: 'codex' as const, label: ASSISTANT_DRIVER_LABELS.codex },
    { value: 'claude' as const, label: ASSISTANT_DRIVER_LABELS.claude },
    { value: 'pi' as const, label: ASSISTANT_DRIVER_LABELS.pi },
];

const DRIVER_COPY = {
    codex: {
        binaryPathHint: 'assistant.codexBinaryPathHint',
        homePathLabel: 'assistant.codexHomePath',
        homePathHint: 'assistant.codexHomePathHint',
        homePathPlaceholder: '~/.codex',
        launchArgsHint: 'assistant.codexLaunchArgsHint',
    },
    claude: {
        binaryPathHint: 'assistant.claudeBinaryPathHint',
        homePathLabel: 'assistant.claudeHomePath',
        homePathHint: 'assistant.claudeHomePathHint',
        homePathPlaceholder: '~/.claude',
        launchArgsHint: 'assistant.claudeLaunchArgsHint',
    },
    pi: {
        binaryPathHint: 'assistant.piBinaryPathHint',
        homePathLabel: 'assistant.piHomePath',
        homePathHint: 'assistant.piHomePathHint',
        homePathPlaceholder: '~/.pi/agent',
        launchArgsHint: 'assistant.piLaunchArgsHint',
    },
} as const satisfies Record<
    TAssistantDriver,
    {
        binaryPathHint: 'assistant.codexBinaryPathHint' | 'assistant.claudeBinaryPathHint' | 'assistant.piBinaryPathHint';
        homePathLabel: 'assistant.codexHomePath' | 'assistant.claudeHomePath' | 'assistant.piHomePath';
        homePathHint: 'assistant.codexHomePathHint' | 'assistant.claudeHomePathHint' | 'assistant.piHomePathHint';
        homePathPlaceholder: string;
        launchArgsHint: 'assistant.codexLaunchArgsHint' | 'assistant.claudeLaunchArgsHint' | 'assistant.piLaunchArgsHint';
    }
>;

const driver = ref<TAssistantDriver>('codex');
const displayName = ref('');
const accentColor = ref('');
const customIdOverride = ref<string | null>(null);
const binaryPath = ref('');
const homePath = ref('');
const shadowHomePath = ref('');
const launchArgs = ref('');
const launchArgsSecret = ref(false);
const attempted = ref(false);
const driverButtonRefs: Array<HTMLButtonElement | null> = [];

function setDriverButtonRef(index: number, el: unknown) {
    driverButtonRefs[index] = el instanceof HTMLButtonElement ? el : null;
}

function handleDriverKeydown(event: KeyboardEvent) {
    const currentIndex = driverOptions.findIndex((option) => option.value === driver.value);
    if (currentIndex < 0) {
        return;
    }
    let nextIndex = currentIndex;
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
        nextIndex = (currentIndex + 1) % driverOptions.length;
    } else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
        nextIndex = (currentIndex - 1 + driverOptions.length) % driverOptions.length;
    } else if (event.key === 'Home') {
        nextIndex = 0;
    } else if (event.key === 'End') {
        nextIndex = driverOptions.length - 1;
    } else {
        return;
    }
    event.preventDefault();
    const nextOption = driverOptions[nextIndex];
    if (!nextOption) {
        return;
    }
    selectDriver(nextOption.value);
    driverButtonRefs[nextIndex]?.focus();
}

const driverLabel = computed(() => ASSISTANT_DRIVER_LABELS[driver.value]);
const driverCopy = computed(() => DRIVER_COPY[driver.value]);
const derivedId = computed(() =>
    deriveAvailableAssistantInstanceId(driver.value, displayName.value || driverLabel.value, props.existingIds),
);
const effectiveId = computed(() => (customIdOverride.value === null ? derivedId.value : customIdOverride.value));
const idError = computed(() => {
    const trimmed = effectiveId.value.trim();
    if (!ASSISTANT_INSTANCE_ID_PATTERN.test(trimmed) || props.existingIds.has(trimmed)) {
        return t('assistant.invalidInstanceId');
    }
    return '';
});
const showIdError = computed(() => attempted.value && idError.value.length > 0);

function resetForm() {
    driver.value = 'codex';
    displayName.value = '';
    accentColor.value = '';
    customIdOverride.value = null;
    binaryPath.value = '';
    homePath.value = '';
    shadowHomePath.value = '';
    launchArgs.value = '';
    launchArgsSecret.value = false;
    attempted.value = false;
}

watch(
    () => props.open,
    (isOpen) => {
        if (isOpen) {
            resetForm();
        }
    },
);

function selectDriver(next: TAssistantDriver) {
    if (driver.value === next) {
        return;
    }
    driver.value = next;
    customIdOverride.value = null;
    attempted.value = false;
}

function submit() {
    attempted.value = true;
    const id = effectiveId.value.trim();
    if (idError.value || !id) {
        return;
    }
    const normalizedAccent = normalizeAssistantAccentColor(accentColor.value);
    const trimmedName = displayName.value.trim() || driverLabel.value;
    const trimmedBinary = binaryPath.value.trim();
    const trimmedHome = homePath.value.trim();
    const trimmedShadow = driver.value === 'codex' ? shadowHomePath.value.trim() : '';
    const trimmedArgs = launchArgs.value.trim();
    emit('create', {
        id,
        driver: driver.value,
        displayName: trimmedName,
        ...(normalizedAccent ? { accentColor: normalizedAccent } : {}),
        enabled: true,
        customized: true,
        ...(trimmedBinary ? { binaryPath: trimmedBinary } : {}),
        ...(trimmedHome ? { homePath: trimmedHome } : {}),
        ...(trimmedShadow ? { shadowHomePath: trimmedShadow } : {}),
        ...(trimmedArgs ? { launchArgs: trimmedArgs, ...(launchArgsSecret.value ? { launchArgsSecret: true } : {}) } : {}),
        environment: [],
    });
    emit('update:open', false);
}
</script>

<style scoped>
:global(.add-provider-modal-content) {
    /* Tall enough for the Codex form; the modal caps it to the window and scrolls the body. */
    --app-assistant-add-provider-dialog-height: 54rem;

    height: var(--app-assistant-add-provider-dialog-height);
}

.launch-args-row {
    display: flex;
    align-items: center;
    gap: var(--app-space-xs);
}

.add-provider-form {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-10xl);
}

.add-provider-section {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-6xl);
}

.driver-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--app-space-3xl);
}

.driver-option {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
    padding: var(--app-space-6xl) var(--app-space-9xl);
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-2xl);
    background: var(--app-bg);
    color: var(--app-text);
    cursor: pointer;
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-medium);
    text-align: left;
}

.driver-option:hover {
    background: var(--app-bg-elevated);
}

.driver-option.is-selected {
    border-color: var(--app-primary);
    background: var(--app-choice-selected-bg);
}

.driver-option-icon {
    font-size: var(--app-text-size-title-md);
}

.add-provider-error-slot {
    display: block;
    min-block-size: 1lh;
}

.display-name-row {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.add-provider-input {
    width: 100%;
}

.font-mono {
    font-family: var(--app-font-mono);
}
</style>
