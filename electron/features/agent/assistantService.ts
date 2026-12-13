import { randomUUID } from 'node:crypto';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import electron from 'electron';
import {
    ASSISTANT_MAX_IMAGE_ATTACHMENTS,
    ASSISTANT_MAX_IMAGE_BYTES,
    type IAgentAssistantChatScope,
    type IAgentAssistantImageAttachment,
    type IAgentAssistantModelOption,
    type IAgentCommandSuccessor,
} from '@contracts/agent';
import { AGENT_PLATFORM_FEATURE, type IAgentEventMap } from '@contracts/agentPlatformFeature';
import {
    ASSISTANT_DRIVER_LABELS,
    assistantSessionKey,
    type IAssistantChat,
    type IAssistantChatRequest,
    type IAssistantDisposeTabRequest,
    type IAssistantDisposeTabResult,
    type IAssistantEvent,
    type IAssistantInstanceConfig,
    type IAssistantInstanceStatus,
    type IAssistantItem,
    type IAssistantOperationResult,
    type IAssistantSelection,
    type IAssistantSendRequest,
    type IAssistantState,
    type IAssistantStateRequest,
    type IAssistantTurn,
    type TAssistantDriver,
    type TAssistantItemStatus,
} from '@contracts/assistant';
import { ASSISTANT_DEFAULT_EFFORT } from '@contracts/agentModels';
import { isRecord } from '@contracts/runtimeGuards';
import { createIsoTimestamp } from '@contracts/timestamps';
import { parseTabId, type TTabId } from '@contracts/windowTabs';
import {
    AssistantChatPersistence,
    type IPersistedAssistantChatSession,
    type IPersistedAssistantMessage,
} from '@electron/features/agent/assistantChatPersistence';
import { createAssistantErrorEnvelope, sanitizeAssistantProviderText } from '@electron/features/agent/assistantErrorEnvelope';
import {
    assistantInstanceLabel,
    getAssistantInstanceConfigs,
    getAssistantInstanceFingerprints,
    onAssistantInstancesChanged,
    resolveAssistantLaunchContext,
    type IAssistantBinaryResolvers,
} from '@electron/features/agent/assistantInstances';
import {
    allocateAssistantTurnGeneration,
    clearAssistantMcpSessionScope,
    issueAssistantMcpToken,
    revokeAssistantMcpToken,
    setActiveAssistantMcpSessionScope,
    setAssistantTurnSuccessorListener,
} from '@electron/features/agent/assistantMcpSessionScope';
import { normalizeOutgoingMessageRequest } from '@electron/features/agent/assistantOutgoingMessage';
import { resolveAssistantPresetInstructions } from '@electron/features/agent/assistantPresetWorkflows';
import type { IAssistantSessionScopeBinding } from '@electron/features/agent/assistantMcpSessionScope';
import { waitForBoundedOperation } from '@node-runtime/waitForBoundedOperation';
import { isCodexAppServerRequestTimeoutError } from '@electron/features/agent/codexAppServerClient';
import { ASSISTANT_MCP_SERVER_NAME, ASSISTANT_MODEL_CONFIG_DIR } from '@electron/features/agent/codexAssistantConfig';
import { resolveCodexCliPath } from '@electron/features/agent/codexCli';
import { identifyAssistantExecutable, resolveInstalledAssistantExecutable } from '@electron/features/agent/assistantLocalSetups';
import { CodexInstanceRuntime, type ICodexThreadListener } from '@electron/features/agent/codexInstanceRuntime';
import {
    getClaudeAgentSdkInfo,
    isClaudeAuthErrorMessage,
    isCustomClaudeApiEndpoint,
    resolveClaudeProbeAuth,
} from '@electron/features/agent/claudeProviderMetadata';
import type { ClaudeAgentAssistantSession } from '@electron/features/agent/claudeAgentSdkAssistant';
import type { IPiChatCallbacks, PiAssistantSession } from '@electron/features/agent/piInstanceRuntime';
import { abortActiveEmbeddedMcpRequests, shutdownEmbeddedMcpServer, startEmbeddedMcpServer } from '@electron/features/agent/mcpServer';
import { loadSettings } from '@electron/settings';
import { te } from '@electron/te';
import { createKeyedSerialQueue } from '@electron/utils/createKeyedSerialQueue';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { sendPlatformEvent } from '@electron/utils/sendPlatformEvent';
import { getAllRegisteredAppWindows, getWindowByIdFromRegistry } from '@electron/window/registry';

const logger = createLogger('agent-assistant-service');
const MAX_CACHED_SESSIONS = 64;
const TOOL_DETAIL_MAX_LENGTH = 4_000;
const ASSISTANT_MODEL_PROBE_DEADLINE_MS = 15_000;
const TERMINAL_PHASES = new Set<IAssistantTurn['phase']>(['done', 'failed', 'cancelled']);

export interface IAgentAssistantWindowContext {
    windowId: number | null;
}

export type IAgentAssistantSendOptions = IAgentAssistantWindowContext;

interface IInstanceEntry {
    config: IAssistantInstanceConfig;
    status: IAssistantInstanceStatus;
    reportedModels: IAgentAssistantModelOption[];
    codex: CodexInstanceRuntime | null;
    /** The stored runtime configuration this entry was built from, secrets included as ciphertext. */
    fingerprint: string;
}

interface IChatSession {
    key: string;
    baseKey: string;
    persisted: boolean;
    ownerKey: string | null;
    ownerWindowId: number | null;
    ownerTabId: TTabId | null;
    documentInstanceId: string | null;
    instanceId: string;
    driver: IAssistantInstanceConfig['driver'];
    scope: IAgentAssistantChatScope;
    model: string;
    effort: string;
    speedMode: IAssistantSelection['speedMode'];
    providerThreadId: string | null;
    items: IAssistantItem[];
    lastAccessedAtMs: number;
    turn: IAssistantTurn | null;
    providerTurnId: string | null;
    binding: IAssistantSessionScopeBinding | null;
    mcpToken: string | null;
    codex: CodexInstanceRuntime | null;
    claude: ClaudeAgentAssistantSession | null;
    pi: PiAssistantSession | null;
    retiring: Promise<void> | null;
    pendingError: unknown;
    /** Resolved when the current turn ends; a steer waits on it. */
    settleWaiters: Array<() => void>;
}

const instances = new Map<string, IInstanceEntry>();
const activeProbes = new Map<IInstanceEntry, { controller: AbortController; done: Promise<void> }>();
const sessions = new Map<string, IChatSession>();
const sessionKeyByOwner = new Map<string, string>();
const ownerByBaseKey = new Map<string, string>();
const observedWindowIds = new Set<number>();
const runTabAdmission = createKeyedSerialQueue();
const runBaseKeyClaim = createKeyedSerialQueue();
const persistence = new AssistantChatPersistence({
    onError: (message, error) =>
        logger.warn('Assistant chat persistence event', { message, error: sanitizeAssistantProviderText(getErrorMessage(error)) }),
});
let sessionsReady: Promise<void> | null = null;

const binaryResolvers: IAssistantBinaryResolvers = {
    codex: (env) => resolveCodexCliPath(env),
    claude: async (env) => (await getClaudeAgentSdkInfo({ env })).executablePath,
    pi: (env) => resolveInstalledAssistantExecutable('pi', env),
};

function nowIso() {
    return createIsoTimestamp();
}

function publishToWindows(windows: readonly Electron.BrowserWindow[], event: IAssistantEvent) {
    for (const window of windows) {
        sendPlatformEvent<IAgentEventMap, typeof AGENT_PLATFORM_FEATURE.eventChannels.onAssistantEvent>(
            window,
            AGENT_PLATFORM_FEATURE.eventChannels.onAssistantEvent,
            event,
            (error) => logger.warn('Failed to send assistant event', { error: sanitizeAssistantProviderText(getErrorMessage(error)) }),
        );
    }
}

function publish(event: IAssistantEvent) {
    publishToWindows(getAllRegisteredAppWindows(), event);
}

function publishSessionEvent(session: IChatSession, event: Exclude<IAssistantEvent, { type: 'instances' }>) {
    const tagged = session.ownerTabId ? { ...event, tabId: session.ownerTabId } : event;
    if (session.ownerWindowId !== null) {
        const target = getWindowByIdFromRegistry(session.ownerWindowId);
        if (target) {
            publishToWindows([target], tagged);
        }
        return;
    }
    publish(tagged);
}

function revokeSessionMcpToken(session: IChatSession) {
    if (session.mcpToken) {
        revokeAssistantMcpToken(session.mcpToken);
        session.mcpToken = null;
    }
}

async function embeddedMcpForSession(session: IChatSession) {
    const { descriptor } = await startEmbeddedMcpServer();
    session.mcpToken ??= issueAssistantMcpToken(session.key);
    return {
        url: descriptor.url,
        token: session.mcpToken,
    };
}

function isWindowGone(windowId: number | null) {
    if (windowId === null) {
        return false;
    }
    const target = getWindowByIdFromRegistry(windowId);
    return !target || (typeof target.isDestroyed === 'function' && target.isDestroyed());
}

function observeWindowClose(windowId: number | null) {
    if (windowId === null || observedWindowIds.has(windowId)) {
        return;
    }
    const target = getWindowByIdFromRegistry(windowId);
    if (!target || (typeof target.isDestroyed === 'function' && target.isDestroyed())) {
        return;
    }
    observedWindowIds.add(windowId);
    target.once('closed', () => {
        observedWindowIds.delete(windowId);
        void disposeWindowSessions(windowId);
    });
}

function ownerKeyOf(windowId: number | null, tabId: TTabId | null, instanceId: string) {
    return tabId === null ? null : `${windowId ?? -1}:${tabId}:${instanceId}`;
}

function tabAdmissionKey(tabId: TTabId | null, windowId: number | null, fallbackKey: string) {
    return tabId === null ? fallbackKey : `${windowId ?? -1}:${tabId}`;
}

function detachSessionOwnership(session: IChatSession, expectedOwnerKey?: string | null) {
    if (expectedOwnerKey !== undefined && session.ownerKey !== expectedOwnerKey) {
        return;
    }
    if (session.ownerKey !== null) {
        if (sessionKeyByOwner.get(session.ownerKey) === session.key) {
            sessionKeyByOwner.delete(session.ownerKey);
        }
        if (ownerByBaseKey.get(session.baseKey) === session.ownerKey) {
            ownerByBaseKey.delete(session.baseKey);
        }
    }
    session.ownerKey = null;
    session.ownerWindowId = null;
    session.ownerTabId = null;
}

async function retireSessionRuntimes(session: IChatSession, reason: string) {
    revokeSessionMcpToken(session);
    while (session.retiring || session.codex || session.claude || session.pi) {
        if (session.retiring) {
            await session.retiring;
            continue;
        }
        const codex = session.codex;
        const claude = session.claude;
        const pi = session.pi;
        session.codex = null;
        session.claude = null;
        session.pi = null;
        const retiring = Promise.all([codex?.shutdown().catch(() => undefined), claude?.retire(reason), pi?.retire(reason)]).then(
            () => undefined,
        );
        session.retiring = retiring;
        try {
            await retiring;
        } finally {
            if (session.retiring === retiring) {
                session.retiring = null;
            }
        }
    }
}

