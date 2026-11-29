<template>
    <UModal
        :open="open"
        :title="t('assistant.addProvider')"
        :ui="{footer: 'justify-end'}"
        @update:open="emit('update:open', $event)"
    >
        <template #description>
            <span class="sr-only">{{ t('assistant.addProviderDescription') }}</span>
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
                            :class="{'is-selected': driver === option.value}"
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
                    <UFormField :label="t('assistant.displayName')">
                        <div class="display-name-row">
                            <div class="swatch-row">
                                <button
                                    v-for="swatch in accentSwatches"
                                    :key="swatch"
                                    type="button"
                                    class="accent-swatch"
                                    :class="{'is-selected': accentColor === swatch}"
                                    :style="{backgroundColor: swatch}"
                                    :aria-label="t('assistant.accentColor')"
                                    :aria-pressed="accentColor === swatch"
                                    @click="accentColor = accentColor === swatch ? '' : swatch"
                                />
                            </div>
                            <UInput
                                v-model="displayName"
                                :placeholder="driverLabel"
                                autocomplete="off"
                                class="w-full"
                            />
                        </div>
                    </UFormField>

                    <UFormField
                        :label="t('assistant.instanceId')"
                        :error="showIdError ? idError : false"
                    >
                        <UInput
                            :model-value="effectiveId"
                            :placeholder="derivedId || `${driver}_custom`"
                            autocomplete="off"
                            class="w-full font-mono"
                            @update:model-value="customIdOverride = String($event)"
                        />
                    </UFormField>
                </div>

                <div class="add-provider-section">
                    <span class="settings-section-title">{{ t('assistant.runtime') }}</span>
                    <UFormField
                        :label="t('assistant.binaryPath')"
                        :hint="t(driverCopy.binaryPathHint)"
                    >
                        <UInput
                            v-model="binaryPath"
                            :placeholder="driver"
                            autocomplete="off"
                            class="w-full font-mono"
                        />
                    </UFormField>
                    <UFormField
                        :label="t(driverCopy.homePathLabel)"
                        :hint="t(driverCopy.homePathHint)"
                    >
                        <UInput
                            v-model="homePath"
                            :placeholder="driverCopy.homePathPlaceholder"
                            autocomplete="off"
                            class="w-full font-mono"
                        />
                    </UFormField>
                    <UFormField
                        v-if="driver === 'codex'"
                        :label="t('assistant.shadowHomePath')"
                        :hint="t('assistant.shadowHomePathHint')"
                    >
                        <UInput
                            v-model="shadowHomePath"
                            placeholder="~/.codex-evb/personal"
                            autocomplete="off"
                            class="w-full font-mono"
                        />
                    </UFormField>
                    <UFormField
                        :label="t('assistant.launchArgs')"
                        :hint="t(driverCopy.launchArgsHint)"
                    >
                        <div class="launch-args-row">
                            <UInput
                                v-model="launchArgs"
                                :type="launchArgsSecret ? 'password' : 'text'"
                                autocomplete="off"
                                class="w-full font-mono"
                            />
                            <AppTooltip :text="t(launchArgsSecret ? 'assistant.sensitiveStored' : 'assistant.plainText')">
                                <UButton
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
                    </UFormField>
                </div>
            </div>
        </template>

        <template #footer="{close}">
            <UButton
                :label="t('common.cancel')"
                color="neutral"
                variant="outline"
                :disabled="disabled"
                @click="close"
            />
            <UButton
                :label="t('assistant.addProvider')"
                :disabled="disabled"
                @click="submit"
            />
        </template>
    </UModal>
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
import {AssistantProviderIcon} from '@app/modules/agent-panel/public/component-exports/assistantProviderIcon';
import {useTypedI18n} from '@app/composables/useTypedI18n';

const props = defineProps<{
    open: boolean;
    existingIds: ReadonlySet<string>;
    disabled: boolean;
}>();

const emit = defineEmits<{
    'update:open': [open: boolean];
    create: [instance: IAssistantInstanceConfig];
}>();

const {t} = useTypedI18n();

const driverOptions = [
    {value: 'codex' as const, label: ASSISTANT_DRIVER_LABELS.codex},
    {value: 'claude' as const, label: ASSISTANT_DRIVER_LABELS.claude},
    {value: 'pi' as const, label: ASSISTANT_DRIVER_LABELS.pi},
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

const accentSwatches = ['#2563eb', '#0891b2', '#059669', '#d97706', '#dc2626', '#7c3aed', '#db2777', '#475569'] as const;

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
        ...(normalizedAccent ? {accentColor: normalizedAccent} : {}),
        enabled: true,
        customized: true,
        ...(trimmedBinary ? {binaryPath: trimmedBinary} : {}),
        ...(trimmedHome ? {homePath: trimmedHome} : {}),
        ...(trimmedShadow ? {shadowHomePath: trimmedShadow} : {}),
        ...(trimmedArgs ? {launchArgs: trimmedArgs, ...(launchArgsSecret.value ? {launchArgsSecret: true} : {})} : {}),
        environment: [],
    });
    emit('update:open', false);
}
</script>

<style scoped>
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
    border: 1px solid var(--ui-border);
    border-radius: var(--app-radius-2xl);
    background: var(--ui-bg);
    color: var(--ui-text);
    cursor: pointer;
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-medium);
    text-align: left;
}

.driver-option:hover {
    background: var(--ui-bg-elevated);
}

.driver-option.is-selected {
    border-color: var(--ui-primary);
    background: var(--app-choice-selected-bg);
}

.driver-option-icon {
    font-size: var(--app-text-size-title-md);
}

.display-name-row {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.swatch-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
}

.accent-swatch {
    width: var(--app-space-14xl);
    height: var(--app-space-14xl);
    border: 2px solid transparent;
    border-radius: var(--app-radius-full);
    cursor: pointer;
}

.accent-swatch.is-selected {
    outline: 2px solid var(--ui-text);
    outline-offset: 2px;
}

.font-mono {
    font-family: var(--app-font-mono);
}
</style>
