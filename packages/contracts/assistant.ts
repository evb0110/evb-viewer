import * as v from 'valibot';
import {
    AGENT_ASSISTANT_ACCOUNT_SCHEMA,
    AGENT_ASSISTANT_CHAT_SCOPE_SCHEMA,
    AGENT_ASSISTANT_ERROR_ENVELOPE_SCHEMA,
    AGENT_ASSISTANT_IMAGE_ATTACHMENT_SCHEMA,
    AGENT_ASSISTANT_MODEL_OPTION_SCHEMA,
    AGENT_ASSISTANT_PRESET_SCHEMA,
    AGENT_ASSISTANT_REQUEST_IMAGE_ATTACHMENTS_SCHEMA,
    AGENT_ASSISTANT_TOKEN_USAGE_SCHEMA,
    AGENT_ASSISTANT_TURN_PHASE_SCHEMA,
    AGENT_ISO_TIMESTAMP_SCHEMA,
} from '@contracts/agent';
import { parseTabId, type TTabId } from '@contracts/windowTabs';

/**
 * The in-app assistant runs one of several configured provider instances.
 * An instance is one way of running a driver: its executable, home directory,
 * launch arguments and environment. Two Codex instances can use different
 * accounts or a proxy, exactly as T3 Code's provider instances do.
 */
export const ASSISTANT_DRIVERS = ['codex', 'claude', 'pi'] as const;
export const ASSISTANT_DEFAULT_DRIVERS = ['codex', 'claude'] as const;
export const ASSISTANT_DEFAULT_INSTANCE_IDS = {
    codex: 'codex',
    claude: 'claude',
} as const;
export const ASSISTANT_INSTANCE_STATES = ['checking', 'ready', 'warning', 'error', 'disabled', 'missing'] as const;
export const ASSISTANT_AUTH_STATES = ['authenticated', 'unauthenticated', 'unknown'] as const;
export const ASSISTANT_SPEED_MODES = ['fast', 'standard'] as const;
export const ASSISTANT_ITEM_KINDS = ['user', 'assistant', 'reasoning', 'tool', 'system'] as const;
export const ASSISTANT_ITEM_STATUSES = ['streaming', 'completed', 'interrupted', 'failed'] as const;
export const ASSISTANT_INSTANCE_ID_PATTERN = /^[a-z0-9][a-z0-9_-]{0,63}$/u;
export const ASSISTANT_ACCENT_COLOR_PATTERN = /^#[0-9a-fA-F]{6}$/u;

const instanceIdSchema = v.pipe(v.string(), v.regex(ASSISTANT_INSTANCE_ID_PATTERN, 'assistant instance id must be a lowercase slug'));
const driverSchema = v.picklist(ASSISTANT_DRIVERS);
const speedModeSchema = v.picklist(ASSISTANT_SPEED_MODES);
const nonBlankString = v.pipe(v.string(), v.trim(), v.nonEmpty());
const assistantTabIdSchema = v.custom<TTabId>((value) => parseTabId(value) !== null, 'invalid assistant tab id');
const accentColorSchema = v.pipe(v.string(), v.trim(), v.regex(ASSISTANT_ACCENT_COLOR_PATTERN, 'invalid accent color'));

const customModelSchema = v.object({
    slug: v.pipe(v.string(), v.trim(), v.nonEmpty(), v.maxLength(128)),
    name: v.optional(v.pipe(v.string(), v.trim(), v.maxLength(128))),
});

/**
 * One environment row of an instance. A secret row never travels to the
 * renderer with its value: reads return `value: ''` and `configured`, and a
 * save with an empty secret value keeps the stored one.
 */
const environmentEntrySchema = v.object({
    name: v.pipe(v.string(), v.regex(/^[A-Za-z_][A-Za-z0-9_]*$/u, 'invalid environment variable name')),
    value: v.string(),
    secret: v.boolean(),
    configured: v.optional(v.boolean()),
});

const instanceConfigSchema = v.pipe(
    v.object({
        id: instanceIdSchema,
        driver: driverSchema,
        displayName: nonBlankString,
        accentColor: v.optional(accentColorSchema),
        enabled: v.boolean(),
        customized: v.optional(v.boolean()),
        binaryPath: v.optional(v.string()),
        homePath: v.optional(v.string()),
        shadowHomePath: v.optional(v.string()),
        launchArgs: v.optional(v.string()),
        launchArgsSecret: v.optional(v.boolean()),
        launchArgsConfigured: v.optional(v.boolean()),
        environment: v.optional(v.array(environmentEntrySchema)),
        customModels: v.optional(v.array(customModelSchema)),
        hiddenModels: v.optional(v.array(nonBlankString)),
    }),
    v.check(
        (instance) =>
            !ASSISTANT_DEFAULT_DRIVERS.some(
                (driver) => driver !== instance.driver && ASSISTANT_DEFAULT_INSTANCE_IDS[driver] === instance.id,
            ),
        'assistant instance id is reserved for another driver',
    ),
    v.check(
        (instance) =>
            !instance.environment || new Set(instance.environment.map((entry) => entry.name)).size === instance.environment.length,
        'assistant environment variable names must be unique',
    ),
);

