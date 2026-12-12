import { sanitizeAssistantProviderText } from '@electron/features/agent/assistantErrorEnvelope';
import { chmod, lstat, mkdir, readdir, readFile, symlink, unlink, writeFile } from 'node:fs/promises';
import { homedir } from 'node:os';
import { isAbsolute, join, resolve } from 'node:path';
import electron from 'electron';
import * as v from 'valibot';
import {
    ASSISTANT_DEFAULT_DRIVERS,
    ASSISTANT_DEFAULT_INSTANCE_IDS,
    ASSISTANT_DRIVER_LABELS,
    ASSISTANT_DRIVERS,
    ASSISTANT_INSTANCES_SCHEMA,
    deriveAvailableAssistantInstanceId,
    normalizeAssistantAccentColor,
    resolveAssistantInstanceDisplayName,
    type IAssistantCustomModel,
    type IAssistantInstanceConfig,
    type IAssistantInstancesResult,
} from '@contracts/assistant';
import { isRecord } from '@contracts/runtimeGuards';
import { atomicReplace, makeSiblingTempPath } from '@electron/utils/atomicReplace';
import { te } from '@electron/te';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { ASSISTANT_MODEL_CONFIG_DIR } from '@electron/features/agent/codexAssistantConfig';
import { defaultAssistantInstances } from '@electron/features/agent/assistantLocalSetups';
import { getAssistantShellEnvironment } from '@electron/features/agent/assistantShellEnvironment';
const logger = createLogger('assistant-instances');
const STORE_VERSION = 1;
// Entries a Codex shadow home keeps to itself: its own login, the lock that
// guards it, the account's model cache, and process-local scratch.
const SHADOW_PRIVATE_ENTRIES = new Set(['auth.json', 'auth.lock', 'models_cache.json', 'log', 'memories', 'tmp', '.DS_Store']);
// Host-session markers a Claude child must not inherit from a parent Claude.
const CLAUDE_HOST_ENV = [
    'CLAUDECODE',
    'CLAUDE_CODE_ENTRYPOINT',
    'CLAUDE_CODE_SESSION_ID',
    'CLAUDE_CODE_HOST_SESSION_ID',
    'CLAUDE_CODE_CHILD_SESSION',
    'CLAUDE_CODE_SESSION_ATTENDED',
    'CLAUDE_CODE_MESSAGING_SOCKET',
    'CLAUDE_CODE_MESSAGING_TOKEN',
    'CLAUDE_CODE_EXECPATH',
    'CLAUDE_CODE_DESKTOP_APP_VERSION',
    'CLAUDE_EFFORT',
    'CLAUDE_PID',
    'CLAUDE_AGENT_SDK_VERSION',
    'CLAUDE_CODE_SSE_PORT',
    'ELECTRON_RUN_AS_NODE',
];

interface IStoredEnvironmentEntry {
    name: string;
    secret: boolean;
    value?: string | undefined;
    encrypted?: string | undefined;
}

interface IStoredInstance extends Omit<IAssistantInstanceConfig, 'customized' | 'environment' | 'launchArgs' | 'launchArgsConfigured'> {
    environment?: IStoredEnvironmentEntry[] | undefined;
    launchArgs?: string | undefined;
    launchArgsEncrypted?: string | undefined;
}

interface IDerivedStoredInstance {
    stored: IStoredInstance;
    customized: boolean;
}

interface IStoredInstances {
    version: typeof STORE_VERSION;
    instances: IStoredInstance[];
}

/** Everything needed to start one instance's process. Never leaves main. */
export interface IAssistantLaunchContext {
    instance: IAssistantInstanceConfig;
    binaryPath: string | null;
    env: NodeJS.ProcessEnv;
    launchArgs: string[];
    /** Effective CODEX_HOME or CLAUDE_CONFIG_DIR; null means the CLI default. */
    homePath: string | null;
    /** Claude launch flags for the SDK's `extraArgs`; empty for Codex. */
    claudeExtraArgs: Record<string, string | null>;
}

