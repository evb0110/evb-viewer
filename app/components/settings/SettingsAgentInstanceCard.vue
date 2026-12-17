<template>
    <article
        class="provider-detail"
        :data-provider-instance="card.instance.id"
    >
        <header class="provider-detail-header">
            <div class="provider-detail-title">
                <AssistantProviderIcon
                    class="provider-detail-icon"
                    :provider="card.instance.driver"
                    :badge="card.badge"
                    :accent-color="card.instance.accentColor"
                />
                <AppTooltip
                    :text="card.displayName"
                    usefulness="overflow"
                >
                    <strong>{{ card.displayName }}</strong>
                </AppTooltip>
                <code
                    v-if="card.versionLabel"
                    class="provider-version"
                    >{{ card.versionLabel }}</code
                >
            </div>
            <div class="provider-detail-header-actions">
                <AppTooltip
                    v-if="card.isDefault && card.isDirty"
                    :text="t('assistant.resetProviderTooltip')"
                >
                    <AppButton
                        :aria-label="t('assistant.resetProvider')"
                        icon="i-ph-arrow-counter-clockwise"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        :disabled="disabled"
                        @click="emit('reset')"
                    />
                </AppTooltip>
                <AppTooltip
                    v-else-if="!card.isDefault"
                    :text="t('assistant.deleteInstance')"
                >
                    <AppButton
                        :aria-label="t('assistant.deleteInstance')"
                        icon="i-ph-trash"
                        color="error"
                        variant="ghost"
                        size="xs"
                        :disabled="disabled"
                        @click="emit('remove')"
                    />
                </AppTooltip>
            </div>
        </header>

        <section class="detail-section">
            <div class="detail-row detail-row--stack">
                <span class="detail-row-title">{{ t('assistant.status') }}</span>
                <div class="status-summary">
                    <span
                        class="status-dot"
                        :class="`is-${card.statusTone}`"
                        aria-hidden="true"
                    />
                    <span class="status-headline">{{ card.statusHeadline }}</span>
                </div>
                <p
                    v-if="card.statusMessage"
                    class="instance-message"
                    >{{ card.statusMessage }}</p
                >
                <p
                    v-if="card.resolvedSummary"
                    class="settings-field-hint provider-meta"
                    >{{ card.resolvedSummary }}</p
                >
                <div class="status-actions">
                    <AppButton
                        :label="t('assistant.refresh')"
                        icon="i-ph-arrows-clockwise"
                        color="neutral"
                        variant="outline"
                        size="xs"
                        :disabled="disabled"
                        @click="emit('refresh')"
                    />
                </div>
            </div>

            <div class="detail-row">
                <div class="detail-row-copy">
                    <span class="detail-row-title">{{ t('assistant.displayName') }}</span>
                </div>
                <div class="detail-row-control detail-row-control--identity">
                    <AppPopover
                        v-model:open="accentPopoverOpen"
                        :content="{ side: 'bottom', align: 'end', sideOffset: 6 }"
                    >
                        <button
                            type="button"
                            class="accent-trigger"
                            :style="card.instance.accentColor ? { backgroundColor: card.instance.accentColor } : undefined"
                            :aria-label="t('assistant.accentColor')"
                            :disabled="disabled"
                        >
                            <AppIcon
                                v-if="!card.instance.accentColor"
                                name="i-ph-plus"
                            />
                        </button>
                        <template #content>
                            <div class="accent-popover">
                                <SettingsAgentAccentSwatches
                                    class="accent-swatches"
                                    :selected-color="card.instance.accentColor"
                                    @select="selectAccentColor"
                                />
                                <AppInput
                                    v-model="accentHexDraft"
                                    placeholder="#2563eb"
                                    size="xs"
                                    autocomplete="off"
                                    class="font-mono"
                                    :aria-label="t('assistant.accentColor')"
                                    @blur="commitAccentHex"
                                    @keydown.enter.prevent="commitAccentHex"
                                />
                                <AppButton
                                    v-if="card.instance.accentColor"
                                    :label="t('assistant.clearAccentColor')"
                                    icon="i-ph-x"
                                    color="neutral"
                                    variant="ghost"
                                    size="xs"
                                    @click="selectAccentColor('')"
                                />
                            </div>
                        </template>
                    </AppPopover>
                    <AppInput
                        v-model="displayNameDraft"
                        size="sm"
                        class="detail-input"
                        :placeholder="card.driverLabel"
                        :aria-label="t('assistant.displayName')"
                        autocomplete="off"
                        :disabled="disabled"
                        @blur="commitDisplayName"
                        @keydown.enter.prevent="commitDisplayName"
                    />
                </div>
            </div>
        </section>

        <section class="detail-section">
            <h4 class="detail-section-heading">{{ t('assistant.runtime') }}</h4>

            <div class="detail-row">
                <div class="detail-row-copy">
                    <span class="detail-row-title">{{ t('assistant.binaryPath') }}</span>
                    <p class="settings-field-hint">{{ t(driverCopy.binaryPathHint) }}</p>
                </div>
                <div class="detail-row-control">
                    <AppInput
                        v-model="binaryPathDraft"
                        size="sm"
                        class="detail-input font-mono"
                        :placeholder="card.instance.driver"
                        :aria-label="t('assistant.binaryPath')"
                        autocomplete="off"
                        :disabled="disabled"
                        @blur="commitBinaryPath"
                        @keydown.enter.prevent="commitBinaryPath"
                    />
                </div>
            </div>

            <div class="detail-row">
                <div class="detail-row-copy">
                    <span class="detail-row-title">{{ t(driverCopy.homePathLabel) }}</span>
                    <p class="settings-field-hint">{{ t(driverCopy.homePathHint) }}</p>
                </div>
                <div class="detail-row-control">
                    <AppInput
                        v-model="homePathDraft"
                        size="sm"
                        class="detail-input font-mono"
                        :placeholder="driverCopy.homePathPlaceholder"
                        :aria-label="t(driverCopy.homePathLabel)"
                        autocomplete="off"
                        :disabled="disabled"
                        @blur="commitHomePath"
                        @keydown.enter.prevent="commitHomePath"
                    />
                </div>
            </div>

            <div
                v-if="card.instance.driver === 'codex'"
                class="detail-row"
            >
                <div class="detail-row-copy">
                    <span class="detail-row-title">{{ t('assistant.shadowHomePath') }}</span>
                    <p class="settings-field-hint">{{ t('assistant.shadowHomePathHint') }}</p>
                </div>
                <div class="detail-row-control">
                    <AppInput
                        v-model="shadowHomePathDraft"
                        size="sm"
                        class="detail-input font-mono"
                        placeholder="~/.codex-evb/personal"
                        :aria-label="t('assistant.shadowHomePath')"
                        autocomplete="off"
                        :disabled="disabled"
                        @blur="commitShadowHomePath"
                        @keydown.enter.prevent="commitShadowHomePath"
                    />
                </div>
            </div>

            <div class="detail-row">
                <div class="detail-row-copy">
                    <span class="detail-row-title">{{ t('assistant.launchArgs') }}</span>
                    <p class="settings-field-hint">{{ card.launchArgsHint || t(driverCopy.launchArgsHint) }}</p>
                </div>
                <div
                    class="detail-row-control detail-row-control--secret"
                    @focusout="handleLaunchArgsFocusOut"
                >
                    <AppInput
                        v-model="launchArgsDraft"
                        size="sm"
                        class="detail-input font-mono"
                        :type="card.instance.launchArgsSecret ? 'password' : 'text'"
                        :placeholder="card.launchArgsHint || ''"
                        :aria-label="t('assistant.launchArgs')"
                        autocomplete="off"
                        :disabled="disabled"
                        @keydown.enter.prevent="commitLaunchArgs"
                    />
                    <AppTooltip :text="t(card.instance.launchArgsSecret ? 'assistant.sensitiveStored' : 'assistant.plainText')">
                        <AppButton
                            :aria-label="t('assistant.secret')"
                            :aria-pressed="Boolean(card.instance.launchArgsSecret)"
                            :icon="card.instance.launchArgsSecret ? 'i-ph-lock' : 'i-ph-lock-open'"
                            color="neutral"
                            variant="ghost"
                            size="xs"
                            :disabled="disabled || (Boolean(card.instance.launchArgsSecret) && card.instance.launchArgsConfigured === true)"
                            @mousedown.prevent
                            @click="toggleLaunchArgsSecret"
                        />
                    </AppTooltip>
                    <AppTooltip
                        v-if="card.instance.launchArgsSecret && card.instance.launchArgsConfigured === true"
                        :text="t('assistant.clearLaunchArgs')"
                    >
                        <AppButton
                            :aria-label="t('assistant.clearLaunchArgs')"
                            icon="i-ph-x"
                            color="error"
                            variant="ghost"
                            size="xs"
                            :disabled="disabled"
                            @mousedown.prevent
                            @click="clearSecretLaunchArgs"
                        />
                    </AppTooltip>
                </div>
            </div>
        </section>

        <section class="detail-section">
            <h4 class="detail-section-heading">{{ t('assistant.environment') }}</h4>
            <div class="detail-row detail-row--stack">
                <div class="detail-row-header">
                    <div class="detail-row-copy">
                        <span class="detail-row-title">{{ t('assistant.environmentVariables') }}</span>
                        <p class="settings-field-hint">{{ t('assistant.environmentDescription') }}</p>
                    </div>
                    <AppButton
                        :label="t('assistant.addEnvironment')"
                        icon="i-ph-plus"
                        color="neutral"
                        variant="outline"
                        size="xs"
                        :disabled="disabled"
                        @click="emit('add-environment')"
                    />
                </div>

                <!-- Always laid out, so a validation message never moves the rows below it. -->
                <p
                    class="environment-error"
                    role="alert"
                    >{{ environmentError }}</p
                >

                <div
                    v-if="card.instance.environment.length"
                    class="environment-list"
                >
                    <div
                        v-for="entry in card.instance.environment"
                        :key="entry.uiId"
                        class="environment-row"
                        @focusout="handleEnvironmentRowFocusOut"
                    >
                        <AppInput
                            :model-value="entry.name"
                            size="sm"
                            class="env-name font-mono"
                            :aria-label="t('assistant.environmentName')"
                            placeholder="VARIABLE_NAME"
                            autocomplete="off"
                            :disabled="disabled || (entry.secret && entry.configured === true)"
                            @update:model-value="emit('update-environment', entry.uiId, { name: String($event) }, false)"
                            @keydown.enter.prevent="emit('commit-environment')"
                        />
                        <AppInput
                            :model-value="entry.value"
                            size="sm"
                            class="env-value font-mono"
                            :aria-label="t('assistant.environmentValue')"
                            :placeholder="
                                entry.secret && entry.configured ? t('assistant.secretConfigured') : t('assistant.environmentValue')
                            "
                            :type="entry.secret ? 'password' : 'text'"
                            autocomplete="off"
                            :disabled="disabled"
                            @update:model-value="emit('update-environment', entry.uiId, { value: String($event) }, false)"
                            @keydown.enter.prevent="emit('commit-environment')"
                        />
                        <AppTooltip :text="t(entry.secret ? 'assistant.sensitiveStored' : 'assistant.plainText')">
                            <AppButton
                                :aria-label="t('assistant.secret')"
                                :aria-pressed="entry.secret"
                                :icon="entry.secret ? 'i-ph-lock' : 'i-ph-lock-open'"
                                color="neutral"
                                variant="ghost"
                                size="xs"
                                :disabled="disabled || (entry.secret && entry.configured === true)"
                                @mousedown.prevent
                                @click="emit('update-environment', entry.uiId, { secret: !entry.secret }, true)"
                            />
                        </AppTooltip>
                        <AppButton
                            :aria-label="t('assistant.removeEnvironment')"
                            icon="i-ph-x"
                            color="error"
                            variant="ghost"
                            size="xs"
                            :disabled="disabled"
                            @mousedown.prevent
                            @click="emit('remove-environment', entry.uiId)"
                        />
                    </div>
                </div>
            </div>
        </section>

        <section class="detail-section">
            <h4 class="detail-section-heading">{{ t('assistant.modelsSection') }}</h4>
            <div class="detail-row detail-row--stack">
                <div class="models-toolbar">
                    <AppInput
                        v-if="card.models.length > 8 || modelFilter.length > 0"
                        v-model="modelFilter"
                        size="xs"
                        class="models-filter"
                        :placeholder="t('assistant.filterModels')"
                        :aria-label="t('assistant.filterModels')"
                        autocomplete="off"
                    />
                    <div class="models-meta">
                        <AppButton
                            v-if="reportedModels.length > 0"
                            :label="t(allReportedHidden ? 'assistant.enableAllModels' : 'assistant.disableAllModels')"
                            color="neutral"
                            variant="ghost"
                            size="xs"
                            :disabled="disabled"
                            @click="toggleAllReportedHidden"
                        />
                        <span class="settings-field-hint">{{ modelsSummary }}</span>
                    </div>
                    <AppButton
                        v-if="!addingCustomModel"
                        :label="t('assistant.addCustomModel')"
                        icon="i-ph-plus"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        class="models-add-button"
                        :disabled="disabled"
                        @click="openCustomModelInput"
                    />
                </div>

                <div
                    v-if="addingCustomModel"
                    class="custom-model-form"
                >
                    <AppInput
                        v-model="customModelSlug"
                        size="sm"
                        class="font-mono"
                        :placeholder="driverCopy.customModelPlaceholder"
                        :aria-label="t('assistant.customModelSlug')"
                        autocomplete="off"
                        :disabled="disabled"
                        @keydown.enter.prevent="addCustomModel"
                        @keydown.esc.prevent="cancelCustomModel"
                    />
                    <AppInput
                        v-model="customModelName"
                        size="sm"
                        :placeholder="t('assistant.customModelName')"
                        :aria-label="t('assistant.customModelName')"
                        autocomplete="off"
                        :disabled="disabled"
                        @keydown.enter.prevent="addCustomModel"
                        @keydown.esc.prevent="cancelCustomModel"
                    />
                    <div class="custom-model-actions">
                        <AppButton
                            :label="t('assistant.addModelAction')"
                            size="xs"
                            :disabled="disabled"
                            @click="addCustomModel"
                        />
                        <AppButton
                            :label="t('common.cancel')"
                            color="neutral"
                            variant="ghost"
                            size="xs"
                            @click="cancelCustomModel"
                        />
                    </div>
                </div>
                <p
                    v-if="customModelError"
                    class="custom-model-error"
                    role="alert"
                    >{{ customModelError }}</p
                >

                <div
                    v-if="groupedModels.length"
                    class="models-list app-scrollbar"
                >
                    <template
                        v-for="group in groupedModels"
                        :key="group.key"
                    >
                        <div
                            v-if="group.label"
                            class="models-group-label"
                            >{{ group.label }}</div
                        >
                        <div
                            v-for="model in group.models"
                            :key="model.id"
                            class="model-row"
                            :class="{ 'is-hidden': isModelHidden(model) }"
                        >
                            <div class="model-row-info">
                                <span class="model-row-label">{{ model.label }}</span>
                                <code
                                    v-if="model.label !== model.id"
                                    class="model-row-slug"
                                    >{{ model.id }}</code
                                >
                                <span
                                    v-if="model.isCustom"
                                    class="model-custom-tag"
                                    >{{ t('assistant.customModelTag') }}</span
                                >
                            </div>
                            <div class="model-row-actions">
                                <AppButton
                                    :aria-label="`${t(isFavorite(model.id) ? 'assistant.removeFavorite' : 'assistant.addFavorite')}: ${model.label}`"
                                    :aria-pressed="isFavorite(model.id)"
                                    :icon="isFavorite(model.id) ? 'i-ph-star-fill' : 'i-ph-star'"
                                    color="neutral"
                                    variant="ghost"
                                    size="xs"
                                    :class="{ 'is-favorite-btn': isFavorite(model.id) }"
                                    @click="toggleFavorite(card.instance.id, model.id)"
                                />
                                <AppButton
                                    v-if="model.isCustom"
                                    :aria-label="`${t('assistant.removeCustomModel')}: ${model.label}`"
                                    icon="i-ph-x"
                                    color="error"
                                    variant="ghost"
                                    size="xs"
                                    :disabled="disabled"
                                    @click="removeCustomModel(model.id)"
                                />
                                <AppButton
                                    v-else
                                    :aria-label="`${t(isModelHidden(model) ? 'assistant.showModel' : 'assistant.hideModel')}: ${model.label}`"
                                    :aria-pressed="isModelHidden(model)"
                                    :icon="isModelHidden(model) ? 'i-ph-eye-slash' : 'i-ph-eye'"
                                    color="neutral"
                                    variant="ghost"
                                    size="xs"
                                    :disabled="disabled"
                                    @click="toggleModelHidden(model.id)"
                                />
                            </div>
                        </div>
                    </template>
                </div>
                <p
                    v-else
                    class="settings-field-hint"
                    >{{ t(modelFilter.trim() ? 'assistant.noModelsFound' : 'assistant.noReportedModels') }}</p
                >
            </div>
        </section>
    </article>