async function isAssistantEnabled() {
    return (await loadSettings()).assistantPanelEnabled === true;
}

function assistantDir(name: string) {
    return join(electron.app.getPath('userData'), ASSISTANT_MODEL_CONFIG_DIR, name);
}

async function assistantCwd() {
    const cwd = assistantDir('cwd');
    await mkdir(cwd, { recursive: true });
    return cwd;
}

async function embeddedMcp() {
    const { descriptor, token } = await startEmbeddedMcpServer();
    return {
        url: descriptor.url,
        token,
    };
}

// ---------------------------------------------------------------------------
// Instance status
// ---------------------------------------------------------------------------

function mergeInstanceModels(
    reported: readonly IAgentAssistantModelOption[],
    customModels: IAssistantInstanceConfig['customModels'],
): IAgentAssistantModelOption[] {
    if (!customModels?.length) {
        return [...reported];
    }
    const customBySlug = new Map(customModels.map((custom) => [custom.slug, custom]));
    const seen = new Set<string>();
    const merged: IAgentAssistantModelOption[] = reported.map((model) => {
        seen.add(model.id);
        const custom = customBySlug.get(model.id);
        if (!custom) {
            return model;
        }
        const customName = custom.name?.trim();
        return {
            ...model,
            ...(customName ? { label: customName, shortLabel: customName } : {}),
            isCustom: true,
        };
    });
    for (const custom of customModels) {
        if (seen.has(custom.slug)) {
            continue;
        }
        seen.add(custom.slug);
        merged.push({
            id: custom.slug,
            label: custom.name?.trim() || custom.slug,
            isCustom: true,
        });
    }
    return merged;
}

function visibleModelsOf(models: readonly IAgentAssistantModelOption[], hiddenModels?: readonly string[]) {
    if (!hiddenModels?.length) {
        return models;
    }
    const hidden = new Set(hiddenModels);
    return models.filter((model) => model.isCustom || !hidden.has(model.id));
}

function defaultModelOf(models: readonly IAgentAssistantModelOption[], declared: string | null, hiddenModels?: readonly string[]) {
    const visible = visibleModelsOf(models, hiddenModels);
    return declared && visible.some((model) => model.id === declared) ? declared : (visible[0]?.id ?? null);
}

function codexAuthLabel(account: IAssistantInstanceStatus['account']) {
    if (!account) {
        return undefined;
    }
    if (account.type === 'apiKey') {
        return 'OpenAI API Key';
    }
    if (account.type === 'chatgpt') {
        const plan = account.planType?.trim();
        return plan ? `ChatGPT ${plan.charAt(0).toUpperCase()}${plan.slice(1)}` : 'ChatGPT';
    }
    return account.email;
}

function formatCliCommand(fallback: TAssistantDriver, configuredBinary: string | null | undefined) {
    const trimmed = configuredBinary?.trim();
    if (!trimmed) {
        return fallback;
    }
    if (process.platform === 'win32') {
        return `& '${trimmed.replace(/'/gu, "''")}'`;
    }
    return `'${trimmed.replace(/'/gu, "'\\''")}'`;
}

function codexSignInMessage(homePath: string | null, configuredBinary?: string | null) {
    const command = formatCliCommand('codex', configuredBinary);
    return homePath
        ? te('dialogs.agentAssistant.codexSignInHome', {
              command,
              home: JSON.stringify(homePath),
          })
        : te('dialogs.agentAssistant.codexSignIn', { command });
}

function claudeSignInMessage(configDir: string | null | undefined, configuredBinary?: string | null) {
    const command = formatCliCommand('claude', configuredBinary);
    const trimmed = configDir?.trim();
    return trimmed
        ? te('dialogs.agentAssistant.claudeSignInHome', {
              command,
              home: JSON.stringify(trimmed),
          })
        : te('dialogs.agentAssistant.claudeSignIn', { command });
}

function piSignInMessage(agentDir: string | null | undefined, configuredBinary?: string | null) {
    const command = formatCliCommand('pi', configuredBinary);
    const trimmed = agentDir?.trim();
    return trimmed
        ? te('dialogs.agentAssistant.piSignInHome', {
              command,
              home: JSON.stringify(trimmed),
          })
        : te('dialogs.agentAssistant.piSignIn', { command });
}

function initialStatus(config: IAssistantInstanceConfig, previous?: IAssistantInstanceStatus): IAssistantInstanceStatus {
    const models = mergeInstanceModels([], config.customModels);
    return {
        id: config.id,
        driver: config.driver,
        label: assistantInstanceLabel(config),
        ...(config.accentColor ? { accentColor: config.accentColor } : {}),
        enabled: config.enabled,
        state: config.enabled ? (previous?.state ?? 'checking') : 'disabled',
        auth: previous?.auth ?? 'unknown',
        ...(previous?.authLabel ? { authLabel: previous.authLabel } : {}),
        ...(config.enabled && previous?.message ? { message: previous.message } : {}),
        binaryPath: previous?.binaryPath ?? null,
        version: previous?.version ?? null,
        homePath: previous?.homePath ?? null,
        customEndpoint: previous?.customEndpoint ?? false,
        account: previous?.account ?? null,
        models: previous?.models ?? models,
        ...(config.hiddenModels?.length ? { hiddenModels: [...config.hiddenModels] } : {}),
        defaultModel: previous?.defaultModel ?? defaultModelOf(models, null, config.hiddenModels),
        checkedAt: previous?.checkedAt ?? null,
    };
}

function publishInstances() {
    publish({
        type: 'instances',
        instances: instanceStatuses(),
    });
}

function instanceStatuses() {
    return [...instances.values()].map((entry) => ({ ...entry.status }));
}

function updateStatus(entry: IInstanceEntry, patch: Partial<IAssistantInstanceStatus>, options?: { trustedMessage?: boolean }) {
    const next = {
        ...entry.status,
        ...patch,
        ...(patch.message
            ? { message: options?.trustedMessage ? patch.message : createAssistantErrorEnvelope(patch.message).message }
            : {}),
    };
    if (patch.message === undefined && 'message' in patch) {
        delete next.message;
    }
    if (patch.authLabel === undefined && 'authLabel' in patch) {
        delete next.authLabel;
    }
    entry.status = next;
    publishInstances();
}

/**
 * Stops an instance whose configuration changed or went away. Its processes
 * stop first; only then do its turns end and release the document grant.
 */
async function retireInstance(entry: IInstanceEntry) {
    const probe = activeProbes.get(entry);
    probe?.controller.abort();
    const affected = [...sessions.values()].filter((session) => session.instanceId === entry.config.id);
    await Promise.all([
        entry.codex?.shutdown().catch(() => undefined),
        probe?.done,
        ...affected.map((session) => retireSessionRuntimes(session, 'after its instance changed')),
    ]);
    for (const session of affected) {
        if (isTurnActive(session)) {
            finishTurn(session, 'cancelled');
        }
    }
}

let instanceSync: Promise<void> = Promise.resolve();

/** Brings instance entries in line with the stored configuration, one sync at a time. */
function syncInstances() {
    const next = instanceSync.then(syncInstancesNow, syncInstancesNow);
    instanceSync = next.catch(() => undefined);
    return next;
}

async function syncInstancesNow() {
    const configs = await getAssistantInstanceConfigs();
    const fingerprints = await getAssistantInstanceFingerprints();
    for (const [id, entry] of instances) {
        if (!fingerprints.has(id)) {
            instances.delete(id);
            await retireInstance(entry);
        }
    }
    const ordered = new Map<string, IInstanceEntry>();
    for (const config of configs) {
        const fingerprint = fingerprints.get(config.id) ?? JSON.stringify(config);
        const existing = instances.get(config.id);
        if (existing?.fingerprint === fingerprint) {
            existing.config = config;
            const mergedModels = mergeInstanceModels(existing.reportedModels, config.customModels);
            const nextStatus: IAssistantInstanceStatus = {
                ...existing.status,
                label: assistantInstanceLabel(config),
                models: mergedModels,
                defaultModel: defaultModelOf(
                    mergedModels,
                    existing.reportedModels.find((model) => model.isDefault)?.id ?? existing.status.defaultModel,
                    config.hiddenModels,
                ),
            };
            if (config.accentColor) {
                nextStatus.accentColor = config.accentColor;
            } else {
                delete nextStatus.accentColor;
            }
            if (config.hiddenModels?.length) {
                nextStatus.hiddenModels = [...config.hiddenModels];
            } else {
                delete nextStatus.hiddenModels;
            }
            existing.status = nextStatus;
            ordered.set(config.id, existing);
            continue;
        }
        if (existing) {
            await retireInstance(existing);
        }
        const entry: IInstanceEntry = {
            config,
            status: initialStatus(config),
            reportedModels: [],
            codex: null,
            fingerprint,
        };
        if (config.driver === 'codex') {
            entry.codex = new CodexInstanceRuntime({
                resolveContext: () => resolveAssistantLaunchContext(config.id, binaryResolvers),
                cwd: assistantCwd,
                embeddedMcp,
            });
        }
        ordered.set(config.id, entry);
    }
    instances.clear();
    for (const [id, entry] of ordered) {
        instances.set(id, entry);
    }
}