// Claude flags that would undo EVB's tool, permission, MCP or prompt
// restrictions, or that the SDK itself owns.
const CLAUDE_RESERVED_FLAGS = new Set([
    'tools',
    'allowedtools',
    'allowed-tools',
    'disallowedtools',
    'disallowed-tools',
    'permission-mode',
    'permission-prompt-tool',
    'dangerously-skip-permissions',
    'allow-dangerously-skip-permissions',
    'mcp-config',
    'strict-mcp-config',
    'settings',
    'setting-sources',
    'add-dir',
    'system-prompt',
    'system-prompt-file',
    'append-system-prompt',
    'append-system-prompt-file',
    'plugin-dir',
    'agents',
    'resume',
    'continue',
    'session-id',
    'fork-session',
    'print',
    'output-format',
    'input-format',
    'model',
]);

/**
 * Turns Claude launch arguments into SDK `extraArgs` (`--flag value`,
 * `--flag=value` or a bare switch). Flags that would change EVB's
 * restrictions are refused rather than dropped.
 */
export function parseClaudeExtraArgs(tokens: readonly string[], label: string) {
    const extraArgs: Record<string, string | null> = {};
    for (let index = 0; index < tokens.length; index += 1) {
        const token = tokens[index] ?? '';
        if (!token.startsWith('--') || token.length === 2) {
            throw new Error(
                te('dialogs.agentAssistant.launchArgUnsupported', {
                    label,
                    argument: token,
                }),
            );
        }
        const [rawName = '', inlineValue] = token.slice(2).split(/=(.*)/su, 2);
        if (CLAUDE_RESERVED_FLAGS.has(rawName.toLowerCase())) {
            throw new Error(
                te('dialogs.agentAssistant.launchArgUnsupported', {
                    label,
                    argument: `--${rawName}`,
                }),
            );
        }
        if (inlineValue !== undefined) {
            extraArgs[rawName] = inlineValue;
            continue;
        }
        const next = tokens[index + 1];
        if (next !== undefined && !next.startsWith('--')) {
            extraArgs[rawName] = next;
            index += 1;
        } else {
            extraArgs[rawName] = null;
        }
    }
    return extraArgs;
}

function storePath() {
    return join(electron.app.getPath('userData'), ASSISTANT_MODEL_CONFIG_DIR, 'providers.json');
}

function canEncrypt() {
    return (
        electron.safeStorage.isEncryptionAvailable() &&
        (process.platform !== 'linux' || electron.safeStorage.getSelectedStorageBackend() !== 'basic_text')
    );
}

function encrypt(value: string) {
    if (!canEncrypt()) {
        throw new Error(te('dialogs.agentAssistant.secureStorageUnavailable'));
    }
    return electron.safeStorage.encryptString(value).toString('base64');
}

function decrypt(value: string) {
    return electron.safeStorage.decryptString(Buffer.from(value, 'base64'));
}

const storedEnvironmentEntrySchema = v.object({
    name: v.string(),
    secret: v.boolean(),
    value: v.optional(v.string()),
    encrypted: v.optional(v.string()),
});

const storedCustomModelSchema = v.object({
    slug: v.string(),
    name: v.optional(v.string()),
});

const storedInstanceSchema = v.object({
    id: v.string(),
    driver: v.picklist(ASSISTANT_DRIVERS),
    displayName: v.string(),
    accentColor: v.optional(v.string()),
    enabled: v.boolean(),
    binaryPath: v.optional(v.string()),
    homePath: v.optional(v.string()),
    shadowHomePath: v.optional(v.string()),
    launchArgs: v.optional(v.string()),
    launchArgsSecret: v.optional(v.boolean()),
    launchArgsEncrypted: v.optional(v.string()),
    environment: v.optional(v.array(storedEnvironmentEntrySchema)),
    customModels: v.optional(v.array(storedCustomModelSchema)),
    hiddenModels: v.optional(v.array(v.string())),
});

const storedInstancesSchema = v.object({
    version: v.literal(STORE_VERSION),
    instances: v.array(storedInstanceSchema),
});