const instancesSchema = v.pipe(
    v.array(instanceConfigSchema),
    v.check((list) => new Set(list.map((instance) => instance.id)).size === list.length, 'assistant instance ids must be unique'),
);

const instanceStatusSchema = v.object({
    id: instanceIdSchema,
    driver: driverSchema,
    label: v.string(),
    accentColor: v.optional(accentColorSchema),
    enabled: v.boolean(),
    state: v.picklist(ASSISTANT_INSTANCE_STATES),
    auth: v.picklist(ASSISTANT_AUTH_STATES),
    authLabel: v.optional(v.string()),
    // The instance's own words: the probe or startup failure, never a
    // generic placeholder. Present for warning, error and missing states.
    message: v.optional(v.string()),
    binaryPath: v.nullable(v.string()),
    version: v.nullable(v.string()),
    homePath: v.nullable(v.string()),
    customEndpoint: v.boolean(),
    account: v.nullable(AGENT_ASSISTANT_ACCOUNT_SCHEMA),
    models: v.array(AGENT_ASSISTANT_MODEL_OPTION_SCHEMA),
    hiddenModels: v.optional(v.array(v.string())),
    defaultModel: v.nullable(v.string()),
    checkedAt: v.nullable(AGENT_ISO_TIMESTAMP_SCHEMA),
});

const selectionSchema = v.object({
    instanceId: instanceIdSchema,
    model: v.string(),
    effort: v.string(),
    speedMode: speedModeSchema,
});

const itemSchema = v.object({
    id: nonBlankString,
    kind: v.picklist(ASSISTANT_ITEM_KINDS),
    turnId: v.nullable(v.string()),
    createdAt: AGENT_ISO_TIMESTAMP_SCHEMA,
    text: v.string(),
    status: v.picklist(ASSISTANT_ITEM_STATUSES),
    attachments: v.optional(v.array(AGENT_ASSISTANT_IMAGE_ATTACHMENT_SCHEMA)),
    toolName: v.optional(v.string()),
    toolDetail: v.optional(v.string()),
    completedAt: v.optional(AGENT_ISO_TIMESTAMP_SCHEMA),
    errorEnvelope: v.optional(AGENT_ASSISTANT_ERROR_ENVELOPE_SCHEMA),
});

const turnRetrySchema = v.object({
    attempt: v.pipe(v.number(), v.integer(), v.minValue(1)),
    maxRetries: v.pipe(v.number(), v.integer(), v.minValue(1)),
    delayMs: v.pipe(v.number(), v.finite(), v.minValue(0)),
    errorStatus: v.nullable(v.pipe(v.number(), v.integer())),
    error: v.string(),
});

const turnSchema = v.object({
    id: nonBlankString,
    phase: AGENT_ASSISTANT_TURN_PHASE_SCHEMA,
    startedAtMs: v.pipe(v.number(), v.finite()),
    usage: v.nullable(AGENT_ASSISTANT_TOKEN_USAGE_SCHEMA),
    retry: v.optional(v.nullable(turnRetrySchema)),
});

const chatSchema = v.object({
    sessionKey: nonBlankString,
    scope: AGENT_ASSISTANT_CHAT_SCOPE_SCHEMA,
    instanceId: instanceIdSchema,
    model: v.string(),
    items: v.array(itemSchema),
    turn: v.nullable(turnSchema),
});

const stateSchema = v.object({
    supported: v.boolean(),
    enabled: v.boolean(),
    instances: v.array(instanceStatusSchema),
    selection: v.nullable(selectionSchema),
    chat: v.nullable(chatSchema),
});

const stateRequestSchema = v.object({
    scope: v.optional(v.nullable(AGENT_ASSISTANT_CHAT_SCOPE_SCHEMA)),
    selection: v.optional(selectionSchema),
    probe: v.optional(v.boolean()),
});

const sendRequestSchema = v.object({
    text: v.string(),
    scope: AGENT_ASSISTANT_CHAT_SCOPE_SCHEMA,
    selection: selectionSchema,
    attachments: v.optional(AGENT_ASSISTANT_REQUEST_IMAGE_ATTACHMENTS_SCHEMA),
    presetId: v.optional(AGENT_ASSISTANT_PRESET_SCHEMA),
});