async function probeEntry(entry: IInstanceEntry, signal: AbortSignal) {
    const startedAt = Date.now();
    const { config } = entry;
    if (!config.enabled) {
        updateStatus(entry, {
            state: 'disabled',
            message: undefined,
        });
        return;
    }
    updateStatus(entry, { state: 'checking' });
    let context;
    try {
        context = await resolveAssistantLaunchContext(config.id, binaryResolvers);
    } catch (error) {
        if (signal.aborted) {
            return;
        }
        updateStatus(entry, {
            state: 'error',
            message: createAssistantErrorEnvelope(error).message,
            checkedAt: nowIso(),
        });
        return;
    }
    if (signal.aborted) {
        return;
    }
    updateStatus(entry, {
        binaryPath: context.binaryPath,
        homePath: context.homePath,
    });
    if (!context.binaryPath) {
        const missingKey =
            config.driver === 'codex'
                ? 'dialogs.agentAssistant.codexMissing'
                : config.driver === 'pi'
                  ? 'dialogs.agentAssistant.piMissing'
                  : 'dialogs.agentAssistant.claudeMissing';
        updateStatus(entry, {
            state: 'missing',
            auth: 'unknown',
            authLabel: undefined,
            customEndpoint: false,
            message: te(missingKey),
            checkedAt: nowIso(),
        });
        return;
    }
    try {
        const version = await identifyAssistantExecutable(config.driver, context.binaryPath, context.env, signal);
        signal.throwIfAborted();
        if (!version) {
            throw new Error(te('dialogs.agentAssistant.invalidExecutable', { provider: ASSISTANT_DRIVER_LABELS[config.driver] }));
        }
        if (config.driver === 'codex' && entry.codex) {
            const result = await entry.codex.probe(undefined, Math.max(1, ASSISTANT_MODEL_PROBE_DEADLINE_MS - (Date.now() - startedAt)));
            signal.throwIfAborted();
            entry.reportedModels = result.models;
            const mergedModels = mergeInstanceModels(result.models, entry.config.customModels);
            const authLabel = result.customEndpoint ? undefined : codexAuthLabel(result.account);
            const configuredBinary = entry.config.binaryPath?.trim() ? context.binaryPath : null;
            const useCliGuidance = result.auth === 'unauthenticated';
            updateStatus(
                entry,
                {
                    state: result.auth === 'unauthenticated' ? 'error' : result.warning || !mergedModels.length ? 'warning' : 'ready',
                    auth: result.auth,
                    authLabel,
                    account: result.account,
                    customEndpoint: result.customEndpoint,
                    version,
                    message: useCliGuidance
                        ? codexSignInMessage(context.homePath, configuredBinary)
                        : (result.warning ?? (mergedModels.length ? undefined : te('dialogs.agentAssistant.modelListEmpty'))),
                    models: mergedModels,
                    defaultModel: defaultModelOf(
                        mergedModels,
                        result.models.find((model) => model.isDefault)?.id ?? null,
                        entry.config.hiddenModels,
                    ),
                    checkedAt: nowIso(),
                },
                { trustedMessage: useCliGuidance },
            );
            return;
        }
        if (config.driver === 'pi') {
            const { probePiAssistant } = await import('@electron/features/agent/piInstanceRuntime');
            const result = await probePiAssistant(
                context,
                await assistantCwd(),
                Math.max(1, ASSISTANT_MODEL_PROBE_DEADLINE_MS - (Date.now() - startedAt)),
                signal,
            );
            signal.throwIfAborted();
            entry.reportedModels = result.models;
            const mergedModels = mergeInstanceModels(result.models, entry.config.customModels);
            const configuredBinary = entry.config.binaryPath?.trim() ? context.binaryPath : null;
            const useCliGuidance = result.auth === 'unauthenticated';
            updateStatus(
                entry,
                {
                    state: useCliGuidance ? 'error' : mergedModels.length ? 'ready' : 'warning',
                    auth: result.auth,
                    authLabel: undefined,
                    account: null,
                    customEndpoint: false,
                    version,
                    message: useCliGuidance
                        ? piSignInMessage(context.env.PI_CODING_AGENT_DIR, configuredBinary)
                        : mergedModels.length
                          ? undefined
                          : te('dialogs.agentAssistant.modelListEmpty'),
                    models: mergedModels,
                    defaultModel: defaultModelOf(mergedModels, result.defaultModel, entry.config.hiddenModels),
                    checkedAt: nowIso(),
                },
                { trustedMessage: useCliGuidance },
            );
            return;
        }
        const { discoverClaudeAssistantModels } = await import('@electron/features/agent/claudeAgentSdkAssistant');
        const cwd = await assistantCwd();
        signal.throwIfAborted();
        const result = await discoverClaudeAssistantModels(
            cwd,
            context.binaryPath,
            context.env,
            context.claudeExtraArgs,
            Math.max(1, ASSISTANT_MODEL_PROBE_DEADLINE_MS - (Date.now() - startedAt)),
        );
        signal.throwIfAborted();
        const customEndpoint = isCustomClaudeApiEndpoint(context.env.ANTHROPIC_BASE_URL);
        const auth = resolveClaudeProbeAuth(result.account, customEndpoint);
        const useCliGuidance = auth === 'unauthenticated';
        const configuredBinary = entry.config.binaryPath?.trim() ? context.binaryPath : null;
        const email = result.account?.email?.trim() || undefined;
        entry.reportedModels = result.models;
        const models = mergeInstanceModels(result.models, entry.config.customModels);
        updateStatus(
            entry,
            {
                state: useCliGuidance ? 'error' : models.length ? 'ready' : 'warning',
                version,
                customEndpoint,
                auth,
                authLabel: customEndpoint || useCliGuidance ? undefined : email,
                account:
                    !useCliGuidance && email
                        ? {
                              type: 'other',
                              email,
                          }
                        : null,
                message: useCliGuidance
                    ? claudeSignInMessage(context.env.CLAUDE_CONFIG_DIR, configuredBinary)
                    : models.length
                      ? undefined
                      : te('dialogs.agentAssistant.modelListEmpty'),
                models,
                defaultModel: defaultModelOf(models, result.models.find((model) => model.isDefault)?.id ?? null, entry.config.hiddenModels),
                checkedAt: nowIso(),
            },
            { trustedMessage: useCliGuidance },
        );
    } catch (error) {
        if (signal.aborted) {
            return;
        }
        const message = createAssistantErrorEnvelope(error).message;
        const isClaudeUnauth = config.driver === 'claude' && isClaudeAuthErrorMessage(message);
        const isCustomClaudeEndpoint = config.driver === 'claude' && isCustomClaudeApiEndpoint(context.env.ANTHROPIC_BASE_URL);
        const useCliGuidance = isClaudeUnauth && !isCustomClaudeEndpoint;
        const configuredBinary = entry.config.binaryPath?.trim() ? context.binaryPath : null;
        updateStatus(
            entry,
            {
                state: 'error',
                auth: isClaudeUnauth ? 'unauthenticated' : entry.status.auth,
                customEndpoint: config.driver === 'claude' ? isCustomClaudeEndpoint : entry.status.customEndpoint,
                message: useCliGuidance ? claudeSignInMessage(context.env.CLAUDE_CONFIG_DIR, configuredBinary) : message,
                checkedAt: nowIso(),
            },
            { trustedMessage: useCliGuidance },
        );
    }
}

/** One probe per instance at a time; each publishes its own result. */
function startProbe(entry: IInstanceEntry, force = false) {
    if (activeProbes.has(entry) || (!force && entry.status.checkedAt !== null)) {
        return;
    }
    const controller = new AbortController();
    const done = probeEntry(entry, controller.signal)
        .catch((error: unknown) =>
            logger.warn('Assistant instance probe failed', {
                instanceId: entry.config.id,
                error: sanitizeAssistantProviderText(getErrorMessage(error)),
            }),
        )
        .finally(() => activeProbes.delete(entry));
    activeProbes.set(entry, { controller, done });
}

// ---------------------------------------------------------------------------
// Chat sessions
// ---------------------------------------------------------------------------

function toItem(message: IPersistedAssistantMessage): IAssistantItem {
    const status: TAssistantItemStatus = message.status ?? (message.error ? 'failed' : message.pending ? 'interrupted' : 'completed');
    const errorEnvelope =
        message.errorEnvelope ?? (message.role === 'system' && message.error ? createAssistantErrorEnvelope(message.error) : undefined);
    return {
        id: message.id,
        kind: message.role,
        turnId: message.turnId ?? null,
        createdAt: message.createdAt,
        text: message.text,
        status,
        ...(message.attachments ? { attachments: message.attachments } : {}),
        ...(message.toolName ? { toolName: message.toolName } : {}),
        ...(message.toolDetail ? { toolDetail: message.toolDetail } : {}),
        ...(message.completedAt ? { completedAt: message.completedAt } : {}),
        ...(errorEnvelope ? { errorEnvelope } : {}),
    };
}

function toMessage(item: IAssistantItem): IPersistedAssistantMessage {
    return {
        id: item.id,
        role: item.kind,
        text: item.text,
        createdAt: item.createdAt,
        turnId: item.turnId,
        status: item.status,
        ...(item.attachments ? { attachments: item.attachments } : {}),
        ...(item.toolName ? { toolName: item.toolName } : {}),
        ...(item.toolDetail ? { toolDetail: item.toolDetail } : {}),
        ...(item.completedAt ? { completedAt: item.completedAt } : {}),
        ...(item.errorEnvelope ? { errorEnvelope: item.errorEnvelope } : {}),
    };
}

function persistedScope(session: IChatSession): IAgentAssistantChatScope {
    if (assistantSessionKey(session.instanceId, session.scope.key) === session.key) {
        return session.scope;
    }
    const prefix = `${session.instanceId}:`;
    if (session.key.startsWith(prefix)) {
        return {
            ...session.scope,
            key: session.key.slice(prefix.length),
        };
    }
    return session.scope;
}

function persistedSession(session: IChatSession): IPersistedAssistantChatSession {
    return {
        provider: session.driver,
        ...(session.instanceId === session.driver ? {} : { instanceId: session.instanceId }),
        scope: persistedScope(session),
        model: session.model,
        effort: session.effort,
        speedMode: session.speedMode,
        providerThreadId: session.providerThreadId,
        turnOwner: {
            phase: 'idle',
            generation: 0,
            turnId: null,
            localTurnId: null,
        },
        messages: session.items.map(toMessage),
        lastAccessedAtMs: session.lastAccessedAtMs,
    };
}

/**
 * Keeps the newest items within the persistence budgets: text within the
 * session byte cap and images within one message's worth of attachments.
 * The newest item always stays.
 */
function boundItems(session: IChatSession) {
    const maxTextBytes = persistence.getMaxSessionBytes();
    const maxImageBytes = ASSISTANT_MAX_IMAGE_ATTACHMENTS * ASSISTANT_MAX_IMAGE_BYTES;
    let textBytes = 0;
    let imageBytes = 0;
    let keepFrom = session.items.length;
    for (let index = session.items.length - 1; index >= 0; index -= 1) {
        const item = session.items[index];
        if (!item) {
            continue;
        }
        const itemText = Buffer.byteLength(item.text, 'utf8') + Buffer.byteLength(item.toolDetail ?? '', 'utf8') + 256;
        const itemImages = item.attachments?.reduce((total, attachment) => total + attachment.sizeBytes, 0) ?? 0;
        if (keepFrom < session.items.length && (textBytes + itemText > maxTextBytes || imageBytes + itemImages > maxImageBytes)) {
            break;
        }
        textBytes += itemText;
        imageBytes += itemImages;
        keepFrom = index;
    }
    if (keepFrom > 0) {
        session.items = session.items.slice(keepFrom);
    }
}

function save(session: IChatSession) {
    boundItems(session);
    if (!session.persisted) {
        return;
    }
    persistence.recordSessionSnapshot(session.key, persistedSession(session));
}

function chatOf(session: IChatSession): IAssistantChat {
    return {
        sessionKey: session.key,
        scope: session.scope,
        instanceId: session.instanceId,
        model: session.model,
        items: session.items,
        turn: session.turn,
    };
}

function ensureSessionsReady() {
    sessionsReady ??= persistence
        .recoverSessions()
        .then((recovered) => {
            for (const entry of recovered.slice(-MAX_CACHED_SESSIONS)) {
                const session = fromPersisted(entry.key, entry.session);
                if (session) {
                    sessions.set(session.key, session);
                }
            }
        })
        .catch((error: unknown) => {
            logger.warn('Assistant chats could not be recovered', { error: sanitizeAssistantProviderText(getErrorMessage(error)) });
        });
    return sessionsReady;
}