async function readStore(): Promise<IStoredInstances | null> {
    let text: string;
    try {
        text = await readFile(storePath(), 'utf8');
    } catch (error) {
        if (isRecord(error) && error.code === 'ENOENT') {
            return null;
        }
        throw error;
    }
    const parsed = v.safeParse(storedInstancesSchema, JSON.parse(text) as unknown);
    if (!parsed.success) {
        throw new Error(te('dialogs.agentAssistant.storeUnsupported'));
    }
    return {
        version: parsed.output.version,
        instances: parsed.output.instances.map((instance): IStoredInstance => ({
            id: instance.id,
            driver: instance.driver,
            displayName: instance.displayName,
            enabled: instance.enabled,
            ...(instance.accentColor !== undefined ? { accentColor: instance.accentColor } : {}),
            ...(instance.binaryPath !== undefined ? { binaryPath: instance.binaryPath } : {}),
            ...(instance.homePath !== undefined ? { homePath: instance.homePath } : {}),
            ...(instance.shadowHomePath !== undefined ? { shadowHomePath: instance.shadowHomePath } : {}),
            ...(instance.launchArgs !== undefined ? { launchArgs: instance.launchArgs } : {}),
            ...(instance.launchArgsSecret !== undefined ? { launchArgsSecret: instance.launchArgsSecret } : {}),
            ...(instance.launchArgsEncrypted !== undefined ? { launchArgsEncrypted: instance.launchArgsEncrypted } : {}),
            ...(instance.environment !== undefined ? { environment: instance.environment } : {}),
            ...(instance.customModels !== undefined
                ? {
                      customModels: instance.customModels.map((model) => ({
                          slug: model.slug,
                          ...(model.name !== undefined ? { name: model.name } : {}),
                      })),
                  }
                : {}),
            ...(instance.hiddenModels !== undefined ? { hiddenModels: instance.hiddenModels } : {}),
        })),
    };
}

const PI_RESERVED_FLAGS = new Set([
    '--continue',
    '-c',
    '--export',
    '--fork',
    '--help',
    '-h',
    '--list-models',
    '--mode',
    '--no-session',
    '--print',
    '-p',
    '--resume',
    '-r',
    '--session',
    '--session-id',
    '--session-dir',
    '--agent-dir',
    '--version',
    '-v',
    '--tools',
    '-t',
    '--no-tools',
    '-nt',
    '--no-builtin-tools',
    '-nbt',
    '--exclude-tools',
    '-xt',
    '--extension',
    '-e',
    '--no-extensions',
    '-ne',
    '--mcp',
    '--no-mcp',
    '--tui-mode',
    '--',
    '--skill',
    '--no-skills',
    '-ns',
    '--prompt-template',
    '--no-prompt-templates',
    '-np',
    '--theme',
    '--use-theme',
    '--no-themes',
    '--no-context-files',
    '-nc',
    '--approve',
    '-a',
    '--no-approve',
    '-na',
    '--system-prompt',
    '--append-system-prompt',
    '--model',
    '--provider',
    '--thinking',
    '--offline',
]);

async function writeStore(store: IStoredInstances) {
    const path = storePath();
    await mkdir(join(electron.app.getPath('userData'), ASSISTANT_MODEL_CONFIG_DIR), {
        recursive: true,
        mode: 0o700,
    });
    const temporaryPath = makeSiblingTempPath(path);
    try {
        await writeFile(temporaryPath, `${JSON.stringify(store, null, 2)}\n`, {
            encoding: 'utf8',
            mode: 0o600,
        });
        await atomicReplace(temporaryPath, path);
        await chmod(path, 0o600);
    } catch (error) {
        await unlink(temporaryPath).catch(() => undefined);
        throw error;
    }
}

function redact(stored: IStoredInstance, customized: boolean): IAssistantInstanceConfig {
    const { environment, launchArgsEncrypted, launchArgs, ...rest } = stored;
    return {
        ...rest,
        customized,
        ...(launchArgs !== undefined || launchArgsEncrypted !== undefined
            ? {
                  launchArgs: stored.launchArgsSecret ? '' : (launchArgs ?? ''),
                  launchArgsConfigured: true,
              }
            : {}),
        ...(environment
            ? {
                  environment: environment.map((entry) => ({
                      name: entry.name,
                      secret: entry.secret,
                      value: entry.secret ? '' : (entry.value ?? ''),
                      configured: entry.secret ? entry.encrypted !== undefined : undefined,
                  })),
              }
            : {}),
    };
}

let cachedStore: Promise<IStoredInstances | null> | null = null;