const chatRequestSchema = v.object({
    scope: AGENT_ASSISTANT_CHAT_SCOPE_SCHEMA,
    instanceId: instanceIdSchema,
});

const disposeTabRequestSchema = v.object({
    tabId: assistantTabIdSchema,
});

const disposeTabResultSchema = v.object({
    ok: v.boolean(),
});

const operationResultSchema = v.object({
    ok: v.boolean(),
    state: stateSchema,
    error: v.optional(AGENT_ASSISTANT_ERROR_ENVELOPE_SCHEMA),
});

const instancesResultSchema = v.object({
    ok: v.boolean(),
    instances: v.array(instanceConfigSchema),
    error: v.optional(v.string()),
});

/**
 * Events carry what changed. `instances` replaces every instance status.
 * `chat` replaces one session's chat; `item` upserts one timeline item and
 * `item-delta` appends text to it; `turn` replaces the session's turn. A
 * renderer applies session events only for the session key it shows.
 */
const eventSchema = v.variant('type', [
    v.object({
        type: v.literal('instances'),
        instances: v.array(instanceStatusSchema),
    }),
    v.object({
        type: v.literal('chat'),
        tabId: v.optional(v.nullable(assistantTabIdSchema)),
        chat: chatSchema,
    }),
    v.object({
        type: v.literal('item'),
        tabId: v.optional(v.nullable(assistantTabIdSchema)),
        sessionKey: nonBlankString,
        item: itemSchema,
    }),
    v.object({
        type: v.literal('item-delta'),
        tabId: v.optional(v.nullable(assistantTabIdSchema)),
        sessionKey: nonBlankString,
        itemId: nonBlankString,
        delta: v.string(),
    }),
    v.object({
        type: v.literal('turn'),
        tabId: v.optional(v.nullable(assistantTabIdSchema)),
        sessionKey: nonBlankString,
        turn: v.nullable(turnSchema),
    }),
]);
export const ASSISTANT_INSTANCES_SCHEMA = v.message(instancesSchema, 'invalid assistant provider instances');
export const ASSISTANT_SELECTION_SCHEMA = selectionSchema;
export const ASSISTANT_STATE_SCHEMA = v.message(stateSchema, 'invalid assistant state');
export const ASSISTANT_STATE_REQUEST_SCHEMA = stateRequestSchema;
export const ASSISTANT_SEND_REQUEST_SCHEMA = sendRequestSchema;
export const ASSISTANT_CHAT_REQUEST_SCHEMA = chatRequestSchema;
export const ASSISTANT_DISPOSE_TAB_REQUEST_SCHEMA = disposeTabRequestSchema;
export const ASSISTANT_DISPOSE_TAB_RESULT_SCHEMA = disposeTabResultSchema;
export const ASSISTANT_OPERATION_RESULT_SCHEMA = v.message(operationResultSchema, 'invalid assistant result');
export const ASSISTANT_INSTANCES_RESULT_SCHEMA = v.message(instancesResultSchema, 'invalid assistant instances result');
export const ASSISTANT_EVENT_SCHEMA = v.message(eventSchema, 'invalid assistant event');

export type TAssistantDriver = (typeof ASSISTANT_DRIVERS)[number];
export type TAssistantItemStatus = (typeof ASSISTANT_ITEM_STATUSES)[number];
export type IAssistantCustomModel = v.InferOutput<typeof customModelSchema>;
export type IAssistantEnvironmentEntry = v.InferOutput<typeof environmentEntrySchema>;
export type IAssistantInstanceConfig = v.InferOutput<typeof instanceConfigSchema>;
export type IAssistantInstanceStatus = v.InferOutput<typeof instanceStatusSchema>;
export type IAssistantSelection = v.InferOutput<typeof selectionSchema>;
export type IAssistantItem = v.InferOutput<typeof itemSchema>;
export type IAssistantTurnRetry = v.InferOutput<typeof turnRetrySchema>;
export type IAssistantTurn = v.InferOutput<typeof turnSchema>;
export type IAssistantChat = v.InferOutput<typeof chatSchema>;
export type IAssistantState = v.InferOutput<typeof stateSchema>;
export type IAssistantStateRequest = v.InferOutput<typeof stateRequestSchema>;
export type IAssistantSendRequest = v.InferOutput<typeof sendRequestSchema>;
export type IAssistantChatRequest = v.InferOutput<typeof chatRequestSchema>;
export type IAssistantDisposeTabRequest = v.InferOutput<typeof disposeTabRequestSchema>;
export type IAssistantDisposeTabResult = v.InferOutput<typeof disposeTabResultSchema>;
export type IAssistantOperationResult = v.InferOutput<typeof operationResultSchema>;
export type IAssistantInstancesResult = v.InferOutput<typeof instancesResultSchema>;
export type IAssistantEvent = v.InferOutput<typeof eventSchema>;