function fromPersisted(key: string, stored: IPersistedAssistantChatSession): IChatSession | null {
    const instanceId = stored.instanceId ?? stored.provider;
    if (key !== assistantSessionKey(instanceId, stored.scope.key)) {
        return null;
    }
    return {
        key,
        baseKey: key,
        persisted: true,
        ownerKey: null,
        ownerWindowId: null,
        ownerTabId: null,
        documentInstanceId: stored.scope.documentInstanceId ?? null,
        instanceId,
        driver: stored.provider,
        scope: stored.scope,
        model: stored.model,
        effort: stored.effort,
        speedMode: stored.speedMode,
        providerThreadId: stored.providerThreadId,
        items: stored.messages.map(toItem),
        lastAccessedAtMs: stored.lastAccessedAtMs,
        turn: null,
        providerTurnId: null,
        binding: null,
        mcpToken: null,
        codex: null,
        claude: null,
        pi: null,
        retiring: null,
        pendingError: null,
        settleWaiters: [],
    };
}

function isTurnActive(session: IChatSession) {
    return session.turn !== null && !TERMINAL_PHASES.has(session.turn.phase);
}

function evictSessions() {
    if (sessions.size <= MAX_CACHED_SESSIONS) {
        return;
    }
    const idle = [...sessions.values()]
        .filter((session) => !isTurnActive(session))
        .sort((left, right) => left.lastAccessedAtMs - right.lastAccessedAtMs);
    for (const session of idle.slice(0, sessions.size - MAX_CACHED_SESSIONS)) {
        sessions.delete(session.key);
        detachSessionOwnership(session);
        void retireSessionRuntimes(session, 'after eviction');
    }
}

function sameDocumentActivation(session: IChatSession, scope: IAgentAssistantChatScope, baseKey: string) {
    if (session.documentInstanceId && scope.documentInstanceId) {
        return session.documentInstanceId === scope.documentInstanceId;
    }
    return session.baseKey === baseKey;
}

async function flushPendingSaveAsMigration(session: IChatSession, expectedOwnerKey: string | null) {
    if (!session.persisted || !expectedOwnerKey || session.ownerKey !== expectedOwnerKey || sessions.get(session.key) !== session) {
        return;
    }
    const targetBaseKey = assistantSessionKey(session.instanceId, session.scope.key);
    if (targetBaseKey !== session.baseKey) {
        await migrateOwnedPersistedSessionKey(session, expectedOwnerKey, session.scope, targetBaseKey);
    }
}

async function releaseReplacedSession(session: IChatSession) {
    const expectedOwnerKey = session.ownerKey;
    if (isTurnActive(session)) {
        await interruptActiveTurn(session);
    }
    await retireSessionRuntimes(session, 'after switching documents');
    await flushPendingSaveAsMigration(session, expectedOwnerKey);
    if (session.persisted) {
        save(session);
    } else if (expectedOwnerKey === null || session.ownerKey === expectedOwnerKey) {
        sessions.delete(session.key);
    }
    detachSessionOwnership(session, expectedOwnerKey);
}

async function migrateOwnedPersistedSessionKey(
    ownedSession: IChatSession,
    ownerKey: string,
    scope: IAgentAssistantChatScope,
    targetBaseKey: string,
) {
    await runBaseKeyClaim(targetBaseKey, async () => {
        if (
            ownedSession.ownerKey !== ownerKey ||
            !ownedSession.persisted ||
            ownedSession.baseKey === targetBaseKey ||
            sessions.get(ownedSession.key) !== ownedSession
        ) {
            ownedSession.scope = scope;
            return;
        }
        const claimedBy = ownerByBaseKey.get(targetBaseKey);
        if (isTurnActive(ownedSession) || (claimedBy !== undefined && claimedBy !== ownerKey)) {
            ownedSession.scope = scope;
            return;
        }
        await retireSessionRuntimes(ownedSession, 'after saving document to a new path');
        if (ownedSession.ownerKey !== ownerKey || sessions.get(ownedSession.key) !== ownedSession) {
            return;
        }
        const existingAtTarget = sessions.get(targetBaseKey);
        if (existingAtTarget && existingAtTarget !== ownedSession && !isTurnActive(existingAtTarget)) {
            await retireSessionRuntimes(existingAtTarget, 'after target path replaced');
            detachSessionOwnership(existingAtTarget);
        }
        const previousKey = ownedSession.key;
        const previousBaseKey = ownedSession.baseKey;
        sessions.delete(previousKey);
        if (ownerByBaseKey.get(previousBaseKey) === ownerKey) {
            ownerByBaseKey.delete(previousBaseKey);
        }
        ownedSession.key = targetBaseKey;
        ownedSession.baseKey = targetBaseKey;
        ownedSession.scope = scope;
        sessions.set(targetBaseKey, ownedSession);
        sessionKeyByOwner.set(ownerKey, targetBaseKey);
        ownerByBaseKey.set(targetBaseKey, ownerKey);
        save(ownedSession);
    });
}

async function resolveOrOpenSession(
    scope: IAgentAssistantChatScope,
    instanceId: string,
    windowId: number | null,
    createSession?: (resolved: { sessionKey: string; baseKey: string; persisted: boolean }) => IChatSession,
): Promise<{ session: IChatSession | null; sessionKey: string; baseKey: string; persisted: boolean }> {
    await ensureSessionsReady();
    const baseKey = assistantSessionKey(instanceId, scope.key);
    if (isWindowGone(windowId)) {
        return {
            session: null,
            sessionKey: baseKey,
            baseKey,
            persisted: false,
        };
    }
    observeWindowClose(windowId);
    const tabId = parseTabId(scope.tabId);
    const ownerKey = ownerKeyOf(windowId, tabId, instanceId);

    if (ownerKey !== null) {
        const ownedKey = sessionKeyByOwner.get(ownerKey);
        const ownedSession = ownedKey ? sessions.get(ownedKey) : undefined;
        if (ownedSession) {
            if (sameDocumentActivation(ownedSession, scope, baseKey)) {
                if (ownedSession.persisted && baseKey !== ownedSession.baseKey) {
                    await migrateOwnedPersistedSessionKey(ownedSession, ownerKey, scope, baseKey);
                } else {
                    ownedSession.scope = scope;
                }
                return {
                    session: ownedSession,
                    sessionKey: ownedSession.key,
                    baseKey: ownedSession.baseKey,
                    persisted: ownedSession.persisted,
                };
            }
            await releaseReplacedSession(ownedSession);
        }
    }

    return runBaseKeyClaim(baseKey, async () => {
        if (isWindowGone(windowId)) {
            return {
                session: null,
                sessionKey: baseKey,
                baseKey,
                persisted: false,
            };
        }

        if (ownerKey !== null) {
            const ownedKey = sessionKeyByOwner.get(ownerKey);
            const ownedSession = ownedKey ? sessions.get(ownedKey) : undefined;
            if (ownedSession && sameDocumentActivation(ownedSession, scope, baseKey)) {
                ownedSession.scope = scope;
                return {
                    session: ownedSession,
                    sessionKey: ownedSession.key,
                    baseKey: ownedSession.baseKey,
                    persisted: ownedSession.persisted,
                };
            }
        }

        const claimedBy = ownerByBaseKey.get(baseKey);
        const sameTabWithoutWindow =
            windowId === null && tabId !== null && claimedBy !== undefined && claimedBy.endsWith(`:${tabId}:${instanceId}`);
        const claimedByOtherTab = claimedBy !== undefined && claimedBy !== ownerKey && !sameTabWithoutWindow;
        if (claimedByOtherTab && tabId !== null) {
            const tabSessionKey = `${baseKey}#tab:${windowId ?? -1}:${tabId}`;
            let existingTabSession = sessions.get(tabSessionKey) ?? null;
            if (!existingTabSession && createSession) {
                existingTabSession = createSession({
                    sessionKey: tabSessionKey,
                    baseKey,
                    persisted: false,
                });
                sessions.set(existingTabSession.key, existingTabSession);
            }
            if (existingTabSession) {
                existingTabSession.scope = scope;
                if (ownerKey !== null) {
                    existingTabSession.ownerKey = ownerKey;
                    existingTabSession.ownerWindowId = windowId;
                    existingTabSession.ownerTabId = tabId;
                    sessionKeyByOwner.set(ownerKey, existingTabSession.key);
                }
            }
            return {
                session: existingTabSession,
                sessionKey: tabSessionKey,
                baseKey,
                persisted: false,
            };
        }

        let session = sessions.get(baseKey);
        if (!session) {
            // A recovery failure surfaces to the caller; a blank chat must not
            // replace history that is only temporarily unreadable.
            const recovered = await persistence.recoverSession(baseKey);
            session = recovered ? (fromPersisted(baseKey, recovered.session) ?? undefined) : undefined;
            if (session) {
                sessions.set(baseKey, session);
            }
        }
        if (isWindowGone(windowId)) {
            return {
                session: null,
                sessionKey: baseKey,
                baseKey,
                persisted: false,
            };
        }
        if (!session && createSession) {
            session = createSession({
                sessionKey: baseKey,
                baseKey,
                persisted: true,
            });
            sessions.set(session.key, session);
        }
        if (session) {
            session.scope = scope;
            if (ownerKey !== null) {
                session.ownerKey = ownerKey;
                session.ownerWindowId = windowId;
                session.ownerTabId = tabId;
                session.documentInstanceId = scope.documentInstanceId ?? null;
                sessionKeyByOwner.set(ownerKey, session.key);
                ownerByBaseKey.set(baseKey, ownerKey);
            }
        }
        return {
            session: session ?? null,
            sessionKey: baseKey,
            baseKey,
            persisted: true,
        };
    });
}

async function resolveSessionForScope(scope: IAgentAssistantChatScope, instanceId: string, windowId: number | null) {
    return resolveOrOpenSession(scope, instanceId, windowId);
}

async function openSession(
    scope: IAgentAssistantChatScope,
    entry: IInstanceEntry,
    selection: IAssistantSelection,
    windowId: number | null,
) {
    const tabId = parseTabId(scope.tabId);
    const ownerKey = ownerKeyOf(windowId, tabId, entry.config.id);
    const resolved = await resolveOrOpenSession(scope, entry.config.id, windowId, ({ sessionKey, baseKey, persisted }) => ({
        key: sessionKey,
        baseKey,
        persisted,
        ownerKey,
        ownerWindowId: windowId,
        ownerTabId: tabId,
        documentInstanceId: scope.documentInstanceId ?? null,
        instanceId: entry.config.id,
        driver: entry.config.driver,
        scope,
        model: selection.model,
        effort: selection.effort,
        speedMode: selection.speedMode,
        providerThreadId: null,
        items: [],
        lastAccessedAtMs: Date.now(),
        turn: null,
        providerTurnId: null,
        binding: null,
        mcpToken: null,
        codex: null,
        claude: null,
        pi: null,
        retiring: null,
        pendingError: null,
        settleWaiters: [],
    }));
    if (!resolved.session) {
        return null;
    }
    resolved.session.lastAccessedAtMs = Date.now();
    evictSessions();
    return resolved.session;
}