function loadStore() {
    cachedStore ??= readStore().catch((error: unknown) => {
        cachedStore = null;
        throw error;
    });
    return cachedStore;
}

function dedupeLegacyEnvironment(environment: readonly IStoredEnvironmentEntry[] | undefined): IStoredEnvironmentEntry[] | undefined {
    if (!environment?.length) {
        return undefined;
    }
    const caseInsensitive = process.platform === 'win32';
    const lastIndexByKey = new Map<string, number>();
    environment.forEach((entry, index) => {
        lastIndexByKey.set(caseInsensitive ? entry.name.toUpperCase() : entry.name, index);
    });
    if (lastIndexByKey.size === environment.length) {
        return [...environment];
    }
    return environment.filter((entry, index) => lastIndexByKey.get(caseInsensitive ? entry.name.toUpperCase() : entry.name) === index);
}

function normalizeHydratedInstance(instance: IStoredInstance, id: string): IStoredInstance {
    const environment = dedupeLegacyEnvironment(instance.environment);
    if (id === instance.id && environment?.length === instance.environment?.length) {
        return instance;
    }
    const { environment: _prevEnv, ...rest } = instance;
    return {
        ...rest,
        id,
        ...(environment?.length ? { environment } : {}),
    };
}

/**
 * Derives the effective provider instances in T3 Code order: each built-in
 * driver's default slot (`codex`, `claude`) followed by that driver's explicit
 * custom instances. Untouched default slots are synthesized without writing to
 * `providers.json`; disabling or customizing a default slot persists an
 * explicit override, and removing it reverts to the default slot.
 * Adapted from T3 Code ProviderInstanceRegistryHydration.ts &
 * ProviderSettingsPanel.tsx (1feecb3713), MIT.
 */
function deriveStoredInstances(explicit: readonly IStoredInstance[]): IDerivedStoredInstance[] {
    const reservedIds = new Set<string>(Object.values(ASSISTANT_DEFAULT_INSTANCE_IDS));
    const usedIds = new Set<string>(reservedIds);
    for (const instance of explicit) {
        if (!reservedIds.has(instance.id)) {
            usedIds.add(instance.id);
        }
    }
    const derived: IDerivedStoredInstance[] = [];
    for (const driver of ASSISTANT_DRIVERS) {
        const defaultId = (ASSISTANT_DEFAULT_DRIVERS as readonly string[]).includes(driver)
            ? ASSISTANT_DEFAULT_INSTANCE_IDS[driver as keyof typeof ASSISTANT_DEFAULT_INSTANCE_IDS]
            : null;
        const explicitDefault = defaultId
            ? explicit.find((instance) => instance.id === defaultId && instance.driver === driver)
            : undefined;
        if (explicitDefault) {
            derived.push({
                stored: normalizeHydratedInstance(explicitDefault, explicitDefault.id),
                customized: true,
            });
        } else if (defaultId) {
            derived.push({
                stored: {
                    id: defaultId,
                    driver,
                    displayName: ASSISTANT_DRIVER_LABELS[driver],
                    enabled: true,
                },
                customized: false,
            });
        }
        for (const instance of explicit) {
            if (instance.driver !== driver || instance === explicitDefault) {
                continue;
            }
            // Legacy stores could hold a record under another driver's reserved default ID.
            // Normalize its derived ID so it never duplicates or occupies the wrong default slot.
            const normalizedId = reservedIds.has(instance.id)
                ? deriveAvailableAssistantInstanceId(driver, instance.displayName || instance.id, usedIds) ||
                  deriveAvailableAssistantInstanceId(driver, 'legacy', usedIds)
                : instance.id;
            usedIds.add(normalizedId);
            derived.push({
                stored: normalizeHydratedInstance(instance, normalizedId),
                customized: true,
            });
        }
    }
    return derived;
}

async function getDerivedStoredInstances(): Promise<IDerivedStoredInstance[]> {
    const store = await loadStore();
    return deriveStoredInstances(store?.instances ?? []);
}

/** The configured instances for the renderer: secrets are never included. */
export async function getAssistantInstanceConfigs(): Promise<IAssistantInstanceConfig[]> {
    return (await getDerivedStoredInstances()).map(({ stored, customized }) => redact(stored, customized));
}