</template>

<script setup lang="ts">
import type { IAgentAssistantModelOption } from '@contracts/agent';
import {
    normalizeAssistantAccentColor,
    type IAssistantCustomModel,
    type IAssistantInstanceConfig,
    type TAssistantDriver,
} from '@contracts/assistant';
import type { TSettingsAssistantStatusTone } from '@app/modules/workspace-shell/public/settingsAssistant';
import { AssistantProviderIcon } from '@app/modules/agent-panel/public/component-exports/assistantProviderIcon';
import { modelPickerKey, useAssistantModelFavorites } from '@app/modules/agent-panel/public/providerPresentation';
import { useTypedI18n } from '@app/composables/useTypedI18n';
import SettingsAgentAccentSwatches from './SettingsAgentAccentSwatches.vue';

export interface IEditableAssistantEnvironmentEntry {
    uiId: string;
    name: string;
    value: string;
    secret: boolean;
    configured?: boolean | undefined;
    isNew?: boolean | undefined;
}

export interface IEditableAssistantInstanceConfig extends Omit<IAssistantInstanceConfig, 'environment'> {
    environment: IEditableAssistantEnvironmentEntry[];
}

export interface ISettingsAgentInstanceCardModel {
    instance: IEditableAssistantInstanceConfig;
    displayName: string;
    driverLabel: string;
    badge: string;
    isDefault: boolean;
    isDirty: boolean;
    statusTone: TSettingsAssistantStatusTone;
    statusHeadline: string;
    statusMessage: string;
    resolvedSummary: string;
    versionLabel: string | null;
    models: readonly IAgentAssistantModelOption[];
    launchArgsHint: string;
}