function upsertItem(session: IChatSession, item: IAssistantItem) {
    const index = session.items.findIndex((candidate) => candidate.id === item.id);
    if (index < 0) {
        session.items.push(item);
    } else {
        session.items[index] = item;
    }
    publishSessionEvent(session, {
        type: 'item',
        sessionKey: session.key,
        item,
    });
}

function appendToItem(session: IChatSession, base: Omit<IAssistantItem, 'text' | 'status' | 'createdAt'>, delta: string) {
    const existing = session.items.find((candidate) => candidate.id === base.id);
    if (!existing) {
        upsertItem(session, {
            ...base,
            createdAt: nowIso(),
            text: delta,
            status: 'streaming',
        });
        return;
    }
    existing.text += delta;
    publishSessionEvent(session, {
        type: 'item-delta',
        sessionKey: session.key,
        itemId: existing.id,
        delta,
    });
}

function setTurn(session: IChatSession, turn: IAssistantTurn | null) {
    session.turn = turn;
    publishSessionEvent(session, {
        type: 'turn',
        sessionKey: session.key,
        turn,
    });
}

function setPhase(session: IChatSession, phase: IAssistantTurn['phase']) {
    if (session.turn && session.turn.phase !== phase && !TERMINAL_PHASES.has(session.turn.phase)) {
        setTurn(session, {
            ...session.turn,
            phase,
        });
    }
}

function addSystemItem(session: IChatSession, message: unknown, turnId: string | null) {
    const errorEnvelope = createAssistantErrorEnvelope(message);
    upsertItem(session, {
        id: randomUUID(),
        kind: 'system',
        turnId,
        createdAt: nowIso(),
        text: errorEnvelope.message,
        status: 'failed',
        errorEnvelope,
    });
}

/**
 * Ends the session's turn once. Streaming items settle with the turn, the
 * MCP grant is withdrawn, and the transcript is saved.
 */
function finishTurn(session: IChatSession, requestedPhase: 'done' | 'failed' | 'cancelled', error?: unknown) {
    if (!session.turn || TERMINAL_PHASES.has(session.turn.phase)) {
        return;
    }
    // A provider may report an interrupted turn as completed.
    const phase = requestedPhase === 'done' && session.turn.phase === 'interrupting' ? 'cancelled' : requestedPhase;
    const turnId = session.turn.id;
    const itemStatus: TAssistantItemStatus = phase === 'done' ? 'completed' : phase === 'cancelled' ? 'interrupted' : 'failed';
    for (const item of session.items) {
        if (item.turnId === turnId && item.status === 'streaming') {
            item.status = itemStatus;
            item.completedAt = nowIso();
            publishSessionEvent(session, {
                type: 'item',
                sessionKey: session.key,
                item,
            });
        }
    }
    if (error) {
        addSystemItem(session, error, turnId);
    }
    session.providerTurnId = null;
    session.pendingError = null;
    if (session.binding) {
        if (phase !== 'done') {
            abortActiveEmbeddedMcpRequests(session.binding);
        }
        clearAssistantMcpSessionScope(session.key);
        session.binding = null;
    }
    setTurn(session, {
        ...session.turn,
        phase,
    });
    save(session);
    if (session.persisted && session.ownerKey && assistantSessionKey(session.instanceId, session.scope.key) !== session.baseKey) {
        void flushPendingSaveAsMigration(session, session.ownerKey);
    }
    for (const resolve of session.settleWaiters.splice(0)) {
        resolve();
    }
}

function createBinding(session: IChatSession, windowId: number): IAssistantSessionScopeBinding {
    const tabId = parseTabId(session.scope.tabId);
    if (tabId === null) {
        throw new Error(te('dialogs.agentAssistant.noDocumentTab'));
    }
    return {
        sessionKey: session.key,
        scopeKey: session.scope.key,
        provider: session.driver,
        turnGeneration: allocateAssistantTurnGeneration(),
        windowId,
        tabId,
        documentSessionKey: session.scope.documentSessionKey ?? null,
        documentRef: session.scope.documentRef ?? null,
        ...(session.scope.documentBackend === undefined ? {} : { documentBackend: session.scope.documentBackend }),
        documentInstanceId: session.scope.documentInstanceId ?? null,
        documentIdentity: session.scope.documentIdentity ?? null,
        ...(session.scope.commandTarget === undefined ? {} : { commandTarget: { ...session.scope.commandTarget } }),
    };
}

// A write the turn's own command committed moves the turn to the new revision.
setAssistantTurnSuccessorListener((binding, successor: IAgentCommandSuccessor) => {
    const session = sessions.get(binding.sessionKey);
    const current = session?.binding;
    if (
        !session ||
        !current ||
        current.turnGeneration !== binding.turnGeneration ||
        current.windowId !== binding.windowId ||
        current.commandTarget?.tabId !== successor.commandTarget.tabId ||
        current.commandTarget.documentRef !== successor.commandTarget.documentRef ||
        (current.commandTarget.documentInstanceId ?? null) !== (successor.commandTarget.documentInstanceId ?? null)
    ) {
        return false;
    }
    session.binding = {
        ...current,
        commandTarget: { ...successor.commandTarget },
        documentIdentity: successor.documentIdentity && { ...successor.documentIdentity },
    };
    session.scope = {
        ...session.scope,
        commandTarget: { ...successor.commandTarget },
        documentIdentity: successor.documentIdentity && { ...successor.documentIdentity },
    };
    setActiveAssistantMcpSessionScope(session.binding);
    return true;
});

// ---------------------------------------------------------------------------
// Provider event mapping
// ---------------------------------------------------------------------------

function truncate(text: string) {
    return text.length > TOOL_DETAIL_MAX_LENGTH ? `${text.slice(0, TOOL_DETAIL_MAX_LENGTH)}…` : text;
}

function describeToolDetail(item: Record<string, unknown>) {
    const parts: string[] = [];
    if (item.arguments !== undefined && item.arguments !== null) {
        parts.push(truncate(JSON.stringify(item.arguments, null, 2)));
    }
    if (isRecord(item.error) && typeof item.error.message === 'string') {
        parts.push(item.error.message);
    } else if (isRecord(item.result) && Array.isArray(item.result.content)) {
        const text = item.result.content
            .map((block) => (isRecord(block) && typeof block.text === 'string' ? block.text : ''))
            .filter(Boolean)
            .join('\n');
        if (text) {
            parts.push(truncate(text));
        }
    }
    return parts.join('\n\n');
}

function codexItemStatus(raw: unknown, completed: boolean): TAssistantItemStatus {
    if (raw === 'failed') {
        return 'failed';
    }
    return completed || raw === 'completed' ? 'completed' : 'streaming';
}

function applyCodexItem(session: IChatSession, turnId: string, item: Record<string, unknown>, completed: boolean) {
    const id = typeof item.id === 'string' ? item.id : null;
    if (!id) {
        return;
    }
    const existing = session.items.find((candidate) => candidate.id === id);
    const base = {
        id,
        turnId,
        createdAt: existing?.createdAt ?? nowIso(),
        ...(completed ? { completedAt: nowIso() } : {}),
    };
    switch (item.type) {
        case 'agentMessage':
            setPhase(session, 'streaming');
            upsertItem(session, {
                ...base,
                kind: 'assistant',
                text: typeof item.text === 'string' && (completed || !existing) ? item.text : (existing?.text ?? ''),
                status: completed ? 'completed' : 'streaming',
            });
            return;
        case 'reasoning': {
            const summary = Array.isArray(item.summary) ? item.summary.filter((part) => typeof part === 'string').join('\n\n') : '';
            const content = Array.isArray(item.content) ? item.content.filter((part) => typeof part === 'string').join('\n\n') : '';
            const text = [summary, content, existing?.text ?? ''].find((part) => part.length > 0) ?? '';
            setPhase(session, 'thinking');
            upsertItem(session, {
                ...base,
                kind: 'reasoning',
                text,
                status: completed ? 'completed' : 'streaming',
            });
            return;
        }
        case 'mcpToolCall':
        case 'dynamicToolCall':
        case 'commandExecution':
        case 'webSearch':
        case 'fileChange':
        case 'imageView': {
            setPhase(session, completed ? 'thinking' : 'tool-running');
            const toolName =
                typeof item.tool === 'string' ? item.tool : typeof item.command === 'string' ? item.command : String(item.type);
            upsertItem(session, {
                ...base,
                kind: 'tool',
                text: '',
                toolName,
                toolDetail: describeToolDetail(item),
                status: codexItemStatus(item.status, completed),
            });
            return;
        }
        default:
    }
}

function codexListener(session: IChatSession): ICodexThreadListener {
    return {
        onNotification(method, params) {
            const turnId = session.turn?.id;
            if (!turnId || !isTurnActive(session)) {
                return;
            }
            const providerTurnId =
                typeof params.turnId === 'string'
                    ? params.turnId
                    : isRecord(params.turn) && typeof params.turn.id === 'string'
                      ? params.turn.id
                      : null;
            if (session.providerTurnId && providerTurnId && providerTurnId !== session.providerTurnId) {
                return;
            }
            switch (method) {
                case 'turn/started':
                    setPhase(session, 'thinking');
                    return;
                case 'item/started':
                case 'item/completed':
                    if (isRecord(params.item)) {
                        applyCodexItem(session, turnId, params.item, method === 'item/completed');
                    }
                    return;
                case 'item/agentMessage/delta':
                    if (typeof params.itemId === 'string' && typeof params.delta === 'string') {
                        setPhase(session, 'streaming');
                        appendToItem(
                            session,
                            {
                                id: params.itemId,
                                kind: 'assistant',
                                turnId,
                            },
                            params.delta,
                        );
                    }
                    return;
                case 'item/reasoning/summaryTextDelta':
                case 'item/reasoning/textDelta':
                    if (typeof params.itemId === 'string' && typeof params.delta === 'string') {
                        appendToItem(
                            session,
                            {
                                id: params.itemId,
                                kind: 'reasoning',
                                turnId,
                            },
                            params.delta,
                        );
                    }
                    return;
                case 'thread/tokenUsage/updated': {
                    const last = isRecord(params.tokenUsage) && isRecord(params.tokenUsage.last) ? params.tokenUsage.last : null;
                    if (last && session.turn && typeof last.inputTokens === 'number' && typeof last.outputTokens === 'number') {
                        setTurn(session, {
                            ...session.turn,
                            usage: {
                                inputTokens: last.inputTokens,
                                outputTokens: last.outputTokens,
                                ...(typeof last.cachedInputTokens === 'number' ? { cachedInputTokens: last.cachedInputTokens } : {}),
                            },
                        });
                    }
                    return;
                }
                case 'error':
                    if (params.willRetry !== true && isRecord(params.error) && typeof params.error.message === 'string') {
                        session.pendingError = params.error;
                    }
                    return;
                case 'turn/completed': {
                    const turn = isRecord(params.turn) ? params.turn : {};
                    const turnError = isRecord(turn.error) ? turn.error : null;
                    if (turn.status === 'interrupted') {
                        finishTurn(session, 'cancelled');
                    } else if (turn.status === 'failed') {
                        finishTurn(
                            session,
                            'failed',
                            turnError ?? session.pendingError ?? te('dialogs.agentAssistant.replyFailed', { provider: 'Codex' }),
                        );
                    } else {
                        finishTurn(session, 'done');
                    }
                    return;
                }
                default:
            }
        },
        onExit(message) {
            if (isTurnActive(session)) {
                finishTurn(
                    session,
                    'failed',
                    te('dialogs.agentAssistant.providerStopped', {
                        provider: 'Codex',
                        reason: message,
                    }),
                );
            }
        },
    };
}

