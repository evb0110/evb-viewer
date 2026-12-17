<template>
    <fieldset class="settings-section settings-section--wide">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.assistantPanel') }}</legend>
        <div class="settings-agent-card settings-agent-card-row">
            <div class="settings-agent-main">
                <strong class="settings-agent-heading">{{
                    t(assistantPanelEnabled ? 'settings.assistantPanelStatusEnabled' : 'settings.assistantPanelStatusDisabled')
                }}</strong>
                <p class="settings-field-hint app-inspector-note">{{ t('settings.assistantPanelDescription') }}</p>
            </div>
            <AppSwitch
                :model-value="assistantPanelEnabled"
                :label="t('settings.assistantPanelToggle')"
                size="sm"
                @update:model-value="emit('update:assistantPanelEnabled', $event)"
            />
        </div>

        <div class="providers-header">
            <div class="providers-header-left">
                <h3 class="providers-title">{{ t('assistant.providers') }}</h3>
                <AppTooltip :text="t('assistant.addProvider')">
                    <AppButton
                        :aria-label="t('assistant.addProvider')"
                        icon="i-ph-plus"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        :disabled="!!activeAction"
                        @click="addModalOpen = true"
                    />
                </AppTooltip>
            </div>
            <AppButton
                :label="refreshHeaderLabel"
                icon="i-ph-arrows-clockwise"
                color="neutral"
                variant="ghost"
                size="xs"
                :loading="activeAction === 'refresh'"
                :disabled="!!activeAction"
                @click="refreshAllProviders"
            />
        </div>

        <p
            v-if="instanceError"
            class="instance-error"
            role="alert"
            >{{ instanceError }}</p
        >

        <div class="providers-split-host">
            <div class="providers-split">
                <div
                    ref="railRef"
                    class="providers-rail"
                    role="list"
                    :aria-label="t('assistant.providers')"
                >
                    <div
                        v-for="card in instanceCards"
                        :key="card.instance.id"
                        class="provider-rail-row"
                        :class="{
                            'is-selected': selectedCard?.instance.id === card.instance.id,
                            'is-disabled': !card.instance.enabled && selectedCard?.instance.id !== card.instance.id,
                        }"
                        role="listitem"
                    >
                        <div class="provider-rail-main">
                            <button
                                type="button"
                                class="provider-rail-select"
                                :aria-label="t('assistant.selectProvider', { name: card.displayName })"
                                :aria-pressed="selectedCard?.instance.id === card.instance.id"
                                @click="selectedInstanceId = card.instance.id"
                            />
                            <AssistantProviderIcon
                                class="provider-rail-icon"
                                :provider="card.instance.driver"
                                :badge="card.badge"
                                :accent-color="card.instance.accentColor"
                            />
                            <div class="provider-rail-copy">
                                <div class="provider-rail-heading">
                                    <AppTooltip
                                        :text="card.displayName"
                                        usefulness="overflow"
                                    >
                                        <span class="provider-rail-name">{{ card.displayName }}</span>
                                    </AppTooltip>
                                    <code
                                        v-if="card.versionLabel"
                                        class="provider-rail-version"
                                        >{{ card.versionLabel }}</code
                                    >
                                </div>
                                <div class="provider-rail-status">
                                    <span
                                        class="rail-status-dot"
                                        :class="`is-${card.statusTone}`"
                                        aria-hidden="true"
                                    />
                                    <AppTooltip
                                        :text="card.statusHeadline"
                                        usefulness="overflow"
                                    >
                                        <span class="rail-status-text">{{ card.statusHeadline }}</span>
                                    </AppTooltip>
                                </div>
                            </div>
                        </div>
                        <AppSwitch
                            :model-value="card.instance.enabled"
                            :aria-label="t('assistant.enableProvider', { name: card.displayName })"
                            size="sm"
                            :disabled="!!activeAction"
                            @update:model-value="toggleInstanceEnabled(card.instance.id, $event)"
                        />
                    </div>
                    <button
                        type="button"
                        class="providers-add-row"
                        :disabled="!!activeAction"
                        @click="addModalOpen = true"
                    >
                        <AppIcon name="i-ph-plus" />
                        <span>{{ t('assistant.addProvider') }}</span>
                    </button>
                </div>

                <div
                    ref="detailPaneRef"
                    class="providers-detail-pane"
                    data-provider-detail
                >
                    <SettingsAgentInstanceCard
                        v-if="selectedCard"
                        :card="selectedCard"
                        :disabled="!!activeAction"
                        :environment-error="environmentErrors.get(selectedCard.instance.id) ?? ''"
                        @refresh="refreshInstance(selectedCard.instance.id)"
                        @reset="requestConfirm('reset', selectedCard)"
                        @remove="requestConfirm('delete', selectedCard)"
                        @commit-instance="commitInstancePatch(selectedCard.instance.id, $event)"
                        @add-environment="addEnvironmentEntry(selectedCard.instance.id)"
                        @update-environment="handleSelectedEnvironmentUpdate"
                        @commit-environment="commitEnvironmentEntries(selectedCard.instance.id)"
                        @remove-environment="removeEnvironmentEntry(selectedCard.instance.id, $event)"
                    />
                </div>
            </div>
        </div>
    </fieldset>

    <SettingsAgentAddProviderModal
        v-model:open="addModalOpen"
        :existing-ids="existingInstanceIds"
        :disabled="!!activeAction"
        @create="createInstance"
    />

    <AppModal
        :open="confirmAction !== null"
        :title="confirmAction?.kind === 'reset' ? t('assistant.resetProviderTitle') : t('assistant.deleteProviderTitle')"
        @update:open="if (!$event) confirmAction = null;"
    >
        <template #description>
            <span class="app-visually-hidden">{{ confirmDescription }}</span>
        </template>
        <template #body>
            <p class="confirm-copy">{{ confirmDescription }}</p>
        </template>
        <template #footer>
            <AppButton
                :label="t('common.cancel')"
                color="neutral"
                variant="outline"
                :disabled="!!activeAction"
                @click="confirmAction = null"
            />
            <AppButton
                :label="confirmAction?.kind === 'reset' ? t('assistant.resetProvider') : t('assistant.deleteInstance')"
                :color="confirmAction?.kind === 'reset' ? 'neutral' : 'error'"
                :disabled="!!activeAction"
                @click="executeConfirmedAction"
            />
        </template>
    </AppModal>

    <div class="settings-agent-mcp-section">
        <fieldset class="settings-section settings-section--wide">
            <legend class="settings-section-title app-inspector-title">{{ t('settings.agentMcp') }}</legend>

            <div class="settings-agent-card">
                <div class="settings-agent-main">
                    <div class="settings-agent-status">
                        <AppIcon
                            :name="statusIcon"
                            class="settings-agent-status-icon"
                            :class="statusClass"
                        />
                        <span class="settings-agent-status-label">{{ statusLabel }}</span>
                    </div>
                    <p class="settings-field-hint app-inspector-note">{{ statusHint }}</p>
                </div>

                <div class="settings-agent-actions">
                    <AppButton
                        :label="primaryActionLabel"
                        :icon="primaryActionIcon"
                        color="neutral"
                        :variant="status?.enabled && !needsRepair ? 'soft' : 'solid'"
                        :loading="isBusy"
                        :disabled="isBusy || !status"
                        @click="emit('setEnabled', primaryActionEnabled)"
                    />
                    <AppButton
                        :label="t('settings.agentMcpSetupGuide')"
                        icon="i-ph-info"
                        color="neutral"
                        variant="outline"
                        :disabled="!status"
                        @click="setupGuideOpen = true"
                    />
                    <AppButton
                        :aria-label="t('settings.agentMcpRefresh')"
                        icon="i-ph-arrows-clockwise"
                        color="neutral"
                        variant="ghost"
                        :loading="isBusy"
                        :disabled="isBusy"
                        @click="emit('refresh')"
                    />
                </div>
            </div>

            <dl
                v-if="status"
                class="settings-agent-details"
            >
                <div>
                    <dt>{{ t('settings.agentMcpServerName') }}</dt>
                    <dd>{{ status.serverName }}</dd>
                </div>
                <div>
                    <dt>{{ t('settings.agentMcpUrl') }}</dt>
                    <dd>{{ status.serverUrl || t('settings.agentMcpUnavailable') }}</dd>
                </div>
                <div>
                    <dt>{{ t('settings.agentMcpCodex') }}</dt>
                    <dd>{{ codexLocationLabel }}</dd>
                </div>
            </dl>

            <div
                v-if="showInstallCodex"
                class="settings-agent-install"
            >
                <p class="settings-field-hint app-inspector-note">{{ t('settings.agentMcpInstallHint') }}</p>
                <AppButton
                    :label="t('settings.agentMcpInstallCodex')"
                    icon="i-ph-arrow-square-out"
                    color="neutral"
                    variant="outline"
                    @click="emit('openInstall')"
                />
            </div>
        </fieldset>
    </div>

    <AppModal
        v-model:open="setupGuideOpen"
        :title="t('settings.agentMcpSetupTitle')"
    >
        <template #description>
            <span class="app-visually-hidden">{{ t('settings.agentMcpSetupDescription') }}</span>
        </template>

        <template #body>
            <div class="settings-agent-guide">
                <p class="settings-field-hint">{{ t('settings.agentMcpSetupDescription') }}</p>

                <dl class="settings-agent-details settings-agent-details--guide">
                    <div>
                        <dt>{{ t('settings.agentMcpServerName') }}</dt>
                        <dd>{{ mcpServerName }}</dd>
                    </div>
                    <div>
                        <dt>{{ t('settings.agentMcpUrl') }}</dt>
                        <dd>{{ mcpServerUrl }}</dd>
                    </div>
                </dl>

                <section class="settings-agent-guide-section">
                    <h3>{{ t('settings.agentMcpSetupCodexTitle') }}</h3>
                    <ol>
                        <li>{{ t('settings.agentMcpSetupCodexAccess') }}</li>
                        <li>{{ t('settings.agentMcpSetupCodexEnable') }}</li>
                        <li>{{ t('settings.agentMcpSetupCodexVerify') }}</li>
                    </ol>
                    <div class="settings-agent-code-block">
                        <pre class="app-scrollbar"><code>{{ codexCommand }}</code></pre>
                        <AppButton
                            :label="copyButtonLabel('codex')"
                            :icon="copyButtonIcon('codex')"
                            class="settings-agent-copy-button"
                            color="neutral"
                            variant="outline"
                            size="sm"
                            @click="copySetupSnippet('codex', codexCommand)"
                        />
                    </div>
                </section>

                <section class="settings-agent-guide-section">
                    <h3>{{ t('settings.agentMcpSetupClaudeTitle') }}</h3>
                    <p class="settings-field-hint">{{ t('settings.agentMcpSetupClaudeDescription') }}</p>
                    <div class="settings-agent-code-block">
                        <pre class="app-scrollbar"><code>{{ claudeCommand }}</code></pre>
                        <AppButton
                            :label="copyButtonLabel('claude')"
                            :icon="copyButtonIcon('claude')"
                            class="settings-agent-copy-button"
                            color="neutral"
                            variant="outline"
                            size="sm"
                            @click="copySetupSnippet('claude', claudeCommand)"
                        />
                    </div>
                </section>

                <section class="settings-agent-guide-section">
                    <h3>{{ t('settings.agentMcpSetupCursorTitle') }}</h3>
                    <p class="settings-field-hint">{{ t('settings.agentMcpSetupCursorDescription') }}</p>
                    <div class="settings-agent-code-block">
                        <pre class="app-scrollbar"><code>{{ cursorConfig }}</code></pre>
                        <AppButton
                            :label="copyButtonLabel('cursor')"
                            :icon="copyButtonIcon('cursor')"
                            class="settings-agent-copy-button"
                            color="neutral"
                            variant="outline"
                            size="sm"
                            @click="copySetupSnippet('cursor', cursorConfig)"
                        />
                    </div>
                </section>

                <p class="settings-field-hint">{{ t('settings.agentMcpSetupAvailability') }}</p>
            </div>
        </template>

        <template #footer="{ close }">
            <AppButton
                :label="t('settings.close')"
                color="neutral"
                variant="outline"
                @click="close"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { useClipboard, useIntervalFn, useTimeoutFn } from '@vueuse/core';