const props = defineProps<{
    card: ISettingsAgentInstanceCardModel;
    disabled: boolean;
    environmentError: string;
}>();

const emit = defineEmits<{
    refresh: [];
    reset: [];
    remove: [];
    'commit-instance': [patch: Partial<IEditableAssistantInstanceConfig>];
    'add-environment': [];
    'update-environment': [uiId: string, patch: Partial<Omit<IEditableAssistantEnvironmentEntry, 'uiId'>>, commit: boolean];
    'commit-environment': [];
    'remove-environment': [uiId: string];
}>();

const { t } = useTypedI18n();
const { favoriteKeys, toggleFavorite } = useAssistantModelFavorites();

const DRIVER_COPY = {
    codex: {
        binaryPathHint: 'assistant.codexBinaryPathHint',
        homePathLabel: 'assistant.codexHomePath',
        homePathHint: 'assistant.codexHomePathHint',
        homePathPlaceholder: '~/.codex',
        launchArgsHint: 'assistant.codexLaunchArgsHint',
        customModelPlaceholder: 'gpt-6-custom',
    },
    claude: {
        binaryPathHint: 'assistant.claudeBinaryPathHint',
        homePathLabel: 'assistant.claudeHomePath',
        homePathHint: 'assistant.claudeHomePathHint',
        homePathPlaceholder: '~/.claude',
        launchArgsHint: 'assistant.claudeLaunchArgsHint',
        customModelPlaceholder: 'claude-custom',
    },
    pi: {
        binaryPathHint: 'assistant.piBinaryPathHint',
        homePathLabel: 'assistant.piHomePath',
        homePathHint: 'assistant.piHomePathHint',
        homePathPlaceholder: '~/.pi/agent',
        launchArgsHint: 'assistant.piLaunchArgsHint',
        customModelPlaceholder: 'anthropic/claude-sonnet-4-5',
    },
} as const satisfies Record<
    TAssistantDriver,
    {
        binaryPathHint: 'assistant.codexBinaryPathHint' | 'assistant.claudeBinaryPathHint' | 'assistant.piBinaryPathHint';
        homePathLabel: 'assistant.codexHomePath' | 'assistant.claudeHomePath' | 'assistant.piHomePath';
        homePathHint: 'assistant.codexHomePathHint' | 'assistant.claudeHomePathHint' | 'assistant.piHomePathHint';
        homePathPlaceholder: string;
        launchArgsHint: 'assistant.codexLaunchArgsHint' | 'assistant.claudeLaunchArgsHint' | 'assistant.piLaunchArgsHint';
        customModelPlaceholder: string;
    }