function normalizeCustomModels(models: readonly IAssistantCustomModel[] | undefined) {
    if (!models?.length) {
        return undefined;
    }
    const seen = new Set<string>();
    const normalized: IAssistantCustomModel[] = [];
    for (const model of models) {
        const slug = model.slug.trim();
        if (!slug || seen.has(slug)) {
            continue;
        }
        seen.add(slug);
        const name = model.name?.trim();
        normalized.push({
            slug,
            ...(name && name !== slug ? { name } : {}),
        });
    }
    return normalized.length ? normalized : undefined;
}

function normalizeHiddenModels(models: readonly string[] | undefined) {
    if (!models?.length) {
        return undefined;
    }
    const unique = [...new Set(models.map((model) => model.trim()).filter(Boolean))];
    return unique.length ? unique : undefined;
}

function storeInstance(next: IAssistantInstanceConfig, previous: IStoredInstance | undefined): IStoredInstance {
    const {
        customized: _customized,
        environment,
        launchArgs,
        launchArgsConfigured: _launchArgsConfigured,
        accentColor,
        binaryPath,
        homePath,
        shadowHomePath,
        customModels,
        hiddenModels,
        ...rest
    } = next;
    const normalizedAccent = normalizeAssistantAccentColor(accentColor);
    const trimmedBinary = binaryPath?.trim();
    const trimmedHome = homePath?.trim();
    const trimmedShadow = shadowHomePath?.trim();
    const normalizedCustomModels = normalizeCustomModels(customModels);
    const normalizedHiddenModels = normalizeHiddenModels(hiddenModels);
    const stored: IStoredInstance = {
        ...rest,
        ...(normalizedAccent ? { accentColor: normalizedAccent } : {}),
        ...(trimmedBinary ? { binaryPath: trimmedBinary } : {}),
        ...(trimmedHome ? { homePath: trimmedHome } : {}),
        ...(trimmedShadow ? { shadowHomePath: trimmedShadow } : {}),
        ...(normalizedCustomModels ? { customModels: normalizedCustomModels } : {}),
        ...(normalizedHiddenModels ? { hiddenModels: normalizedHiddenModels } : {}),
    };
    if (launchArgs !== undefined) {
        if (next.launchArgsSecret) {
            if (launchArgs.length > 0) {
                stored.launchArgsEncrypted = encrypt(launchArgs);
            } else if (previous?.launchArgsEncrypted) {
                stored.launchArgsEncrypted = previous.launchArgsEncrypted;
            } else if (previous?.launchArgs) {
                stored.launchArgsEncrypted = encrypt(previous.launchArgs);
            }
        } else if (previous?.launchArgsEncrypted && next.launchArgsConfigured === true) {
            stored.launchArgsSecret = true;
            stored.launchArgsEncrypted = previous.launchArgsEncrypted;
        } else if (launchArgs.length > 0) {
            stored.launchArgs = launchArgs;
        }
    }
    if (environment?.length) {
        stored.environment = environment.map((entry): IStoredEnvironmentEntry => {
            if (!entry.secret) {
                return {
                    name: entry.name,
                    secret: false,
                    value: entry.value,
                };
            }
            if (entry.value.length > 0) {
                return {
                    name: entry.name,
                    secret: true,
                    encrypted: encrypt(entry.value),
                };
            }
            const kept = previous?.environment?.find((candidate) => candidate.name === entry.name);
            if (kept?.encrypted) {
                return {
                    name: entry.name,
                    secret: true,
                    encrypted: kept.encrypted,
                };
            }
            return {
                name: entry.name,
                secret: true,
                ...(kept?.value ? { encrypted: encrypt(kept.value) } : {}),
            };
        });
    }
    return stored;
}

type TInstancesListener = () => void;
const listeners = new Set<TInstancesListener>();

export function onAssistantInstancesChanged(listener: TInstancesListener) {
    listeners.add(listener);
    return () => listeners.delete(listener);
}

let saveQueue: Promise<unknown> = Promise.resolve();

export function saveAssistantInstanceConfigs(input: unknown): Promise<IAssistantInstancesResult> {
    const run = saveQueue.then(
        () => saveAssistantInstanceConfigsNow(input),
        () => saveAssistantInstanceConfigsNow(input),
    );
    saveQueue = run.catch(() => undefined);
    return run;
}