import type { IAgentMcpIntegrationStatus } from '@contracts/agent';
import { getSettingsAssistantStatusModel, runSettingsAssistantAction } from '@app/modules/workspace-shell/public/settingsAssistant';
import {
    ASSISTANT_DRIVER_LABELS,
    isDefaultAssistantInstanceId,
    resolveAssistantInstanceDisplayName,
    type IAssistantInstanceConfig,
    type IAssistantInstanceStatus,
    type IAssistantInstancesResult,
    type IAssistantState,
} from '@contracts/assistant';
import { instanceInitials } from '@app/modules/agent-panel/public/providerPresentation';
import { AssistantProviderIcon } from '@app/modules/agent-panel/public/component-exports/assistantProviderIcon';
import { getAgentCapability } from '@app/utils/getAgentCapability';
import { useTypedI18n } from '@app/composables/useTypedI18n';
import { BrowserLogger } from '@app/utils/browserLogger';
import SettingsAgentAddProviderModal from '@app/components/settings/SettingsAgentAddProviderModal.vue';
import SettingsAgentInstanceCard, {
    type IEditableAssistantEnvironmentEntry,
    type IEditableAssistantInstanceConfig,
    type ISettingsAgentInstanceCardModel,
} from '@app/components/settings/SettingsAgentInstanceCard.vue';