>;

const driverCopy = computed(() => DRIVER_COPY[props.card.instance.driver]);

const accentPopoverOpen = ref(false);
const accentHexDraft = ref('');
const displayNameDraft = ref('');
const binaryPathDraft = ref('');
const homePathDraft = ref('');
const shadowHomePathDraft = ref('');
const launchArgsDraft = ref('');
const modelFilter = ref('');
const addingCustomModel = ref(false);
const customModelSlug = ref('');
const customModelName = ref('');
const customModelError = ref('');

function syncDrafts(instance: IEditableAssistantInstanceConfig) {
    displayNameDraft.value = instance.displayName;
    binaryPathDraft.value = instance.binaryPath ?? '';
    homePathDraft.value = instance.homePath ?? '';
    shadowHomePathDraft.value = instance.shadowHomePath ?? '';
    launchArgsDraft.value = instance.launchArgs ?? '';
    accentHexDraft.value = instance.accentColor ?? '';
}

watch(
    [
        () => props.card.instance.id,
        () => props.card.instance.displayName,
        () => props.card.instance.binaryPath,
        () => props.card.instance.homePath,
        () => props.card.instance.shadowHomePath,
        () => props.card.instance.launchArgs,
        () => props.card.instance.launchArgsSecret,
        () => props.card.instance.launchArgsConfigured,
        () => props.card.instance.accentColor,
    ],
    ([id, displayName, binaryPath, homePath, shadowHomePath, launchArgs, _secret, _configured, accentColor], prev) => {
        if (!prev || id !== prev[0]) {
            syncDrafts(props.card.instance);
            return;
        }
        if (displayName !== prev[1]) {
            displayNameDraft.value = displayName;
        }
        if (binaryPath !== prev[2]) {
            binaryPathDraft.value = binaryPath ?? '';
        }
        if (homePath !== prev[3]) {
            homePathDraft.value = homePath ?? '';
        }
        if (shadowHomePath !== prev[4]) {
            shadowHomePathDraft.value = shadowHomePath ?? '';
        }
        if (launchArgs !== prev[5] || _secret !== prev[6] || _configured !== prev[7]) {
            launchArgsDraft.value = launchArgs ?? '';
        }
        if (accentColor !== prev[8]) {
            accentHexDraft.value = accentColor ?? '';
        }
    },
    { immediate: true },
);