export const ASSISTANT_DRIVER_LABELS: Readonly<Record<TAssistantDriver, string>> = {
    codex: 'Codex',
    claude: 'Claude',
    pi: 'Pi',
};

export function assistantSessionKey(instanceId: string, scopeKey: string) {
    return `${instanceId}:${scopeKey}`;
}

export function isDefaultAssistantInstanceId(driver: TAssistantDriver, instanceId: string) {
    return (
        Object.prototype.hasOwnProperty.call(ASSISTANT_DEFAULT_INSTANCE_IDS, driver) &&
        instanceId === ASSISTANT_DEFAULT_INSTANCE_IDS[driver as keyof typeof ASSISTANT_DEFAULT_INSTANCE_IDS]
    );
}

/** Adapted from T3 Code packages/client-runtime/src/providerInstanceIds.ts (1feecb3713), MIT. */
function slugifyAssistantLabel(value: string) {
    return value
        .trim()
        .toLowerCase()
        .replace(/[^a-z0-9]+/gu, '_')
        .replace(/^_+|_+$/gu, '')
        .slice(0, 48);
}

/** Adapted from T3 Code packages/client-runtime/src/providerInstanceIds.ts (1feecb3713), MIT. */
export function deriveAssistantInstanceId(driver: TAssistantDriver, label: string) {
    const slug = slugifyAssistantLabel(label);
    return slug ? `${driver}_${slug}` : '';
}

/** Adapted from T3 Code packages/client-runtime/src/providerInstanceIds.ts (1feecb3713), MIT. */
export function deriveAvailableAssistantInstanceId(driver: TAssistantDriver, label: string, existingIds: ReadonlySet<string>) {
    const trimmed = label.trim();
    const defaultLabel = ASSISTANT_DRIVER_LABELS[driver];
    const base = !trimmed || trimmed === defaultLabel ? driver : deriveAssistantInstanceId(driver, trimmed);
    if (!base || !existingIds.has(base)) {
        return base;
    }
    for (let suffix = 2; ; suffix += 1) {
        const suffixText = `_${suffix}`;
        const candidate = `${base.slice(0, 64 - suffixText.length)}${suffixText}`;
        if (!existingIds.has(candidate)) {
            return candidate;
        }
    }
}

/** Adapted from T3 Code packages/client-runtime/src/state/providerInstanceDisplay.ts (1feecb3713), MIT. */
export function normalizeAssistantAccentColor(value: string | undefined) {
    const trimmed = value?.trim();
    if (!trimmed) {
        return undefined;
    }
    return ASSISTANT_ACCENT_COLOR_PATTERN.test(trimmed) ? trimmed : undefined;
}

/** Adapted from T3 Code packages/client-runtime/src/state/providerInstanceDisplay.ts (1feecb3713), MIT. */
export function assistantAccentForegroundColor(accentColor: string) {
    const linearChannel = (offset: number) => {
        const value = Number.parseInt(accentColor.slice(offset, offset + 2), 16) / 255;
        return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
    };
    const luminance = 0.2126 * linearChannel(1) + 0.7152 * linearChannel(3) + 0.0722 * linearChannel(5);
    const blackContrast = (luminance + 0.05) / 0.05;
    const whiteContrast = 1.05 / (luminance + 0.05);
    return blackContrast >= whiteContrast ? '#000000' : '#ffffff';
}

function humanizeAssistantSlug(slug: string) {
    return slug
        .replace(/([a-z])([A-Z])/gu, '$1 $2')
        .replace(/[_-]+/gu, ' ')
        .trim()
        .replace(/\b\w/gu, (char) => char.toUpperCase());
}

/** Adapted from T3 Code packages/client-runtime/src/state/providerInstanceDisplay.ts (1feecb3713), MIT. */
export function resolveAssistantInstanceDisplayName(instance: { id: string; driver: TAssistantDriver; displayName?: string | undefined }) {
    const trimmed = instance.displayName?.trim();
    const kindLabel = ASSISTANT_DRIVER_LABELS[instance.driver];
    if (trimmed && trimmed !== kindLabel) {
        return trimmed;
    }
    if (!isDefaultAssistantInstanceId(instance.driver, instance.id)) {
        const humanized = humanizeAssistantSlug(instance.id);
        if (humanized.length > 0) {
            return humanized;
        }
    }
    return trimmed || kindLabel;
}