const ENV_NAME_PATTERN = /^[A-Za-z_][A-Za-z0-9_]*$/u;

const { assistantPanelEnabled, status, isBusy } = defineProps<{
    assistantPanelEnabled: boolean;
    status: IAgentMcpIntegrationStatus | null;
    isBusy: boolean;
}>();

const emit = defineEmits<{
    'update:assistantPanelEnabled': [enabled: boolean];
    setEnabled: [enabled: boolean];
    refresh: [];
    openInstall: [];
}>();

const { t } = useTypedI18n();
const { copy: copyClipboardText } = useClipboard();
const setupGuideOpen = ref(false);
const addModalOpen = ref(false);
const confirmAction = shallowRef<{ kind: 'reset' | 'delete'; instanceId: string; displayName: string } | null>(null);
const instances = shallowRef<IEditableAssistantInstanceConfig[]>([]);
const environmentDrafts = ref(new Map<string, IEditableAssistantEnvironmentEntry[]>());
const selectedInstanceId = ref<string | null>(null);
const railRef = useTemplateRef<HTMLElement>('railRef');
const detailPaneRef = useTemplateRef<HTMLElement>('detailPaneRef');
const liveState = ref<IAssistantState | null>(null);
const instanceError = ref('');
// An environment draft that cannot be saved is reported beside its own rows, for its provider only.
const environmentErrors = ref(new Map<string, string>());
const activeAction = ref<'refresh' | 'save' | null>(null);
const nowMs = ref(Date.now());
useIntervalFn(() => {
    nowMs.value = Date.now();
}, 30_000);

// Beside the sticky rail, a long form may have scrolled above it. Show the
// newly selected provider from its first field.
watch(selectedInstanceId, () => {
    const rail = railRef.value;
    const pane = detailPaneRef.value;
    if (rail && pane && pane.getBoundingClientRect().top < rail.getBoundingClientRect().top) {
        pane.scrollIntoView({ block: 'start' });
    }
});

let disposed = false;
let nextEnvironmentEntryUiId = 0;
function createEnvironmentEntryUiId() {
    nextEnvironmentEntryUiId += 1;
    return `env-${nextEnvironmentEntryUiId}`;
}

const liveInstancesById = computed(() => new Map((liveState.value?.instances ?? []).map((instance) => [instance.id, instance])));
const existingInstanceIds = computed(() => new Set(instances.value.map((instance) => instance.id)));

const latestCheckedAtMs = computed(() => {
    let latest: number | null = null;
    for (const live of liveState.value?.instances ?? []) {
        if (!live.checkedAt) {
            continue;
        }
        const timestamp = Date.parse(live.checkedAt);
        if (Number.isFinite(timestamp) && (latest === null || timestamp > latest)) {
            latest = timestamp;
        }
    }
    return latest;
});

const refreshHeaderLabel = computed(() => {
    if (activeAction.value === 'refresh') {
        return t('assistant.refreshingProviders');
    }
    if (latestCheckedAtMs.value === null) {
        return t('assistant.refreshProviders');
    }
    const deltaSeconds = Math.max(0, Math.floor((nowMs.value - latestCheckedAtMs.value) / 1000));
    if (deltaSeconds < 60) {
        return t('assistant.checkedJustNow');
    }
    const minutes = Math.floor(deltaSeconds / 60);
    if (minutes < 60) {
        return t('assistant.checkedMinutesAgo', { count: minutes });
    }
    return t('assistant.checkedHoursAgo', { count: Math.floor(minutes / 60) });
});