watch(
    () => props.card.instance.id,
    () => {
        modelFilter.value = '';
        addingCustomModel.value = false;
        customModelSlug.value = '';
        customModelName.value = '';
        customModelError.value = '';
    },
);

function selectAccentColor(color: string) {
    const normalized = normalizeAssistantAccentColor(color);
    accentHexDraft.value = normalized ?? '';
    accentPopoverOpen.value = false;
    if (normalized !== props.card.instance.accentColor) {
        emit('commit-instance', { accentColor: normalized });
    }
}

function commitAccentHex() {
    const trimmed = accentHexDraft.value.trim();
    if (!trimmed) {
        selectAccentColor('');
        return;
    }
    const normalized = normalizeAssistantAccentColor(trimmed);
    if (normalized) {
        selectAccentColor(normalized);
    } else {
        accentHexDraft.value = props.card.instance.accentColor ?? '';
    }
}

function commitDisplayName() {
    const trimmed = displayNameDraft.value.trim() || props.card.driverLabel;
    displayNameDraft.value = trimmed;
    if (trimmed !== props.card.instance.displayName) {
        emit('commit-instance', { displayName: trimmed });
    }
}

function commitBinaryPath() {
    const trimmed = binaryPathDraft.value.trim();
    binaryPathDraft.value = trimmed;
    const next = trimmed || undefined;
    if (next !== (props.card.instance.binaryPath || undefined)) {
        emit('commit-instance', { binaryPath: next });
    }
}