function claudeCallbacks(session: IChatSession, claudeConfigDir: string | undefined) {
    let reasoningItemId: string | null = null;
    // Claude names its own turns; a callback from an earlier, interrupted
    // turn must not touch the current one.
    const currentTurn = (providerTurnId: string | null = null) =>
        isTurnActive(session) && (providerTurnId === null || session.providerTurnId === null || providerTurnId === session.providerTurnId)
            ? (session.turn?.id ?? null)
            : null;
    return {
        onInitialized: () => undefined,
        onTurnStarted: (providerTurnId: string) => {
            if (isTurnActive(session)) {
                session.providerTurnId = providerTurnId;
                setPhase(session, 'thinking');
            }
        },
        onReasoningDelta: (providerTurnId: string | null, delta: string) => {
            const turnId = currentTurn(providerTurnId);
            if (!turnId) {
                return;
            }
            if (session.turn?.retry) {
                setTurn(session, { ...session.turn, retry: null });
            }
            reasoningItemId ??= randomUUID();
            setPhase(session, 'thinking');
            appendToItem(
                session,
                {
                    id: reasoningItemId,
                    kind: 'reasoning',
                    turnId,
                },
                delta,
            );
        },
        onToolActivity: (
            providerTurnId: string | null,
            activity: {
                toolId: string;
                name: string;
                phase: 'running' | 'completed' | 'failed';
            },
        ) => {
            const turnId = currentTurn(providerTurnId);
            if (!turnId) {
                return;
            }
            if (session.turn?.retry) {
                setTurn(session, { ...session.turn, retry: null });
            }
            reasoningItemId = null;
            setPhase(session, activity.phase === 'running' ? 'tool-running' : 'thinking');
            const existing = session.items.find((candidate) => candidate.id === activity.toolId);
            upsertItem(session, {
                id: activity.toolId,
                kind: 'tool',
                turnId,
                createdAt: existing?.createdAt ?? nowIso(),
                text: '',
                toolName: activity.name.replace(`mcp__${ASSISTANT_MCP_SERVER_NAME}__`, ''),
                status: activity.phase === 'running' ? 'streaming' : activity.phase,
                ...(activity.phase !== 'running' ? { completedAt: nowIso() } : {}),
            });
        },
        onUsage: (providerTurnId: string | null, usage: NonNullable<IAssistantTurn['usage']>) => {
            if (session.turn && currentTurn(providerTurnId)) {
                setTurn(session, {
                    ...session.turn,
                    usage,
                });
            }
        },
        onApiRetry: (providerTurnId: string | null, retry: NonNullable<IAssistantTurn['retry']>) => {
            if (session.turn && currentTurn(providerTurnId)) {
                setTurn(session, {
                    ...session.turn,
                    retry,
                });
            }
        },
        onAssistantMessage: (providerTurnId: string | null, messageId: string, text: string) => {
            const turnId = currentTurn(providerTurnId);
            if (!turnId) {
                return;
            }
            if (session.turn?.retry) {
                setTurn(session, { ...session.turn, retry: null });
            }
            reasoningItemId = null;
            const existing = session.items.find((candidate) => candidate.id === messageId);
            upsertItem(session, {
                id: messageId,
                kind: 'assistant',
                turnId,
                createdAt: existing?.createdAt ?? nowIso(),
                text,
                status: 'completed',
                completedAt: existing?.completedAt ?? nowIso(),
            });
        },
        onTurnCompleted: (providerTurnId: string | null) => {
            if (currentTurn(providerTurnId)) {
                finishTurn(session, 'done');
            }
        },
        onError: (providerTurnId: string | null, error: unknown) => {
            const message = createAssistantErrorEnvelope(error).message;
            if (isClaudeAuthErrorMessage(message)) {
                const entry = instances.get(session.instanceId);
                if (entry) {
                    const useCliGuidance = !entry.status.customEndpoint;
                    const configuredBinary = entry.config.binaryPath?.trim() ? entry.status.binaryPath : null;
                    updateStatus(
                        entry,
                        {
                            state: 'error',
                            auth: 'unauthenticated',
                            message: useCliGuidance ? claudeSignInMessage(claudeConfigDir, configuredBinary) : message,
                        },
                        { trustedMessage: useCliGuidance },
                    );
                }
            }
            if (currentTurn(providerTurnId)) {
                finishTurn(session, 'failed', error);
            } else if (!isTurnActive(session)) {
                addSystemItem(session, error, null);
                save(session);
            }
        },
    };
}

function piCallbacks(session: IChatSession): IPiChatCallbacks {
    const matchesTurn = (turnId: string | null) =>
        isTurnActive(session) && (turnId === null || session.turn?.id === turnId) ? (session.turn?.id ?? null) : null;
    return {
        onReasoningDelta: (turnId, itemId, delta) => {
            if (!matchesTurn(turnId) || !delta) {
                return;
            }
            setPhase(session, 'thinking');
            appendToItem(
                session,
                {
                    id: itemId,
                    kind: 'reasoning',
                    turnId,
                },
                delta,
            );
        },
        onReasoningComplete: (turnId, itemId, text) => {
            if (!matchesTurn(turnId)) {
                return;
            }
            const existing = session.items.find((candidate) => candidate.id === itemId);
            upsertItem(session, {
                id: itemId,
                kind: 'reasoning',
                turnId,
                createdAt: existing?.createdAt ?? nowIso(),
                text,
                status: 'completed',
                completedAt: existing?.completedAt ?? nowIso(),
            });
        },
        onAssistantDelta: (turnId, itemId, delta) => {
            if (!matchesTurn(turnId) || !delta) {
                return;
            }
            setPhase(session, 'streaming');
            appendToItem(
                session,
                {
                    id: itemId,
                    kind: 'assistant',
                    turnId,
                },
                delta,
            );
        },
        onAssistantComplete: (turnId, itemId, text) => {
            if (!matchesTurn(turnId)) {
                return;
            }
            const existing = session.items.find((candidate) => candidate.id === itemId);
            upsertItem(session, {
                id: itemId,
                kind: 'assistant',
                turnId,
                createdAt: existing?.createdAt ?? nowIso(),
                text,
                status: 'completed',
                completedAt: existing?.completedAt ?? nowIso(),
            });
        },
        onToolActivity: (turnId, activity) => {
            if (!matchesTurn(turnId)) {
                return;
            }
            setPhase(session, activity.phase === 'running' ? 'tool-running' : 'thinking');
            const itemId = `${turnId}:tool:${activity.toolId}`;
            const existing = session.items.find((candidate) => candidate.id === itemId);
            const toolDetail = activity.detail ?? existing?.toolDetail;
            upsertItem(session, {
                id: itemId,
                kind: 'tool',
                turnId,
                createdAt: existing?.createdAt ?? nowIso(),
                text: '',
                toolName: activity.name,
                ...(toolDetail ? { toolDetail } : {}),
                status: activity.phase === 'running' ? 'streaming' : activity.phase,
                ...(activity.phase !== 'running' ? { completedAt: nowIso() } : {}),
            });
        },
        onUsage: (turnId, usage) => {
            if (session.turn && matchesTurn(turnId)) {
                setTurn(session, {
                    ...session.turn,
                    usage,
                });
            }
        },
        onTurnCompleted: (turnId) => {
            if (matchesTurn(turnId)) {
                finishTurn(session, 'done');
            }
        },
        onError: (turnId, error) => {
            if (matchesTurn(turnId)) {
                finishTurn(session, 'failed', error);
            } else if (!isTurnActive(session)) {
                addSystemItem(session, error, null);
                save(session);
            }
        },
    };
}

function resolveSelection(requested: IAssistantSelection | undefined): IAssistantSelection | null {
    const enabled = [...instances.values()].filter((entry) => entry.config.enabled);
    const hasUsableModels = (entry: IInstanceEntry) =>
        entry.status.models.length === 0 || visibleModelsOf(entry.status.models, entry.config.hiddenModels).length > 0;
    const entry =
        (requested && enabled.find((candidate) => candidate.config.id === requested.instanceId)) ??
        enabled.find(hasUsableModels) ??
        enabled[0];
    if (!entry) {
        return null;
    }
    const { models } = entry.status;
    const visibleModels = visibleModelsOf(models, entry.config.hiddenModels);
    if (models.length > 0 && visibleModels.length === 0) {
        return {
            instanceId: entry.config.id,
            model: '',
            effort: requested?.effort ?? ASSISTANT_DEFAULT_EFFORT,
            speedMode: 'standard',
        };
    }
    const model =
        requested && requested.instanceId === entry.config.id && visibleModels.some((candidate) => candidate.id === requested.model)
            ? requested.model
            : (entry.status.defaultModel ?? visibleModels[0]?.id ?? '');
    const option = visibleModels.find((candidate) => candidate.id === model);
    const efforts = option?.reasoningEfforts?.map((effort) => effort.id) ?? [];
    const requestedEffort = requested?.effort ?? ASSISTANT_DEFAULT_EFFORT;
    const effort =
        efforts.length === 0 || efforts.includes(requestedEffort)
            ? requestedEffort
            : (option?.defaultReasoningEffort ??
              option?.reasoningEfforts?.find((effort) => effort.isDefault)?.id ??
              efforts[0] ??
              ASSISTANT_DEFAULT_EFFORT);
    return {
        instanceId: entry.config.id,
        model,
        effort,
        speedMode: requested?.speedMode ?? 'standard',
    };
}

// Adapted from T3 Code codexModelOptions.ts (0b6f482dc5), MIT.
function codexServiceTier(entry: IInstanceEntry, selection: IAssistantSelection) {
    if (selection.speedMode !== 'fast') {
        return null;
    }
    const tiers = entry.status.models.find((model) => model.id === selection.model)?.serviceTiers ?? [];
    return tiers.find((tier) => tier.id === 'priority' || tier.id === 'fast')?.id ?? null;
}

// ---------------------------------------------------------------------------
// Public operations
// ---------------------------------------------------------------------------

async function buildState(
    scope: IAgentAssistantChatScope | null | undefined,
    requested: IAssistantSelection | undefined,
    windowId: number | null = null,
): Promise<IAssistantState> {
    const selection = resolveSelection(requested);
    const resolved = scope && selection ? await resolveSessionForScope(scope, selection.instanceId, windowId) : null;
    return {
        supported: true,
        enabled: true,
        instances: instanceStatuses(),
        selection,
        chat: resolved?.session
            ? chatOf(resolved.session)
            : scope && selection
              ? {
                    sessionKey: resolved?.sessionKey ?? assistantSessionKey(selection.instanceId, scope.key),
                    scope,
                    instanceId: selection.instanceId,
                    model: selection.model,
                    items: [],
                    turn: null,
                }
              : null,
    };
}