const instanceCards = computed<ISettingsAgentInstanceCardModel[]>(() =>
    instances.value.map((instance) => {
        const live = liveInstancesById.value.get(instance.id) ?? null;
        const effectiveStatus: IAssistantInstanceStatus | null = live
            ? {
                  ...live,
                  enabled: instance.enabled,
                  state: instance.enabled ? live.state : 'disabled',
              }
            : instance.enabled
              ? null
              : {
                    id: instance.id,
                    driver: instance.driver,
                    label: resolveAssistantInstanceDisplayName(instance),
                    enabled: false,
                    state: 'disabled',
                    auth: 'unknown',
                    binaryPath: null,
                    version: null,
                    homePath: null,
                    customEndpoint: false,
                    account: null,
                    models: [],
                    defaultModel: null,
                    checkedAt: null,
                };
        const statusModel = getSettingsAssistantStatusModel(effectiveStatus);
        const displayName = resolveAssistantInstanceDisplayName(instance);
        const authMethod = statusModel.authMethodKey ? t(statusModel.authMethodKey) : statusModel.authMethod;
        const statusHeadline =
            statusModel.label.key === 'assistant.statusAuthenticatedWith'
                ? authMethod
                    ? t('assistant.statusAuthenticatedWith', { method: authMethod })
                    : t('assistant.statusAuthenticated')
                : t(statusModel.label.key);
        const resolvedParts = [live?.binaryPath || instance.binaryPath, live?.homePath || instance.homePath].filter(Boolean);
        const effectiveInstance: IEditableAssistantInstanceConfig = {
            ...instance,
            environment: environmentDrafts.value.get(instance.id) ?? instance.environment,
        };
        return {
            instance: effectiveInstance,
            displayName,
            driverLabel: ASSISTANT_DRIVER_LABELS[instance.driver],
            badge: instance.accentColor ? instanceInitials(displayName) : '',
            isDefault: isDefaultAssistantInstanceId(instance.driver, instance.id),
            isDirty: instance.customized === true,
            statusTone: statusModel.tone,
            statusHeadline,
            statusMessage: statusModel.message,
            resolvedSummary: resolvedParts.join(' · '),
            versionLabel: statusModel.versionLabel,
            models: live?.models ?? [],
            launchArgsHint: instance.launchArgsSecret && instance.launchArgsConfigured ? t('assistant.secretConfigured') : '',
        };
    }),
);

const selectedCard = computed(
    () => instanceCards.value.find((card) => card.instance.id === selectedInstanceId.value) ?? instanceCards.value[0] ?? null,
);

const confirmDescription = computed(() => {
    if (!confirmAction.value) {
        return '';
    }
    return t(confirmAction.value.kind === 'reset' ? 'assistant.resetProviderConfirm' : 'assistant.deleteProviderConfirm', {
        name: confirmAction.value.displayName,
    });
});

function isWindowsRuntime() {
    return typeof navigator !== 'undefined' && /win/iu.test(navigator.platform || navigator.userAgent);
}

function normalizeEnvComparisonKey(name: string) {
    return isWindowsRuntime() ? name.toUpperCase() : name;
}

function mergeEnvironmentRows(
    previousRows: readonly IEditableAssistantEnvironmentEntry[] | undefined,
    incoming: IAssistantInstanceConfig['environment'],
): IEditableAssistantEnvironmentEntry[] {
    const previousByName = new Map<string, IEditableAssistantEnvironmentEntry[]>();
    for (const row of previousRows ?? []) {
        const trimmed = row.name.trim();
        if (!trimmed) {
            continue;
        }
        const bucket = previousByName.get(trimmed);
        if (bucket) {
            bucket.push(row);
        } else {
            previousByName.set(trimmed, [row]);
        }
    }
    return (incoming ?? []).map((entry) => {
        const existing = previousByName.get(entry.name)?.shift();
        return {
            ...entry,
            uiId: existing?.uiId ?? createEnvironmentEntryUiId(),
        };
    });
}

function applyInstances(result: IAssistantInstancesResult, preserveExistingError = false) {
    if (disposed) {
        return;
    }
    if (!preserveExistingError || result.error) {
        instanceError.value = result.error ?? '';
    }
    if (result.ok) {
        const previousById = new Map(instances.value.map((item) => [item.id, item]));
        instances.value = result.instances.map((instance) => ({
            ...instance,
            environment: mergeEnvironmentRows(
                environmentDrafts.value.get(instance.id) ?? previousById.get(instance.id)?.environment,
                instance.environment,
            ),
        }));
        const validIds = new Set(instances.value.map((item) => item.id));
        for (const id of environmentDrafts.value.keys()) {
            if (!validIds.has(id)) {
                discardEnvironmentDraft(id);
            }
        }
        if (!selectedInstanceId.value || !instances.value.some((item) => item.id === selectedInstanceId.value)) {
            selectedInstanceId.value = instances.value[0]?.id ?? null;
        }
    }
}

function stripTransientFields(instance: IAssistantInstanceConfig): IAssistantInstanceConfig {
    const { customized: _customized, environment, ...rest } = instance;
    return {
        ...rest,
        ...(environment?.length ? { environment } : {}),
    };
}

function buildExplicitPayloadFromConfigs(list: readonly IAssistantInstanceConfig[]): IAssistantInstanceConfig[] {
    return list.filter((item) => item.customized === true || !isDefaultAssistantInstanceId(item.driver, item.id)).map(stripTransientFields);
}

function mutateStoredInstances(
    mutator: (latest: readonly IAssistantInstanceConfig[]) => IAssistantInstanceConfig[],
    nextSelectedId?: string | null,
    onSuccess?: () => void,
) {
    void run('save', async () => {
        const latest = await getAgentCapability().getAssistantInstances();
        if (disposed) {
            return;
        }
        if (!latest.ok) {
            applyInstances(latest);
            return;
        }
        const payload = buildExplicitPayloadFromConfigs(mutator(latest.instances));
        const result = await getAgentCapability().saveAssistantInstances(payload);
        applyInstances(result);
        if (result.ok) {
            onSuccess?.();
        }
        if (result.ok && nextSelectedId) {
            selectedInstanceId.value = nextSelectedId;
        }
        const state = await getAgentCapability().getAssistantState();
        if (!disposed) {
            liveState.value = state;
        }
    });
}