function commitHomePath() {
    const trimmed = homePathDraft.value.trim();
    homePathDraft.value = trimmed;
    const next = trimmed || undefined;
    if (next !== (props.card.instance.homePath || undefined)) {
        emit('commit-instance', { homePath: next });
    }
}

function commitShadowHomePath() {
    const trimmed = shadowHomePathDraft.value.trim();
    shadowHomePathDraft.value = trimmed;
    const next = trimmed || undefined;
    if (next !== (props.card.instance.shadowHomePath || undefined)) {
        emit('commit-instance', { shadowHomePath: next });
    }
}

function handleLaunchArgsFocusOut(event: FocusEvent) {
    const container = event.currentTarget;
    if (container instanceof HTMLElement && event.relatedTarget instanceof Node && container.contains(event.relatedTarget)) {
        return;
    }
    commitLaunchArgs();
}

function handleEnvironmentRowFocusOut(event: FocusEvent) {
    const container = event.currentTarget;
    if (container instanceof HTMLElement && event.relatedTarget instanceof Node && container.contains(event.relatedTarget)) {
        return;
    }
    emit('commit-environment');
}

function commitLaunchArgs() {
    const next = launchArgsDraft.value;
    if (next !== (props.card.instance.launchArgs ?? '')) {
        emit('commit-instance', { launchArgs: next });
    }
}

function toggleLaunchArgsSecret() {
    if (props.card.instance.launchArgsSecret && props.card.instance.launchArgsConfigured === true) {
        return;
    }
    emit('commit-instance', {
        launchArgs: launchArgsDraft.value,
        launchArgsSecret: !props.card.instance.launchArgsSecret,
    });
}

function clearSecretLaunchArgs() {
    launchArgsDraft.value = '';
    emit('commit-instance', {
        launchArgs: '',
        launchArgsSecret: false,
        launchArgsConfigured: false,
    });
}

const hiddenModelSet = computed(() => new Set(props.card.instance.hiddenModels ?? []));
const reportedModels = computed(() => props.card.models.filter((model) => !model.isCustom));
const allReportedHidden = computed(
    () => reportedModels.value.length > 0 && reportedModels.value.every((model) => hiddenModelSet.value.has(model.id)),
);

function isFavorite(modelId: string) {
    return favoriteKeys.value.has(modelPickerKey(props.card.instance.id, modelId));
}

function isModelHidden(model: IAgentAssistantModelOption) {
    return !model.isCustom && hiddenModelSet.value.has(model.id);
}

const filteredModels = computed(() => {
    const q = modelFilter.value.trim().toLowerCase();
    if (!q) {
        return props.card.models;
    }
    return props.card.models.filter((model) => model.label.toLowerCase().includes(q) || model.id.toLowerCase().includes(q));
});