async function saveAssistantInstanceConfigsNow(input: unknown): Promise<IAssistantInstancesResult> {
    try {
        const next = v.parse(ASSISTANT_INSTANCES_SCHEMA, input);
        for (const instance of next) {
            if (instance.driver !== 'codex' && instance.shadowHomePath?.trim()) {
                throw new Error(te('dialogs.agentAssistant.shadowCodexOnly', { label: instance.displayName }));
            }
            if (instance.environment?.length && process.platform === 'win32') {
                const seen = new Set<string>();
                for (const entry of instance.environment) {
                    const key = entry.name.toUpperCase();
                    if (seen.has(key)) {
                        throw new Error(`Duplicate environment variable name: ${entry.name}`);
                    }
                    seen.add(key);
                }
            }
        }
        const existingStore = await loadStore();
        const previous = new Map(deriveStoredInstances(existingStore?.instances ?? []).map(({ stored }) => [stored.id, stored]));
        const store: IStoredInstances = {
            version: STORE_VERSION,
            instances: next.map((instance) => storeInstance(instance, previous.get(instance.id))),
        };
        await writeStore(store);
        cachedStore = Promise.resolve(store);
        for (const listener of listeners) {
            listener();
        }
        return {
            ok: true,
            instances: deriveStoredInstances(store.instances).map(({ stored, customized }) => redact(stored, customized)),
        };
    } catch (error) {
        return {
            ok: false,
            instances: await getAssistantInstanceConfigs().catch(() => defaultAssistantInstances()),
            error: getErrorMessage(error),
        };
    }
}

function expandHome(path: string) {
    const trimmed = path.trim();
    if (trimmed === '~') {
        return homedir();
    }
    if (trimmed.startsWith('~/') || trimmed.startsWith('~\\')) {
        return join(homedir(), trimmed.slice(2));
    }
    return trimmed;
}

/**
 * Adapted from T3 Code packages/shared/src/cliArgs.ts (0b6f482dc5), MIT.
 * Keep EVB's unmatched-quote rejection and Windows literal backslash behavior.
 * This tokenizes argv without shell evaluation.
 */
export function tokenizeLaunchArgs(input: string) {
    const tokens: string[] = [];
    let current = '';
    let inToken = false;
    let quote: '"' | "'" | null = null;
    for (let index = 0; index < input.length; index += 1) {
        const character = input[index] ?? '';
        if (quote) {
            if (character === quote) {
                quote = null;
            } else if (character === '\\' && quote === '"' && ['"', '\\', '$', '`'].includes(input[index + 1] ?? '')) {
                current += input[index + 1];
                index += 1;
            } else {
                current += character;
            }
            continue;
        }
        if (character === '"' || character === "'") {
            quote = character;
            inToken = true;
            continue;
        }
        if (/\s/u.test(character)) {
            if (inToken) {
                tokens.push(current);
                current = '';
                inToken = false;
            }
            continue;
        }
        if (character === '\\' && index + 1 < input.length && process.platform !== 'win32') {
            current += input[index + 1];
            index += 1;
            inToken = true;
            continue;
        }
        current += character;
        inToken = true;
    }
    if (quote) {
        throw new Error(te('dialogs.agentAssistant.unmatchedQuote'));
    }
    if (inToken) {
        tokens.push(current);
    }
    return tokens;
}

/**
 * Creates a Codex shadow home when it does not exist yet: every entry of the
 * base home is linked in, except the login and process-local entries, so the
 * shadow shares sessions and configuration but keeps its own sign-in. An
 * existing shadow home is used as is; EVB does not rearrange another tool's
 * directory.
 */
async function ensureShadowHome(baseHome: string, shadowHome: string) {
    if (resolve(baseHome) === resolve(shadowHome)) {
        throw new Error(te('dialogs.agentAssistant.shadowSameAsBase'));
    }
    try {
        await lstat(shadowHome);
        return;
    } catch (error) {
        if (!isRecord(error) || error.code !== 'ENOENT') {
            throw error;
        }
    }
    await mkdir(shadowHome, {
        recursive: true,
        mode: 0o700,
    });
    let entries: string[] = [];
    try {
        entries = await readdir(baseHome);
    } catch (error) {
        logger.warn('Could not read Codex base home', { baseHome, error: sanitizeAssistantProviderText(getErrorMessage(error)) });
    }
    for (const entry of entries) {
        if (SHADOW_PRIVATE_ENTRIES.has(entry)) {
            continue;
        }
        await symlink(join(baseHome, entry), join(shadowHome, entry)).catch((error: unknown) => {
            logger.warn('Could not link entry into Codex shadow home', {
                entry,
                error: sanitizeAssistantProviderText(getErrorMessage(error)),
            });
        });
    }
}