function toggleInstanceEnabled(id: string, enabled: boolean) {
    const target = instances.value.find((item) => item.id === id);
    if (!target || target.enabled === enabled) {
        return;
    }
    mutateStoredInstances((latest) => latest.map((item) => (item.id === id ? { ...item, enabled, customized: true } : item)));
}

function commitInstancePatch(id: string, patch: Partial<IEditableAssistantInstanceConfig>) {
    if (!instances.value.some((item) => item.id === id)) {
        return;
    }
    const { environment: _ignoredEnvironment, ...safePatch } = patch;
    mutateStoredInstances((latest) => latest.map((item) => (item.id === id ? { ...item, ...safePatch, customized: true } : item)));
}

function ensureEnvironmentDraft(id: string): IEditableAssistantEnvironmentEntry[] {
    const existing = environmentDrafts.value.get(id);
    if (existing) {
        return existing;
    }
    const acknowledged = instances.value.find((item) => item.id === id)?.environment ?? [];
    const cloned = acknowledged.map((entry) => ({ ...entry }));
    environmentDrafts.value.set(id, cloned);
    return cloned;
}

function addEnvironmentEntry(id: string) {
    ensureEnvironmentDraft(id).push({
        uiId: createEnvironmentEntryUiId(),
        name: '',
        value: '',
        secret: false,
        isNew: true,
    });
}

function updateEnvironmentEntry(
    id: string,
    uiId: string,
    patch: Partial<Omit<IEditableAssistantEnvironmentEntry, 'uiId'>>,
    commit: boolean,
) {
    const draft = ensureEnvironmentDraft(id);
    const entry = draft.find((item) => item.uiId === uiId);
    if (!entry) {
        return;
    }
    Object.assign(entry, patch);
    if (commit) {
        commitEnvironmentEntries(id);
    }
}

function handleSelectedEnvironmentUpdate(uiId: string, patch: Partial<Omit<IEditableAssistantEnvironmentEntry, 'uiId'>>, commit: boolean) {
    if (selectedCard.value) {
        updateEnvironmentEntry(selectedCard.value.instance.id, uiId, patch, commit);
    }
}

function areEnvironmentListsEqual(
    acknowledged: readonly IEditableAssistantEnvironmentEntry[],
    candidate: NonNullable<IAssistantInstanceConfig['environment']>,
) {
    if (acknowledged.length !== candidate.length) {
        return false;
    }
    return acknowledged.every((entry, index) => {
        const next = candidate[index];
        return (
            next !== undefined &&
            entry.name === next.name &&
            entry.value === next.value &&
            entry.secret === next.secret &&
            entry.configured === next.configured
        );
    });
}

function validateEnvironmentEntries(
    draft: readonly IEditableAssistantEnvironmentEntry[],
): { ok: true; entries: NonNullable<IAssistantInstanceConfig['environment']> } | { ok: false; message: string } {
    const seen = new Set<string>();
    const entries: NonNullable<IAssistantInstanceConfig['environment']> = [];
    for (const entry of draft) {
        const trimmedName = entry.name.trim();
        if (!trimmedName) {
            if (entry.isNew && !entry.value) {
                continue;
            }
            return { ok: false, message: t('assistant.invalidEnvironmentName', { name: entry.name }) };
        }
        if (!ENV_NAME_PATTERN.test(trimmedName)) {
            return { ok: false, message: t('assistant.invalidEnvironmentName', { name: trimmedName }) };
        }
        const key = normalizeEnvComparisonKey(trimmedName);
        if (seen.has(key)) {
            return { ok: false, message: t('assistant.duplicateEnvironmentName', { name: trimmedName }) };
        }
        seen.add(key);
        entries.push({
            name: trimmedName,
            value: entry.value,
            secret: entry.secret,
            ...(entry.configured !== undefined ? { configured: entry.configured } : {}),
        });
    }
    return { ok: true, entries };
}

function commitEnvironmentEntries(id: string) {
    const draft = environmentDrafts.value.get(id);
    if (!draft) {
        return;
    }
    const validation = validateEnvironmentEntries(draft);
    if (!validation.ok) {
        environmentErrors.value.set(id, validation.message);
        return;
    }
    const nextEnvironment = validation.entries;
    const acknowledged = instances.value.find((item) => item.id === id)?.environment ?? [];
    environmentErrors.value.delete(id);
    if (areEnvironmentListsEqual(acknowledged, nextEnvironment)) {
        return;
    }
    mutateStoredInstances(
        (latest) =>
            latest.map((item) =>
                item.id === id
                    ? {
                          ...item,
                          customized: true,
                          ...(nextEnvironment.length ? { environment: nextEnvironment } : { environment: undefined }),
                      }
                    : item,
            ),
        undefined,
        () => {
            environmentDrafts.value.delete(id);
        },
    );
}

function discardEnvironmentDraft(id: string) {
    environmentDrafts.value.delete(id);
    environmentErrors.value.delete(id);
}

function removeEnvironmentEntry(id: string, uiId: string) {
    const draft = ensureEnvironmentDraft(id);
    const index = draft.findIndex((item) => item.uiId === uiId);
    if (index < 0) {
        return;
    }
    const [removed] = draft.splice(index, 1);
    if (removed?.isNew && !removed.name.trim()) {
        const acknowledged = instances.value.find((item) => item.id === id)?.environment ?? [];
        if (draft.length === acknowledged.length && draft.every((entry, idx) => entry.uiId === acknowledged[idx]?.uiId)) {
            discardEnvironmentDraft(id);
            return;
        }
        if (environmentErrors.value.has(id)) {
            const validation = validateEnvironmentEntries(draft);
            if (validation.ok) {
                environmentErrors.value.delete(id);
            } else {
                environmentErrors.value.set(id, validation.message);
            }
        }
        return;
    }
    commitEnvironmentEntries(id);
}