const groupedModels = computed(() => {
    const favorites: IAgentAssistantModelOption[] = [];
    const visible: IAgentAssistantModelOption[] = [];
    const hidden: IAgentAssistantModelOption[] = [];
    for (const model of filteredModels.value) {
        if (isFavorite(model.id)) {
            favorites.push(model);
        } else if (isModelHidden(model)) {
            hidden.push(model);
        } else {
            visible.push(model);
        }
    }
    const groups: Array<{ key: string; label: string; models: IAgentAssistantModelOption[] }> = [];
    if (favorites.length) {
        groups.push({ key: 'favorites', label: t('assistant.favorites'), models: favorites });
    }
    if (visible.length) {
        groups.push({ key: 'visible', label: favorites.length ? t('assistant.allModels') : '', models: visible });
    }
    if (hidden.length) {
        groups.push({ key: 'hidden', label: t('assistant.hiddenModels'), models: hidden });
    }
    return groups;
});

const modelsSummary = computed(() => {
    const total = props.card.models.length;
    const favoriteCount = props.card.models.filter((model) => isFavorite(model.id)).length;
    const hiddenCount = reportedModels.value.filter((model) => hiddenModelSet.value.has(model.id)).length;
    const parts = [t('assistant.modelCount', { count: total })];
    if (favoriteCount > 0) {
        parts.push(t('assistant.favoriteCount', { count: favoriteCount }));
    }
    if (hiddenCount > 0) {
        parts.push(t('assistant.hiddenCount', { count: hiddenCount }));
    }
    return parts.join(' · ');
});

function toggleModelHidden(modelId: string) {
    const current = props.card.instance.hiddenModels ?? [];
    const next = hiddenModelSet.value.has(modelId) ? current.filter((id) => id !== modelId) : [...current, modelId];
    emit('commit-instance', { hiddenModels: next.length ? next : undefined });
}

function toggleAllReportedHidden() {
    const next = allReportedHidden.value ? undefined : reportedModels.value.map((model) => model.id);
    emit('commit-instance', { hiddenModels: next });
}

function openCustomModelInput() {
    addingCustomModel.value = true;
    customModelError.value = '';
}

function cancelCustomModel() {
    addingCustomModel.value = false;
    customModelSlug.value = '';
    customModelName.value = '';
    customModelError.value = '';
}

function addCustomModel() {
    const slug = customModelSlug.value.trim();
    if (!slug) {
        customModelError.value = t('assistant.customModelRequired');
        return;
    }
    if (slug.length > 128) {
        customModelError.value = t('assistant.customModelTooLong');
        return;
    }
    if (props.card.models.some((model) => model.id === slug)) {
        customModelError.value = t('assistant.customModelDuplicate');
        return;
    }
    const existing = props.card.instance.customModels ?? [];
    const name = customModelName.value.trim();
    const next: IAssistantCustomModel[] = [...existing, { slug, ...(name && name !== slug ? { name } : {}) }];
    emit('commit-instance', { customModels: next });
    cancelCustomModel();
}

function removeCustomModel(slug: string) {
    const next = (props.card.instance.customModels ?? []).filter((entry) => entry.slug !== slug);
    emit('commit-instance', { customModels: next.length ? next : undefined });
}
</script>

<style scoped>
.provider-detail {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
    padding: 0 var(--app-space-12xl) var(--app-space-10xl);
    min-inline-size: 0;
}

.provider-detail-header {
    position: sticky;
    top: 0;
    z-index: var(--app-z-local-sticky);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-6xl);
    padding: var(--app-space-10xl) 0 var(--app-space-6xl);
    border-block-end: var(--app-hairline-height) solid var(--app-border);
    background: var(--app-start-bg);
}

.provider-detail-title {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
    min-width: 0;
    font-size: var(--app-text-size-body);
}

.provider-detail-title strong {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.provider-detail-icon {
    font-size: var(--app-text-size-title-sm);
}

.provider-version {
    color: var(--app-text-muted);
    font-family: var(--app-font-mono);
    font-size: var(--app-text-size-kicker);
}

.provider-detail-header-actions {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    flex-shrink: 0;
}

.detail-section {
    display: flex;
    flex-direction: column;
    gap: 0;
}

.detail-section + .detail-section {
    padding-block-start: var(--app-space-12xl);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.detail-section-heading {
    margin: 0 0 var(--app-space-3xl);
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
}

.detail-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-9xl);
    padding: var(--app-space-6xl) 0;
    border-top: 1px solid color-mix(in oklab, var(--app-border) 60%, transparent);
    min-width: 0;
}

.detail-section > .detail-row:first-of-type {
    border-top: 0;
    padding-top: 0;
}

.detail-row--stack {
    flex-direction: column;
    align-items: stretch;
    gap: var(--app-space-3xl);
}

.detail-row-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--app-space-6xl);
}

.detail-row-copy {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xs);
    flex: 1 1 auto;
    min-width: 0;
}

.detail-row-title {
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
}