function disabledState(): IAssistantState {
    return {
        supported: true,
        enabled: false,
        instances: instanceStatuses(),
        selection: null,
        chat: null,
    };
}

// Saved configurations and finished setup discovery reach open panels here.
onAssistantInstancesChanged(() => {
    void isAssistantEnabled().then(async (enabled) => {
        if (!enabled) {
            return;
        }
        await syncInstances();
        for (const entry of instances.values()) {
            startProbe(entry);
        }
        publishInstances();
    });
});

/**
 * Returns the configured instances and cached statuses at once. Each enabled
 * instance's metadata probe runs in the background and publishes its result.
 */
export async function getAgentAssistantState(
    request?: IAssistantStateRequest,
    options?: IAgentAssistantWindowContext,
): Promise<IAssistantState> {
    if (!(await isAssistantEnabled())) {
        await shutdownAgentAssistant();
        return disabledState();
    }
    await syncInstances();
    for (const entry of instances.values()) {
        if (entry.config.enabled) {
            startProbe(entry, request?.probe === true);
        } else if (entry.status.state !== 'disabled') {
            updateStatus(entry, { state: 'disabled' });
        }
    }
    return buildState(request?.scope, request?.selection, options?.windowId ?? null);
}

function errorResult(state: IAssistantState, message: unknown): IAssistantOperationResult {
    return {
        ok: false,
        state,
        error: createAssistantErrorEnvelope(message),
    };
}

/**
 * Stops the session's running turn and returns once it has ended, so a late
 * completion of the old turn cannot end the next one. A provider that does
 * not confirm in time is treated as stopped.
 */
async function interruptActiveTurn(session: IChatSession) {
    if (!session.turn || !isTurnActive(session)) {
        return;
    }
    const turnId = session.turn.id;
    const stillOwns = () => session.turn?.id === turnId && isTurnActive(session);
    const codexTurn =
        session.driver === 'codex' && session.codex && session.providerThreadId && session.providerTurnId
            ? {
                  runtime: session.codex,
                  threadId: session.providerThreadId,
                  providerTurnId: session.providerTurnId,
              }
            : null;
    const claude = session.driver === 'claude' ? session.claude : null;
    const pi = session.driver === 'pi' ? session.pi : null;
    setPhase(session, 'interrupting');
    if (!codexTurn && !claude && !pi) {
        // Still starting: the start sees the turn has ended and submits nothing.
        finishTurn(session, 'cancelled');
        return;
    }
    const settled = new Promise<void>((resolve) => session.settleWaiters.push(resolve));
    const request = codexTurn
        ? codexTurn.runtime.interrupt(codexTurn.threadId, codexTurn.providerTurnId)
        : pi
          ? pi.interrupt().then(() => {
                if (pi.isClosed() && session.pi === pi) {
                    session.pi = null;
                }
                if (stillOwns()) {
                    finishTurn(session, 'cancelled');
                }
            })
          : claude?.interrupt();
    try {
        // One deadline for the request and the provider's terminal event.
        await waitForBoundedOperation(Promise.all([request, settled]), {
            timeoutMs: 12_000,
            timeoutError: () => new Error('Assistant interrupt timed out.'),
        });
    } catch (error) {
        if (!stillOwns()) {
            return;
        }
        // An unconfirmed stop ends only this chat's provider process before its
        // document grant is released, leaving other tabs' turns untouched.
        logger.warn('Assistant interrupt was not confirmed; stopping the provider', {
            error: sanitizeAssistantProviderText(getErrorMessage(error)),
        });
        if (codexTurn) {
            await codexTurn.runtime.shutdown().catch(() => undefined);
            if (session.codex === codexTurn.runtime) {
                session.codex = null;
            }
            revokeSessionMcpToken(session);
        } else if (claude) {
            await claude.retire('after an unconfirmed interrupt');
            if (session.claude === claude) {
                session.claude = null;
            }
            revokeSessionMcpToken(session);
        } else if (pi) {
            await pi.retire('after an unconfirmed interrupt');
            if (session.pi === pi) {
                session.pi = null;
            }
            revokeSessionMcpToken(session);
        }
    }
    // A stop that finishes after its turn ended must not touch a newer turn.
    if (stillOwns()) {
        finishTurn(session, 'cancelled');
    }
}

/** Thrown when the turn a start belongs to has already ended (stopped or replaced). */
class TurnEndedError extends Error {}

async function startCodexTurn(
    session: IChatSession,
    entry: IInstanceEntry,
    selection: IAssistantSelection,
    text: string,
    attachments: IAgentAssistantImageAttachment[],
    owns: () => boolean,
) {
    if (!entry.codex) {
        throw new Error(te('dialogs.agentAssistant.instanceNotAvailable'));
    }
    session.codex ??= new CodexInstanceRuntime({
        resolveContext: () => resolveAssistantLaunchContext(entry.config.id, binaryResolvers),
        cwd: assistantCwd,
        embeddedMcp: () => embeddedMcpForSession(session),
        initialUserTools: entry.codex.getCachedUserTools?.() ?? null,
    });
    const runtime = session.codex;
    // A thread from another home (such as EVB's former private Codex home)
    // fails to resume, and the runtime starts a fresh one.
    const opened = await runtime.openThread(session.providerThreadId, selection.model, codexListener(session));
    if (!owns()) {
        throw new TurnEndedError();
    }
    if (session.items.some((item) => item.kind === 'assistant') && !opened.resumed) {
        addSystemNotice(session, te('dialogs.agentAssistant.freshContext', { provider: 'Codex' }));
    }
    session.providerThreadId = opened.threadId;
    let providerTurnId: string;
    try {
        providerTurnId = await runtime.startTurn({
            threadId: opened.threadId,
            text,
            attachments,
            model: selection.model,
            effort: entry.status.models
                .find((model) => model.id === selection.model)
                ?.reasoningEfforts?.some((option) => option.id === selection.effort)
                ? selection.effort
                : undefined,
            serviceTier: codexServiceTier(entry, selection),
        });
    } catch (error) {
        // A start without a reply may still be running in Codex; only stopping
        // this chat's process makes it safe to release its document grant.
        if (isCodexAppServerRequestTimeoutError(error)) {
            await runtime.shutdown().catch(() => undefined);
            if (session.codex === runtime) {
                session.codex = null;
            }
            revokeSessionMcpToken(session);
        }
        throw error;
    }
    if (!owns()) {
        // Accepted after the turn was stopped or replaced: end only this chat's process.
        await runtime.shutdown().catch(() => undefined);
        if (session.codex === runtime) {
            session.codex = null;
        }
        revokeSessionMcpToken(session);
        throw new TurnEndedError();
    }
    session.providerTurnId = providerTurnId;
    setPhase(session, 'thinking');
}

function addSystemNotice(session: IChatSession, text: string) {
    upsertItem(session, {
        id: randomUUID(),
        kind: 'system',
        turnId: session.turn?.id ?? null,
        createdAt: nowIso(),
        text,
        status: 'completed',
    });
}

async function startClaudeTurn(
    session: IChatSession,
    entry: IInstanceEntry,
    selection: IAssistantSelection,
    text: string,
    attachments: IAgentAssistantImageAttachment[],
    owns: () => boolean,
) {
    const context = await resolveAssistantLaunchContext(entry.config.id, binaryResolvers);
    if (!context.binaryPath) {
        throw new Error(te('dialogs.agentAssistant.claudeMissing'));
    }
    if (
        session.claude &&
        !(await session.claude.prepareForSettings(selection.model, selection.effort, selection.speedMode, entry.status.models))
    ) {
        session.claude = null;
    }
    if (!session.claude) {
        const { ClaudeAgentAssistantSession, hasClaudeSessionTranscript } =
            await import('@electron/features/agent/claudeAgentSdkAssistant');
        const mcp = await embeddedMcpForSession(session);
        const resumable = session.providerThreadId !== null && (await hasClaudeSessionTranscript(context.env, session.providerThreadId));
        if (!resumable && session.items.some((item) => item.kind === 'assistant')) {
            addSystemNotice(session, te('dialogs.agentAssistant.freshContext', { provider: 'Claude' }));
        }
        const claude = new ClaudeAgentAssistantSession({
            cwd: await assistantCwd(),
            model: selection.model,
            effort: selection.effort,
            speedMode: selection.speedMode,
            resumeSessionId: resumable ? session.providerThreadId : null,
            mcpServerName: ASSISTANT_MCP_SERVER_NAME,
            mcpServerUrl: mcp.url,
            mcpToken: mcp.token,
            executablePath: context.binaryPath,
            modelOptions: entry.status.models,
            env: context.env,
            extraArgs: context.claudeExtraArgs,
            callbacks: {
                ...claudeCallbacks(session, context.env.CLAUDE_CONFIG_DIR),
                onInitialized: (info) => {
                    if (info.sessionId) {
                        session.providerThreadId = info.sessionId;
                        save(session);
                    }
                },
            },
        });
        session.claude = claude;
    }
    if (!owns()) {
        throw new TurnEndedError();
    }
    const claude = session.claude;
    try {
        await claude.sendMessage(text, attachments, selection.model);
    } catch (error) {
        await claude.retire('after a failed send');
        if (session.claude === claude) {
            session.claude = null;
        }
        throw error;
    }
    if (!owns()) {
        await claude.retire('after its turn ended during startup');
        if (session.claude === claude) {
            session.claude = null;
        }
        throw new TurnEndedError();
    }
}

async function startPiTurn(
    session: IChatSession,
    entry: IInstanceEntry,
    selection: IAssistantSelection,
    turnId: string,
    text: string,
    attachments: IAgentAssistantImageAttachment[],
    owns: () => boolean,
) {
    const context = await resolveAssistantLaunchContext(entry.config.id, binaryResolvers);
    if (!context.binaryPath) {
        throw new Error(te('dialogs.agentAssistant.piMissing'));
    }
    if (!owns()) {
        throw new TurnEndedError();
    }
    if (session.pi?.isClosed()) {
        session.pi = null;
    }
    let created = false;
    if (!session.pi) {
        const [{ PiAssistantSession }, mcp, cwd] = await Promise.all([
            import('@electron/features/agent/piInstanceRuntime'),
            embeddedMcpForSession(session),
            assistantCwd(),
        ]);
        if (!owns()) {
            throw new TurnEndedError();
        }
        if (session.items.some((item) => item.kind === 'assistant')) {
            addSystemNotice(session, te('dialogs.agentAssistant.freshContext', { provider: ASSISTANT_DRIVER_LABELS.pi }));
        }
        session.pi = new PiAssistantSession({
            cwd,
            executablePath: context.binaryPath,
            launchArgs: context.launchArgs,
            env: context.env,
            mcpServerUrl: mcp.url,
            mcpToken: mcp.token,
            callbacks: piCallbacks(session),
        });
        created = true;
    }
    const pi = session.pi;
    try {
        await pi.sendMessage(turnId, text, attachments, selection.model, selection.effort, entry.status.models);
    } catch (error) {
        await pi.retire('after a failed send');
        if (session.pi === pi) {
            session.pi = null;
        }
        throw error;
    }
    if (!owns()) {
        if (session.turn?.id === turnId && session.turn.phase === 'done') {
            return;
        }
        if (created || pi.isClosed() || instances.get(entry.config.id) !== entry) {
            await pi.retire('after its turn ended during startup');
            if (session.pi === pi) {
                session.pi = null;
            }
        }
        throw new TurnEndedError();
    }
    if (session.turn?.id === turnId && session.turn.phase === 'queued') {
        setPhase(session, 'thinking');
    }
}