function createInstance(next: IAssistantInstanceConfig) {
    mutateStoredInstances((latest) => [...latest, { ...next, customized: true }], next.id);
}

function requestConfirm(kind: 'reset' | 'delete', card: ISettingsAgentInstanceCardModel) {
    confirmAction.value = {
        kind,
        instanceId: card.instance.id,
        displayName: card.displayName,
    };
}

function executeConfirmedAction() {
    const pending = confirmAction.value;
    if (!pending) {
        return;
    }
    confirmAction.value = null;
    mutateStoredInstances(
        (latest) => latest.filter((item) => item.id !== pending.instanceId),
        pending.kind === 'reset' ? pending.instanceId : undefined,
        () => {
            discardEnvironmentDraft(pending.instanceId);
        },
    );
}

function run(action: NonNullable<typeof activeAction.value>, callback: () => Promise<void>) {
    return runSettingsAssistantAction({
        action,
        activeAction,
        error: instanceError,
        run: callback,
        isActive: () => !disposed,
    });
}

async function loadInstances() {
    await run('refresh', async () => {
        // The configuration and the live status load independently: a failed
        // status read must not leave the editor without the saved instances.
        const [config, state] = await Promise.allSettled([
            getAgentCapability().getAssistantInstances(),
            getAgentCapability().getAssistantState(),
        ]);
        if (disposed) {
            return;
        }
        if (config.status === 'fulfilled') {
            applyInstances(config.value);
        }
        if (state.status === 'fulfilled') {
            liveState.value = state.value;
            if (pendingInstances) {
                liveState.value.instances = pendingInstances;
            }
        }
        pendingInstances = null;
        if (config.status === 'rejected') {
            throw config.reason;
        }
        if (state.status === 'rejected') {
            throw state.reason;
        }
    });
}

function refreshAllProviders() {
    void run('refresh', async () => {
        const state = await getAgentCapability().getAssistantState({ probe: true });
        if (!disposed) {
            liveState.value = state;
        }
    });
}

function refreshInstance(instanceId: string) {
    void run('refresh', async () => {
        const state = await getAgentCapability().getAssistantState({
            selection: {
                instanceId,
                model: liveInstancesById.value.get(instanceId)?.defaultModel ?? '',
                effort: 'medium',
                speedMode: 'standard',
            },
            probe: true,
        });
        if (!disposed) {
            liveState.value = state;
        }
    });
}

let unsubscribe: (() => void) | undefined;
let pendingInstances: IAssistantInstanceStatus[] | null = null;
onMounted(() => {
    unsubscribe = getAgentCapability().onAssistantEvent((event) => {
        if (disposed) {
            return;
        }
        // Status that arrives before the first snapshot is newer than it.
        if (!liveState.value) {
            if (event.type === 'instances') {
                pendingInstances = event.instances;
            }
            return;
        }
        if (event.type === 'instances') {
            liveState.value.instances = event.instances;
            const currentSig = instances.value
                .map(
                    (item) =>
                        `${item.id}|${item.enabled}|${resolveAssistantInstanceDisplayName(item)}|${item.accentColor ?? ''}|${(item.hiddenModels ?? []).join(',')}`,
                )
                .join(';');
            const incomingSig = event.instances
                .map((item) => `${item.id}|${item.enabled}|${item.label}|${item.accentColor ?? ''}|${(item.hiddenModels ?? []).join(',')}`)
                .join(';');
            if (!activeAction.value && currentSig !== incomingSig) {
                void getAgentCapability()
                    .getAssistantInstances()
                    .then((result) => {
                        applyInstances(result, true);
                    })
                    .catch(() => undefined);
            }
        }
    });
    void loadInstances();
});
onBeforeUnmount(() => {
    disposed = true;
    unsubscribe?.();
});

type TSetupSnippetId = 'codex' | 'claude' | 'cursor';
const copiedSetupSnippet = ref<TSetupSnippetId | null>(null);
const { start: startCopiedSnippetReset, stop: stopCopiedSnippetReset } = useTimeoutFn(
    () => {
        copiedSetupSnippet.value = null;
    },
    1800,
    { immediate: false },
);

const needsRepair = computed(
    () => status?.enabled === true && (!status.serverRunning || !status.codexConfigured || status.codexRegistrationState !== 'configured'),
);

const primaryActionEnabled = computed(() => {
    if (needsRepair.value) {
        return true;
    }
    return status?.enabled !== true;
});

const primaryActionLabel = computed(() => {
    if (needsRepair.value) {
        return t('settings.agentMcpRepair');
    }
    return status?.enabled ? t('settings.agentMcpDisable') : t('settings.agentMcpEnable');
});

const primaryActionIcon = computed(() => {
    if (needsRepair.value) {
        return 'i-ph-arrows-clockwise';
    }
    return status?.enabled ? 'i-ph-warning-circle' : 'i-ph-check-circle';
});

const showInstallCodex = computed(() => status !== null && !status.codexInstalled);
const mcpServerName = computed(() => status?.serverName ?? t('settings.agentMcpUnavailable'));
const mcpServerUrl = computed(() => (status?.serverUrl.length ? status.serverUrl : t('settings.agentMcpUnavailable')));
const codexCommand = computed(() => status?.setupSnippets?.codex ?? `codex mcp add ${mcpServerName.value} --url ${mcpServerUrl.value}`);
const claudeCommand = computed(
    () => status?.setupSnippets?.claude ?? `claude mcp add --transport http --scope user ${mcpServerName.value} ${mcpServerUrl.value}`,
);
const cursorConfig = computed(
    () => status?.setupSnippets?.cursor ?? JSON.stringify({ mcpServers: { [mcpServerName.value]: { url: mcpServerUrl.value } } }, null, 2),
);