function decryptEnvironment(entries: IStoredEnvironmentEntry[] | undefined, label: string) {
    const env: Record<string, string> = {};
    for (const entry of entries ?? []) {
        if (entry.secret) {
            if (!entry.encrypted) {
                throw new Error(
                    te('dialogs.agentAssistant.secretMissing', {
                        label,
                        name: entry.name,
                    }),
                );
            }
            try {
                env[entry.name] = decrypt(entry.encrypted);
            } catch {
                throw new Error(
                    te('dialogs.agentAssistant.secretUnreadable', {
                        label,
                        name: entry.name,
                    }),
                );
            }
            continue;
        }
        env[entry.name] = entry.value ?? '';
    }
    return env;
}

function decryptLaunchArgs(stored: IStoredInstance, label: string) {
    if (stored.launchArgsEncrypted) {
        try {
            return decrypt(stored.launchArgsEncrypted);
        } catch {
            throw new Error(te('dialogs.agentAssistant.argsUnreadable', { label }));
        }
    }
    return stored.launchArgs ?? '';
}

export interface IAssistantBinaryResolvers {
    codex: (env: NodeJS.ProcessEnv) => Promise<string | null>;
    claude: (env: NodeJS.ProcessEnv) => Promise<string | null>;
    pi?: (env: NodeJS.ProcessEnv) => Promise<string | null>;
}

export function assistantInstanceLabel(instance: Pick<IAssistantInstanceConfig, 'id' | 'driver' | 'displayName'>) {
    return resolveAssistantInstanceDisplayName(instance);
}

/**
 * Resolves one instance into its launch context. The executable, home,
 * arguments and environment come from the instance alone, so status probes,
 * sign-in and chats of one instance never borrow another instance's account.
 */