/**
 * Sends one message. Operations on the same tab serialize so steering stops
 * the tab's own running turn cleanly; distinct tabs run concurrently with
 * independent provider runtimes and scoped MCP credentials.
 */
export function sendAgentAssistantMessage(
    request: IAssistantSendRequest,
    options: IAgentAssistantSendOptions,
): Promise<IAssistantOperationResult> {
    const queueKey = tabAdmissionKey(parseTabId(request.scope.tabId), options.windowId ?? null, request.scope.key);
    return runTabAdmission(queueKey, () => sendAdmitted(request, options));
}

async function sendAdmitted(request: IAssistantSendRequest, options: IAgentAssistantSendOptions): Promise<IAssistantOperationResult> {
    const windowId = options.windowId ?? null;
    if (!(await isAssistantEnabled())) {
        await shutdownAgentAssistant();
        return errorResult(disabledState(), te('dialogs.agentAssistant.disabledMessage'));
    }
    await syncInstances();
    const entry = instances.get(request.selection.instanceId);
    const fallbackState = () => buildState(request.scope, request.selection, windowId);
    if (!entry || !entry.config.enabled) {
        return errorResult(await fallbackState(), te('dialogs.agentAssistant.instanceUnavailable'));
    }
    startProbe(entry, entry.status.models.length === 0);
    await activeProbes.get(entry)?.done;
    if (isWindowGone(windowId)) {
        return errorResult(await buildState(null, undefined, null), te('dialogs.agentAssistant.instanceUnavailable'));
    }
    if (instances.get(entry.config.id) !== entry || !entry.config.enabled) {
        return errorResult(await fallbackState(), te('dialogs.agentAssistant.instanceUnavailable'));
    }
    const selection = resolveSelection(request.selection) ?? request.selection;
    const visibleModels = visibleModelsOf(entry.status.models, entry.config.hiddenModels);
    if (entry.status.models.length > 0 && (!selection.model || !visibleModels.some((model) => model.id === selection.model))) {
        return errorResult(await fallbackState(), te('dialogs.agentAssistant.modelListEmpty'));
    }
    let normalized: ReturnType<typeof normalizeOutgoingMessageRequest>;
    try {
        normalized = normalizeOutgoingMessageRequest(request);
    } catch (error) {
        return errorResult(await fallbackState(), getErrorMessage(error));
    }
    const presetInstructions = resolveAssistantPresetInstructions(request.presetId);
    const modelText = presetInstructions
        ? normalized.text
            ? `${normalized.text}\n\n${presetInstructions}`
            : presetInstructions
        : normalized.text;
    if (!normalized.text && normalized.attachments.length === 0 && !presetInstructions) {
        return errorResult(await fallbackState(), te('dialogs.agentAssistant.emptyMessage'));
    }
    const session = await openSession(request.scope, entry, selection, windowId);
    if (!session || isWindowGone(windowId)) {
        if (session) {
            await releaseReplacedSession(session);
        }
        return errorResult(await buildState(null, undefined, null), te('dialogs.agentAssistant.instanceUnavailable'));
    }
    const tabId = parseTabId(request.scope.tabId);
    if (tabId !== null) {
        const otherActiveOnSameTab = [...sessions.values()].filter(
            (candidate) =>
                candidate !== session && candidate.ownerTabId === tabId && candidate.ownerWindowId === windowId && isTurnActive(candidate),
        );
        await Promise.all(otherActiveOnSameTab.map((candidate) => interruptActiveTurn(candidate)));
    }
    await interruptActiveTurn(session);
    if (isWindowGone(windowId)) {
        await releaseReplacedSession(session);
        return errorResult(await buildState(null, undefined, null), te('dialogs.agentAssistant.instanceUnavailable'));
    }
    session.model = selection.model;
    session.effort = selection.effort;
    session.speedMode = selection.speedMode;
    session.lastAccessedAtMs = Date.now();
    const turnId = randomUUID();
    upsertItem(session, {
        id: randomUUID(),
        kind: 'user',
        turnId,
        createdAt: nowIso(),
        text: normalized.text,
        status: 'completed',
        ...(normalized.attachments.length > 0 ? { attachments: normalized.attachments } : {}),
    });
    setTurn(session, {
        id: turnId,
        phase: 'queued',
        startedAtMs: Date.now(),
        usage: null,
    });
    const owns = () => session.turn?.id === turnId && isTurnActive(session);
    try {
        if (!visibleModelsOf(entry.status.models, entry.config.hiddenModels).some((model) => model.id === selection.model)) {
            throw new Error(entry.status.message ?? te('dialogs.agentAssistant.modelListEmpty'));
        }
        session.binding = createBinding(session, windowId ?? -1);
        setActiveAssistantMcpSessionScope(session.binding);
        if (entry.config.driver === 'codex') {
            await startCodexTurn(session, entry, selection, modelText, normalized.attachments, owns);
        } else if (entry.config.driver === 'pi') {
            await startPiTurn(session, entry, selection, turnId, modelText, normalized.attachments, owns);
        } else {
            await startClaudeTurn(session, entry, selection, modelText, normalized.attachments, owns);
        }
        save(session);
        return {
            ok: true,
            state: await buildState(request.scope, selection, windowId),
        };
    } catch (error) {
        if (error instanceof TurnEndedError || !owns()) {
            // Stopped or replaced while starting; the stop already settled the turn.
            return {
                ok: true,
                state: await buildState(request.scope, selection, windowId),
            };
        }
        const message = createAssistantErrorEnvelope(error).message;
        finishTurn(session, 'failed', error);
        if (entry.status.state === 'ready' || entry.status.state === 'checking' || entry.status.state === 'warning') {
            updateStatus(entry, {
                state: 'error',
                message,
            });
        }
        return errorResult(await buildState(request.scope, selection, windowId), error);
    }
}

export async function interruptAgentAssistant(request: IAssistantChatRequest, options?: IAgentAssistantWindowContext) {
    const windowId = options?.windowId ?? null;
    const { session } = await resolveSessionForScope(request.scope, request.instanceId, windowId);
    if (session) {
        await interruptActiveTurn(session);
    }
    return buildState(
        request.scope,
        session
            ? {
                  instanceId: session.instanceId,
                  model: session.model,
                  effort: session.effort,
                  speedMode: session.speedMode,
              }
            : undefined,
        windowId,
    );
}

export async function resetAgentAssistantChat(request: IAssistantChatRequest, options?: IAgentAssistantWindowContext) {
    const windowId = options?.windowId ?? null;
    const queueKey = tabAdmissionKey(parseTabId(request.scope.tabId), windowId, request.scope.key);
    return runTabAdmission(queueKey, async () => {
        const { session } = await resolveSessionForScope(request.scope, request.instanceId, windowId);
        if (session) {
            const eventTargetWindow = session.ownerWindowId;
            const eventTargetTab = session.ownerTabId;
            sessions.delete(session.key);
            await interruptActiveTurn(session);
            await retireSessionRuntimes(session, 'after a chat reset');
            if (session.persisted) {
                persistence.archiveSession(session.key, 'reset');
            }
            detachSessionOwnership(session);
            const emptyEvent = {
                type: 'chat' as const,
                ...(eventTargetTab ? { tabId: eventTargetTab } : {}),
                chat: {
                    sessionKey: session.key,
                    scope: request.scope,
                    instanceId: session.instanceId,
                    model: session.model,
                    items: [],
                    turn: null,
                },
            };
            if (eventTargetWindow !== null) {
                const target = getWindowByIdFromRegistry(eventTargetWindow);
                if (target) {
                    publishToWindows([target], emptyEvent);
                }
            } else {
                publish(emptyEvent);
            }
        }
        return buildState(
            request.scope,
            session
                ? {
                      instanceId: session.instanceId,
                      model: session.model,
                      effort: session.effort,
                      speedMode: session.speedMode,
                  }
                : undefined,
            windowId,
        );
    });
}

async function disposeSessionsForOwnerFilter(predicate: (session: IChatSession) => boolean, reason: string) {
    const matching = [...sessions.values()].filter(predicate);
    await Promise.all(
        matching.map(async (session) => {
            const expectedOwnerKey = session.ownerKey;
            if (isTurnActive(session)) {
                await interruptActiveTurn(session);
            }
            await retireSessionRuntimes(session, reason);
            await flushPendingSaveAsMigration(session, expectedOwnerKey);
            if (session.persisted) {
                save(session);
            } else if (expectedOwnerKey === null || session.ownerKey === expectedOwnerKey) {
                sessions.delete(session.key);
            }
            detachSessionOwnership(session, expectedOwnerKey);
        }),
    );
}

export async function disposeAgentAssistantTab(
    request: IAssistantDisposeTabRequest,
    options?: IAgentAssistantWindowContext,
): Promise<IAssistantDisposeTabResult> {
    const windowId = options?.windowId ?? null;
    const queueKey = tabAdmissionKey(request.tabId, windowId, request.tabId);
    await runTabAdmission(queueKey, () =>
        disposeSessionsForOwnerFilter(
            (session) => session.ownerTabId === request.tabId && (windowId === null || session.ownerWindowId === windowId),
            'after its tab closed',
        ),
    );
    return { ok: true };
}

async function disposeWindowSessions(windowId: number) {
    await disposeSessionsForOwnerFilter((session) => session.ownerWindowId === windowId, 'after its window closed');
}

/** Retires the current instances before releasing their document grants. */
export async function shutdownAgentAssistant() {
    const retiring = [...instances.values()];
    instances.clear();
    // A configuration sync may already be retiring an entry outside the instance map.
    const probes = [...activeProbes.values()];
    for (const probe of probes) {
        probe.controller.abort();
    }
    const allSessions = [...sessions.values()];
    // Processes stop before any turn ends, because ending a turn releases the document grant.
    await Promise.all([
        ...retiring.map((entry) => retireInstance(entry)),
        ...allSessions.map((session) => retireSessionRuntimes(session, 'after assistant shutdown')),
        ...probes.map((probe) => probe.done),
    ]);
    for (const session of allSessions) {
        detachSessionOwnership(session);
        if (isTurnActive(session)) {
            finishTurn(session, 'cancelled');
        }
    }
    sessionKeyByOwner.clear();
    ownerByBaseKey.clear();
    clearAssistantMcpSessionScope();
    await shutdownEmbeddedMcpServer().catch(() => undefined);
}

export async function preserveAssistantStateForShutdown() {
    for (const session of sessions.values()) {
        save(session);
    }
    await persistence.flush();
}