const statusKind = computed(() => {
    const currentStatus = status;
    if (!currentStatus) {
        return 'starting';
    }
    if (currentStatus.error) {
        return 'error';
    }
    if (!currentStatus.enabled) {
        return 'disabled';
    }
    if (!currentStatus.codexInstalled) {
        return 'unknown';
    }
    if (currentStatus.serverRunning && currentStatus.codexConfigured && currentStatus.codexRegistrationState === 'configured') {
        return 'configured';
    }
    return currentStatus.codexRegistrationState;
});

const statusLabel = computed(() => {
    switch (statusKind.value) {
        case 'configured':
            return t('settings.agentMcpStatusReady');
        case 'disabled':
            return t('settings.agentMcpStatusDisabled');
        case 'missing':
            return t('settings.agentMcpStatusMissing');
        case 'mismatched':
            return t('settings.agentMcpStatusMismatched');
        case 'error':
            return t('settings.agentMcpStatusError');
        case 'starting':
            return t('settings.agentMcpStatusStarting');
        case 'unknown':
            return t('settings.agentMcpStatusCodexMissing');
    }
});

const statusHint = computed(() => {
    const currentStatus = status;
    if (!currentStatus) {
        return t('settings.agentMcpDescription');
    }
    if (currentStatus.error) {
        return currentStatus.error;
    }
    if (!currentStatus.enabled) {
        return t('settings.agentMcpDescription');
    }
    if (!currentStatus.codexInstalled) {
        return t('settings.agentMcpInstallHint');
    }
    if (!currentStatus.serverRunning) {
        return t('settings.agentMcpStatusServerStopped');
    }
    if (!currentStatus.codexConfigured) {
        return t('settings.agentMcpStatusMismatchedHint');
    }
    return t('settings.agentMcpStatusReadyHint');
});

const statusIcon = computed(() => {
    switch (statusKind.value) {
        case 'configured':
            return 'i-ph-check-circle';
        case 'starting':
            return 'i-ph-arrows-clockwise';
        case 'disabled':
            return 'i-ph-chat-circle-dots';
        case 'missing':
        case 'mismatched':
        case 'error':
        case 'unknown':
            return 'i-ph-warning-circle';
    }
});

const statusClass = computed(() => ({
    'is-ready': statusKind.value === 'configured',
    'is-warning': statusKind.value !== 'configured' && statusKind.value !== 'disabled' && statusKind.value !== 'starting',
}));

const codexLocationLabel = computed(() => {
    if (!status?.codexInstalled) {
        return t('settings.agentMcpCodexMissing');
    }
    return status.codexPath ?? t('settings.agentMcpUnavailable');
});

function copyButtonLabel(snippet: TSetupSnippetId) {
    return copiedSetupSnippet.value === snippet ? t('toolbar.captureCopied') : t('menu.copy');
}

function copyButtonIcon(snippet: TSetupSnippetId) {
    return copiedSetupSnippet.value === snippet ? 'i-ph-check' : 'i-ph-copy';
}

async function copySetupSnippet(snippet: TSetupSnippetId, value: string) {
    try {
        await copyClipboardText(value);
        stopCopiedSnippetReset();
        copiedSetupSnippet.value = snippet;
        startCopiedSnippetReset();
    } catch (error) {
        BrowserLogger.warn('settings', 'Failed to copy external MCP setup snippet', error);
    }
}
</script>

<style scoped>
.settings-agent-mcp-section {
    min-inline-size: 0;
    margin-block-start: var(--app-space-sm);
    padding-block-start: var(--app-space-12xl);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.providers-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-6xl);
    padding-block-start: var(--app-space-3xl);
}

.providers-header-left {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.providers-title {
    margin: 0;
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
}

.providers-split-host {
    container-name: providers-split;
    container-type: inline-size;
    min-inline-size: 0;
}

.providers-split {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    border-block: var(--app-hairline-height) solid var(--app-border);
    background: transparent;
}

.providers-rail {
    display: flex;
    flex-direction: column;
    border-block-end: var(--app-hairline-height) solid var(--app-border);
    background: transparent;
    min-inline-size: 0;
}

.provider-rail-row {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    min-block-size: var(--app-assistant-provider-rail-row-min-height);
    padding-inline-end: var(--app-space-9xl);
    border-block-end: var(--app-hairline-height) solid color-mix(in oklab, var(--app-border) 55%, transparent);
    transition: background-color var(--app-transition-fast);
}

.provider-rail-row:hover {
    background: var(--app-nav-bg-hover);
}

.provider-rail-row.is-selected {
    background: var(--app-nav-bg-active);
}

.provider-rail-row.is-disabled .provider-rail-main {
    opacity: var(--app-opacity-muted);
}

.provider-rail-row.is-disabled:hover .provider-rail-main {
    opacity: 1;
}

.provider-rail-main {
    position: relative;
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    align-content: center;
    align-items: start;
    align-self: stretch;
    gap: var(--app-space-6xl);
    flex: 1 1 auto;
    min-inline-size: 0;
    padding-block: var(--app-space-6xl);
    padding-inline: var(--app-space-9xl) var(--app-space-sm);
}

.provider-rail-select {
    position: absolute;
    inset: 0;
    cursor: pointer;
    border: 0;
    background: transparent;
}

.provider-rail-select:focus-visible {
    outline: 2px solid var(--app-primary);
    outline-offset: -2px;
    border-radius: var(--app-radius-md);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.provider-rail-icon {
    margin-block-start: var(--app-space-3xs);
    font-size: var(--app-text-size-title-sm);
    pointer-events: none;
}

.provider-rail-copy {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xs);
    min-inline-size: 0;
    pointer-events: none;
}

.provider-rail-heading {
    display: flex;
    align-items: baseline;
    gap: var(--app-space-3xl);
    min-inline-size: 0;
}

.provider-rail-name {
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.provider-rail-version {
    flex-shrink: 0;
    color: var(--app-text-dimmed);
    font-family: var(--app-font-mono);
    font-size: var(--app-text-size-caption);
}

.provider-rail-status {
    display: flex;
    align-items: baseline;
    gap: var(--app-space-sm);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-text);
}

.rail-status-dot {
    width: var(--app-space-lg);
    height: var(--app-space-lg);
    border-radius: var(--app-radius-full);
    flex-shrink: 0;
    background: var(--app-text-dimmed);
}

.rail-status-dot.is-ready {
    background: var(--app-success);
}

.rail-status-dot.is-warning {
    background: var(--app-warning);
}

.rail-status-dot.is-error {
    background: var(--app-error);
}

.rail-status-dot.is-disabled,
.rail-status-dot.is-checking {
    background: var(--app-text-dimmed);
}

.rail-status-text {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    overflow-wrap: anywhere;
}

.providers-add-row {
    display: flex;
    align-items: center;
    gap: var(--app-space-6xl);
    inline-size: 100%;
    padding: var(--app-space-9xl);
    border: 0;
    background: transparent;
    color: var(--app-text-muted);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    text-align: start;
    transition:
        background-color var(--app-transition-fast),
        color var(--app-transition-fast);
}

.providers-add-row:hover {
    background: var(--app-nav-bg-hover);
    color: var(--app-text);
}

.providers-add-row:focus-visible {
    outline: 2px solid var(--app-primary);
    outline-offset: -2px;
    border-radius: var(--app-radius-md);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.providers-add-row:disabled {
    cursor: not-allowed;
    opacity: var(--app-opacity-disabled);
}

.providers-detail-pane {
    container-type: inline-size;
    min-inline-size: 0;
}

.confirm-copy {
    margin: 0;
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    line-height: var(--app-line-height-body);
}

.instance-error {
    margin: 0;
    color: var(--app-error);
    font-size: var(--app-text-size-body-sm);
}

.settings-agent-card {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--app-space-9xl);
    max-inline-size: var(--app-content-width-lg);
}

.settings-agent-card-row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--app-space-9xl);
    inline-size: 100%;
}