.detail-row-control {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--app-space-sm);
    flex: 0 1 16rem;
    min-width: 0;
}

.detail-row-control--identity,
.detail-row-control--secret {
    flex: 0 1 18rem;
}

.detail-input {
    width: 100%;
    min-width: 0;
}

.status-summary {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
}

.status-dot {
    width: var(--app-space-3xl);
    height: var(--app-space-3xl);
    border-radius: var(--app-radius-full);
    flex-shrink: 0;
    background: var(--app-text-dimmed);
}

.status-dot.is-ready {
    background: var(--app-success);
}

.status-dot.is-warning {
    background: var(--app-warning);
}

.status-dot.is-error {
    background: var(--app-error);
}

.status-dot.is-disabled,
.status-dot.is-checking {
    background: var(--app-text-dimmed);
}

.status-headline {
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
}

.instance-message {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    user-select: text;
    font-size: var(--app-text-size-kicker);
    color: var(--app-text-muted);
}

.provider-meta {
    font-family: var(--app-font-mono);
    overflow-wrap: anywhere;
}

.status-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
    padding-top: var(--app-space-sm);
}

.accent-trigger {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--app-control-height-sm);
    height: var(--app-control-height-sm);
    flex-shrink: 0;
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-md);
    background: transparent;
    color: var(--app-text-muted);
    cursor: pointer;
}

.accent-trigger:hover {
    background: var(--app-toolbar-control-hover-bg);
    color: var(--app-text);
}

.accent-trigger:focus-visible {
    outline: 2px solid var(--app-primary);
    outline-offset: 2px;

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: 2px;
    }
}

.accent-popover {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    padding: var(--app-space-6xl);
    width: var(--app-assistant-accent-popover-width);
}

.accent-popover > .accent-swatches {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: var(--app-space-3xl);
    justify-items: center;
}

.environment-error {
    min-block-size: calc(var(--app-line-height-text) * 1em);
    margin: 0;
    color: var(--app-error);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-text);
    overflow-wrap: anywhere;
}

.environment-list {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-6xl);
}

.environment-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
    padding: var(--app-space-xs) 0;
}

.environment-row + .environment-row {
    padding-block-start: var(--app-space-6xl);
    border-block-start: var(--app-hairline-height) solid color-mix(in oklab, var(--app-border) 55%, transparent);
}

.env-name {
    flex: 1 1 9rem;
    min-width: 0;
}

.env-value {
    flex: 1.4 1 11rem;
    min-width: 0;
}

.models-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xl);
}

.models-filter {
    width: var(--app-assistant-models-filter-width);
    max-width: 100%;
}

.models-meta {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.models-add-button {
    margin-left: auto;
}

.custom-model-form {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
    gap: var(--app-space-sm);
    align-items: center;
}

.custom-model-actions {
    display: flex;
    gap: var(--app-space-sm);
}

.custom-model-error {
    margin: 0;
    color: var(--app-error);
    font-size: var(--app-text-size-kicker);
}

.models-list {
    display: flex;
    flex-direction: column;
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.models-group-label {
    padding: var(--app-space-6xl) 0 var(--app-space-xs);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-semibold);
    text-transform: none;
    letter-spacing: normal;
}

.model-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    padding: var(--app-space-sm) 0;
    border-block-start: var(--app-hairline-height) solid color-mix(in oklab, var(--app-border) 45%, transparent);
}

.model-row:first-child {
    border-block-start: 0;
}

.model-row.is-hidden {
    opacity: var(--app-opacity-muted);
}

/* The copy column shrinks and long unbroken slugs wrap, so the row's buttons stay visible. */
.model-row-info {
    display: flex;
    align-items: baseline;
    flex: 1 1 auto;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
    min-width: 0;
    max-width: 100%;
}

.model-row-label {
    min-width: 0;
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    overflow-wrap: anywhere;
}

.model-row-slug {
    min-width: 0;
    color: var(--app-text-dimmed);
    font-family: var(--app-font-mono);
    font-size: var(--app-text-size-caption);
    overflow-wrap: anywhere;
}

.model-custom-tag {
    padding: 0 var(--app-space-sm);
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-full);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-micro);
}

.model-row-actions {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xs);
    flex-shrink: 0;
}

.is-favorite-btn {
    color: var(--app-warning);
}

.font-mono {
    font-family: var(--app-font-mono);
}

@container (max-width: 34rem) {
    .detail-row {
        flex-direction: column;
        align-items: stretch;
        gap: var(--app-space-3xl);
    }

    .detail-row-control,
    .detail-row-control--identity,
    .detail-row-control--secret {
        flex: 1 1 auto;
        justify-content: flex-start;
    }

    .custom-model-form {
        grid-template-columns: minmax(0, 1fr);
    }
}
</style>