export async function resolveAssistantLaunchContext(
    instanceId: string,
    resolvers: IAssistantBinaryResolvers,
): Promise<IAssistantLaunchContext> {
    const match = (await getDerivedStoredInstances()).find((entry) => entry.stored.id === instanceId);
    if (!match) {
        throw new Error(te('dialogs.agentAssistant.instanceNotConfigured', { id: instanceId }));
    }
    const { stored, customized } = match;
    const instance = redact(stored, customized);
    const label = assistantInstanceLabel(instance);
    const instanceEnv = decryptEnvironment(stored.environment, label);
    const env = { ...(await getAssistantShellEnvironment()) };
    if (instance.driver === 'claude') {
        for (const name of CLAUDE_HOST_ENV) {
            Reflect.deleteProperty(env, name);
        }
    }
    // Adapted from T3 Code instanceEnvironment.ts (0b6f482dc5), MIT.
    for (const [key, value] of Object.entries(instanceEnv)) {
        const name = process.platform === 'win32' ? key.toUpperCase() : key;
        if (process.platform === 'win32') {
            for (const inherited of Object.keys(env)) {
                if (inherited.toUpperCase() === name) {
                    Reflect.deleteProperty(env, inherited);
                }
            }
        }
        env[name] = name === 'CODEX_HOME' || name === 'CLAUDE_CONFIG_DIR' || name === 'PI_CODING_AGENT_DIR' ? expandHome(value) : value;
    }
    const launchArgs = tokenizeLaunchArgs(decryptLaunchArgs(stored, label));
    let homePath: string | null = null;
    if (instance.driver === 'codex') {
        const baseHome = instance.homePath?.trim() ? expandHome(instance.homePath) : null;
        const shadowHome = instance.shadowHomePath?.trim() ? expandHome(instance.shadowHomePath) : null;
        if (shadowHome) {
            await ensureShadowHome(baseHome ?? join(homedir(), '.codex'), shadowHome);
            homePath = shadowHome;
        } else {
            homePath = baseHome ?? (env.CODEX_HOME ? expandHome(env.CODEX_HOME) : null);
        }
        if (homePath) {
            env.CODEX_HOME = homePath;
        }
    } else if (instance.driver === 'pi') {
        const rawPiHome = instance.homePath?.trim() || env.PI_CODING_AGENT_DIR?.trim() || null;
        homePath = rawPiHome ? resolve(expandHome(rawPiHome)) : null;
        if (homePath) {
            env.PI_CODING_AGENT_DIR = homePath;
        }
    } else {
        homePath = instance.homePath?.trim()
            ? expandHome(instance.homePath)
            : env.CLAUDE_CONFIG_DIR
              ? expandHome(env.CLAUDE_CONFIG_DIR)
              : null;
        // Adapted from T3 Code Drivers/ClaudeHome.ts (0b6f482dc5), MIT.
        // Leave the native default environment untouched: even an explicit
        // default config directory changes Claude's macOS Keychain identity.
        if (homePath && (env.CLAUDE_CONFIG_DIR !== undefined || resolve(homePath) !== join(homedir(), '.claude'))) {
            env.CLAUDE_CONFIG_DIR = homePath;
        }
    }
    const configuredBinary = instance.binaryPath?.trim() ? expandHome(instance.binaryPath) : null;
    const binaryPath =
        configuredBinary ??
        (instance.driver === 'codex'
            ? await resolvers.codex(env)
            : instance.driver === 'pi'
              ? ((await resolvers.pi?.(env)) ?? null)
              : await resolvers.claude(env));
    return {
        instance,
        binaryPath: binaryPath && !isAbsolute(binaryPath) && binaryPath.includes('/') ? resolve(binaryPath) : binaryPath,
        env,
        launchArgs,
        homePath,
        claudeExtraArgs:
            instance.driver === 'claude'
                ? parseClaudeExtraArgs(launchArgs, label)
                : instance.driver === 'pi'
                  ? refusePiReservedFlags(launchArgs, label)
                  : refuseCodexEnableFlags(launchArgs, label),
    };
}

/**
 * Pi flags that would bypass EVB's RPC protocol, session isolation, or
 * document-only tool allowlist are refused rather than silently dropped.
 * Adapted from T3 Code packages/provider-pi/src/server/mcpInjection.ts (1feecb3713), MIT.
 */
export function refusePiReservedFlags(tokens: readonly string[], label: string) {
    for (const token of tokens) {
        const lower = token.toLowerCase();
        const eqIndex = lower.indexOf('=');
        const flagName = lower.startsWith('-') && eqIndex > 0 ? lower.slice(0, eqIndex) : lower;
        if (PI_RESERVED_FLAGS.has(flagName)) {
            throw new Error(
                te('dialogs.agentAssistant.launchArgUnsupported', {
                    label,
                    argument: flagName,
                }),
            );
        }
    }
    return {};
}

/**
 * Codex `--enable` turns a feature on outside the `-c` overrides EVB appends
 * to keep the shell, apps and similar features off, so it is refused.
 */
function refuseCodexEnableFlags(tokens: readonly string[], label: string) {
    const enable = tokens.find((token) => token === '--enable' || token.startsWith('--enable='));
    if (enable) {
        throw new Error(
            te('dialogs.agentAssistant.launchArgUnsupported', {
                label,
                argument: '--enable',
            }),
        );
    }
    return {};
}

/**
 * One runtime fingerprint per instance from its stored launch settings,
 * secrets included as ciphertext, so a runtime restarts only when what it was
 * started with changes (not on display-name, accent-color or model-list edits).
 */
export async function getAssistantInstanceFingerprints() {
    return new Map(
        (await getDerivedStoredInstances()).map(({ stored }) => [
            stored.id,
            JSON.stringify({
                driver: stored.driver,
                enabled: stored.enabled,
                binaryPath: stored.binaryPath,
                homePath: stored.homePath,
                shadowHomePath: stored.shadowHomePath,
                launchArgs: stored.launchArgs,
                launchArgsSecret: stored.launchArgsSecret,
                launchArgsEncrypted: stored.launchArgsEncrypted,
                environment: stored.environment,
            }),
        ]),
    );
}