.settings-agent-main {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
    flex: 1 1 16rem;
    min-inline-size: 0;
}

.settings-agent-heading {
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
}

.settings-agent-status {
    display: flex;
    align-items: center;
    gap: var(--app-space-xl);
    min-inline-size: 0;
    color: var(--app-text);
}

.settings-agent-status-icon {
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    flex-shrink: 0;
    color: var(--app-text-dimmed);
}

.settings-agent-status-icon.is-ready {
    color: var(--app-success);
}

.settings-agent-status-icon.is-warning {
    color: var(--app-warning);
}

.settings-agent-status-label {
    min-inline-size: 0;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
    overflow-wrap: anywhere;
}

.settings-agent-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--app-space-md);
    flex: 0 1 auto;
    min-inline-size: 0;
    max-inline-size: 100%;
}

.settings-agent-details {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-md);
    max-inline-size: var(--app-content-width-lg);
    margin: 0;
    padding-block-start: var(--app-space-6xl);
    border-block-start: var(--app-hairline-height) solid color-mix(in oklab, var(--app-border) 55%, transparent);
}

.settings-agent-details div {
    display: grid;
    grid-template-columns: minmax(0, 34%) minmax(0, 1fr);
    gap: var(--app-space-3xs) var(--app-space-9xl);
    min-inline-size: 0;
}

.settings-agent-details dt {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
}

.settings-agent-details dd {
    margin: 0;
    min-inline-size: 0;
    color: var(--app-text);
    font-size: var(--app-text-size-kicker);
    overflow-wrap: anywhere;
}

.settings-agent-details--guide {
    max-inline-size: none;
    padding-block: var(--app-space-6xl);
    border-block: var(--app-hairline-height) solid var(--app-border);
}

.settings-agent-install {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-9xl);
    max-inline-size: var(--app-content-width-lg);
    padding-block-start: var(--app-space-6xl);
    border-block-start: var(--app-hairline-height) solid color-mix(in oklab, var(--app-border) 55%, transparent);
}

.settings-agent-guide {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-10xl);
}

.settings-agent-guide-section {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.settings-agent-guide-section h3 {
    margin: 0;
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-text);
}

.settings-agent-guide-section ol {
    margin: 0;
    padding-inline-start: var(--app-space-14xl);
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body-sm);
}

.settings-agent-code-block {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
}

.settings-agent-code-block pre {
    margin: 0;
    padding: var(--app-space-6xl);
    border: var(--app-hairline-height) solid var(--app-border);
    border-radius: var(--app-radius-md);
    background: var(--app-bg-muted);
    color: var(--app-text);
    font-family: var(--app-font-mono);
    font-size: var(--app-text-size-kicker);
    overflow-x: auto;
}

.settings-agent-copy-button {
    align-self: flex-end;
}

/* Both columns grow with their content and scroll with Settings itself. The
   rail sticks beside a long provider form, so switching never needs a scroll
   box of its own inside the page. */
@container providers-split (min-width: 48rem) {
    .providers-split {
        grid-template-columns: var(--app-assistant-provider-rail-width) minmax(0, 1fr);
    }

    .providers-rail {
        position: sticky;
        inset-block-start: 0;
        align-self: start;
        border-block-end: 0;
    }

    .providers-detail-pane {
        border-inline-start: var(--app-hairline-height) solid var(--app-border);
    }
}

@container (max-width: 42rem) {
    .settings-agent-card,
    .settings-agent-install {
        flex-direction: column;
        align-items: stretch;
    }

    .settings-agent-card-row,
    .settings-agent-install {
        align-items: flex-start;
    }

    .settings-agent-main {
        flex: 0 1 auto;
        inline-size: 100%;
    }

    .settings-agent-actions,
    .settings-agent-install {
        inline-size: 100%;
        justify-content: flex-start;
    }
}

@container (max-width: 36rem) {
    .settings-agent-details div {
        grid-template-columns: minmax(0, 1fr);
    }
}
</style>
