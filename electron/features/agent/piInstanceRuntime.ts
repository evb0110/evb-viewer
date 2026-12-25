import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { basename, join } from 'node:path';
import electron from 'electron';
import type { IAgentAssistantImageAttachment, IAgentAssistantModelOption, IAgentAssistantTokenUsage } from '@contracts/agent';
import { isRecord } from '@contracts/runtimeGuards';
import type { IAssistantLaunchContext } from '@electron/features/agent/assistantInstances';
import { sanitizeAssistantProviderText } from '@electron/features/agent/assistantErrorEnvelope';
import { parseAssistantImageDataUrl } from '@electron/features/agent/assistantOutgoingMessage';
import { ASSISTANT_ROLE_PROMPT } from '@contracts/mcp/assistantRolePrompt';
import { ASSISTANT_IMAGE_ONLY_PROMPT, ASSISTANT_MCP_TOKEN_ENV, ASSISTANT_MCP_TOOLS } from '@electron/features/agent/codexAssistantConfig';
import { resolveCodexProcessLaunch } from '@electron/features/agent/codexProcessLaunch';
import { te } from '@electron/te';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { createDetachedChildProcessSpawnOptions, terminateDetachedChildProcess } from '@electron/utils/nativeChildProcess';
import { waitForBoundedOperation } from '@node-runtime/waitForBoundedOperation';

/**
 * Pi RPC client, model capability compiler, probe, and isolated chat session.
 * Adapted from T3 Code packages/provider-pi/src/server/{rpc,status,modelCapabilities,adapter}.ts (1feecb3713), MIT.
 */

const logger = createLogger('assistant-pi');
const PI_CONTROL_TIMEOUT_MS = 10_000;
const PI_PROBE_BUDGET_MS = 15_000;
const PI_INTERRUPT_GRACE_MS = 2_000;
const PI_STDERR_LIMIT = 8_192;
const MAX_PI_RECORD_CHARS = 16 * 1024 * 1024;
const PI_EXTENSION_RELATIVE_PATH = join('scripts', 'evb-pi-mcp-extension.mjs');
const PI_VERIFY_STATUS_KEY = 'evb-mcp-isolation';

const PI_STRIPPED_ENV_KEYS = new Set([
    'NODE_OPTIONS',
    'NODE_PATH',
    'NODE_REDIRECT_WARNINGS',
    'ELECTRON_RUN_AS_NODE',
    'LD_PRELOAD',
    'DYLD_INSERT_LIBRARIES',
    'DYLD_LIBRARY_PATH',
    'DYLD_FRAMEWORK_PATH',
    'BUN_OPTIONS',
    'EVB_MCP_URL',
    'EVB_MCP_TOKEN',
    'EVB_MCP_ALLOWED_TOOLS',
    'EVB_PI_VERIFY_NONCE',
]);

const PI_THINKING_LEVELS = ['off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'] as const;
type TPiThinkingLevel = (typeof PI_THINKING_LEVELS)[number];

const PI_THINKING_LEVEL_LABELS: Readonly<Record<TPiThinkingLevel, string>> = {
    off: 'Off',
    minimal: 'Minimal',
    low: 'Low',
    medium: 'Medium',
    high: 'High',
    xhigh: 'Extra High',
    max: 'Max',
};

export interface IPiProbeResult {
    auth: 'authenticated' | 'unauthenticated' | 'unknown';
    models: IAgentAssistantModelOption[];
    defaultModel: string | null;
}

export interface IPiToolActivity {
    toolId: string;
    name: string;
    detail?: string;
    phase: 'running' | 'completed' | 'failed';
}

export interface IPiChatCallbacks {
    onReasoningDelta(turnId: string, itemId: string, delta: string): void;
    onReasoningComplete(turnId: string, itemId: string, text: string): void;
    onAssistantDelta(turnId: string, itemId: string, delta: string): void;
    onAssistantComplete(turnId: string, itemId: string, text: string): void;
    onToolActivity(turnId: string, activity: IPiToolActivity): void;
    onUsage(turnId: string, usage: IAgentAssistantTokenUsage): void;
    onTurnCompleted(turnId: string): void;
    onError(turnId: string | null, error: unknown): void;
}

function recordString(value: unknown, key: string): string | undefined {
    if (!isRecord(value)) {
        return undefined;
    }
    const field = value[key];
    return typeof field === 'string' ? field : undefined;
}

function recordNumber(value: unknown, key: string): number | undefined {
    if (!isRecord(value)) {
        return undefined;
    }
    const field = value[key];
    return typeof field === 'number' && Number.isFinite(field) ? field : undefined;
}

const ANSI_CSI_PATTERN = new RegExp(`${String.fromCharCode(27)}\\[[0-9;?]*[A-Za-z]`, 'gu');

function stripAnsi(value: string) {
    return value.replace(ANSI_CSI_PATTERN, '');
}

/**
 * Removes runtime preload/injection variables and EVB-owned bridge variables
 * before spawning Pi so inherited or user-configured env cannot inject code
 * before Pi applies its isolation flags.
 */
export function sanitizePiChildEnv(env: NodeJS.ProcessEnv, overrides: Record<string, string> = {}): NodeJS.ProcessEnv {
    const cleaned: NodeJS.ProcessEnv = {};
    for (const [key, value] of Object.entries(env)) {
        if (PI_STRIPPED_ENV_KEYS.has(key.toUpperCase())) {
            continue;
        }
        cleaned[key] = value;
    }
    return {
        ...cleaned,
        ...overrides,
        NO_COLOR: '1',
    };
}

/** Matches Pi's non-interactive startup exit when no provider credentials exist. */
export function isPiNoModelsError(message: string) {
    return /\bno models available\b|\bno api key found\b/iu.test(message);
}

/**
 * Resolves EVB's Pi MCP extension path for dev checkouts and packaged builds.
 * External Pi CLI runs outside Electron and cannot read inside app.asar, so a
 * packaged build must find the file in app.asar.unpacked or fail here, before
 * Pi starts with an extension path it cannot open.
 */
export function resolvePiMcpExtensionPath(appPath: string = electron.app.getAppPath()): string {
    if (basename(appPath) !== 'app.asar') {
        return join(appPath, PI_EXTENSION_RELATIVE_PATH);
    }
    const unpackedPath = join(`${appPath}.unpacked`, PI_EXTENSION_RELATIVE_PATH);
    if (!existsSync(unpackedPath)) {
        throw new Error(`EVB Pi MCP extension is missing from app.asar.unpacked: ${unpackedPath}`);
    }
    return unpackedPath;
}

/** Adapted from T3 Code packages/provider-pi/src/server/modelCapabilities.ts (1feecb3713), MIT. */
function supportedPiThinkingLevels(model: Record<string, unknown>): readonly TPiThinkingLevel[] {
    if (model.reasoning !== true) {
        return [];
    }
    const thinkingMap = isRecord(model.thinkingLevelMap) ? model.thinkingLevelMap : null;
    if (thinkingMap) {
        const explicit: TPiThinkingLevel[] = [];
        for (const level of PI_THINKING_LEVELS) {
            const mapped = thinkingMap[level];
            if (mapped === null) {
                continue;
            }
            if (typeof mapped === 'string' && mapped.trim().length > 0) {
                explicit.push(level);
            } else if (mapped === undefined && level !== 'xhigh' && level !== 'max') {
                explicit.push(level);
            }
        }
        return explicit;
    }
    return ['off', 'minimal', 'low', 'medium', 'high'];
}

function clampPiThinkingLevel(input: string | undefined, available: readonly TPiThinkingLevel[]): TPiThinkingLevel | undefined {
    if (!input || available.length === 0) {
        return available[0];
    }
    const exact = available.find((level) => level === input);
    if (exact) {
        return exact;
    }
    const requestedIndex = PI_THINKING_LEVELS.indexOf(input as TPiThinkingLevel);
    if (requestedIndex < 0) {
        return available[0];
    }
    for (let index = requestedIndex + 1; index < PI_THINKING_LEVELS.length; index += 1) {
        const higher = available.find((level) => level === PI_THINKING_LEVELS[index]);
        if (higher) {
            return higher;
        }
    }
    for (let index = requestedIndex - 1; index >= 0; index -= 1) {
        const lower = available.find((level) => level === PI_THINKING_LEVELS[index]);
        if (lower) {
            return lower;
        }
    }
    return available[0];
}

/** Adapted from T3 Code packages/provider-pi/src/server/status.ts (1feecb3713), MIT. */
export function normalizePiModels(
    modelsData: unknown,
    stateData: unknown,
): {
    models: IAgentAssistantModelOption[];
    defaultModel: string | null;
} {
    const rawModels = isRecord(modelsData) && Array.isArray(modelsData.models) ? modelsData.models : null;
    if (!rawModels) {
        throw new Error('Pi returned an invalid model catalog.');
    }
    const activeModel = isRecord(stateData) && isRecord(stateData.model) ? stateData.model : null;
    const activeProvider = recordString(activeModel, 'provider');
    const activeModelId = recordString(activeModel, 'id');
    const activeThinking = recordString(stateData, 'thinkingLevel');
    const activeSlug = activeProvider && activeModelId ? `${activeProvider}/${activeModelId}` : null;

    const seen = new Set<string>();
    const models: IAgentAssistantModelOption[] = [];
    for (const entry of rawModels) {
        if (!isRecord(entry)) {
            continue;
        }
        const provider = recordString(entry, 'provider')?.trim();
        const id = recordString(entry, 'id')?.trim();
        if (!provider || !id) {
            continue;
        }
        const slug = `${provider}/${id}`;
        if (seen.has(slug)) {
            continue;
        }
        seen.add(slug);
        const name = recordString(entry, 'name')?.trim() || slug;
        const thinkingLevels = supportedPiThinkingLevels(entry);
        const isDefault = activeSlug === slug;
        const defaultThinking = thinkingLevels.length
            ? clampPiThinkingLevel(isDefault ? activeThinking : 'medium', thinkingLevels)
            : undefined;
        models.push({
            id: slug,
            label: name,
            ...(isDefault ? { isDefault: true } : {}),
            ...(thinkingLevels.length
                ? {
                      reasoningEfforts: thinkingLevels.map((level) => ({
                          id: level,
                          label: PI_THINKING_LEVEL_LABELS[level],
                      })),
                      ...(defaultThinking ? { defaultReasoningEffort: defaultThinking } : {}),
                  }
                : {}),
        });
    }
    const defaultModel = activeSlug && models.some((model) => model.id === activeSlug) ? activeSlug : (models[0]?.id ?? null);
    if (defaultModel && !models.some((model) => model.isDefault)) {
        const target = models.find((model) => model.id === defaultModel);
        if (target) {
            target.isDefault = true;
        }
    }
    return { models, defaultModel };
}

/**
 * Splits a Pi `provider/modelId` slug on its first `/` so nested model IDs
 * such as `openrouter/anthropic/claude-sonnet-4` keep their full `modelId`.
 * Adapted from T3 Code packages/provider-pi/src/server/rpc.ts (1feecb3713), MIT.
 */
export function resolvePiModelPair(slug: string): { provider: string; modelId: string } | null {
    const trimmed = slug.trim();
    if (!trimmed) {
        return null;
    }
    const separator = trimmed.indexOf('/');
    if (separator <= 0 || separator === trimmed.length - 1) {
        return null;
    }
    return {
        provider: trimmed.slice(0, separator),
        modelId: trimmed.slice(separator + 1),
    };
}

interface IPendingRpcRequest {
    resolve: (value: unknown) => void;
    reject: (error: Error) => void;
    timer: ReturnType<typeof setTimeout>;
}

/**
 * LF-delimited JSON-RPC client for `pi --mode rpc`.
 * Does NOT use Node readline because readline splits U+2028/U+2029 inside JSON strings.
 * Adapted from T3 Code packages/provider-pi/src/server/rpc.ts (1feecb3713), MIT.
 */
export class PiRpcClient {
    private readonly child: ChildProcessWithoutNullStreams;
    private readonly pending = new Map<string, IPendingRpcRequest>();
    private nextId = 1;
    private buffer = '';
    private droppingOversized = false;
    private stderrTail = '';
    private closed = false;
    private exitPromise: Promise<void>;

    private readonly onEvent: (event: Record<string, unknown>) => void;
    private readonly onExit: (message: string) => void;

    constructor(
        executablePath: string,
        args: readonly string[],
        env: NodeJS.ProcessEnv,
        cwd: string,
        onEvent: (event: Record<string, unknown>) => void,
        onExit: (message: string) => void,
    ) {
        this.onEvent = onEvent;
        this.onExit = onExit;
        const launch = resolveCodexProcessLaunch(executablePath, [...args]);
        this.child = spawn(
            launch.command,
            launch.args,
            createDetachedChildProcessSpawnOptions({
                cwd,
                env,
                stdio: ['pipe', 'pipe', 'pipe'],
                shell: launch.shell,
                windowsHide: true,
            }),
        );

        let resolveExit: () => void = () => undefined;
        this.exitPromise = new Promise<void>((resolve) => {
            resolveExit = resolve;
        });

        this.child.stdin.on('error', (error) => {
            const detail = this.diagnostic();
            void terminateDetachedChildProcess(this.child, 1_500).catch(() => false);
            this.handleClose(detail || getErrorMessage(error));
        });
        this.child.stdout.setEncoding('utf8');
        this.child.stdout.on('data', (chunk: string) => this.consumeStdout(chunk));
        this.child.stderr.setEncoding('utf8');
        this.child.stderr.on('data', (chunk: string) => {
            this.stderrTail = `${this.stderrTail}${stripAnsi(chunk)}`.slice(-PI_STDERR_LIMIT);
        });
        this.child.on('error', (error) => {
            this.handleClose(getErrorMessage(error));
            resolveExit();
        });
        this.child.on('close', (code, signal) => {
            const detail = this.diagnostic();
            const summary = detail
                ? detail
                : signal
                  ? `Pi process terminated (${signal}).`
                  : `Pi process exited with code ${code ?? 'unknown'}.`;
            this.handleClose(summary);
            resolveExit();
        });
    }

    diagnostic() {
        return sanitizeAssistantProviderText(this.stderrTail.trim());
    }

    private consumeStdout(chunk: string) {
        let start = 0;
        while (start < chunk.length) {
            const newline = chunk.indexOf('\n', start);
            const end = newline < 0 ? chunk.length : newline;
            if (!this.droppingOversized) {
                if (this.buffer.length + (end - start) > MAX_PI_RECORD_CHARS) {
                    logger.warn('Dropping oversized Pi RPC stdout frame.');
                    this.buffer = '';
                    this.droppingOversized = true;
                } else {
                    this.buffer += chunk.slice(start, end);
                }
            }
            if (newline < 0) {
                break;
            }
            if (!this.droppingOversized && this.buffer.length > 0) {
                const line = this.buffer.endsWith('\r') ? this.buffer.slice(0, -1) : this.buffer;
                this.handleLine(line);
            }
            this.buffer = '';
            this.droppingOversized = false;
            start = newline + 1;
        }
    }

    private handleLine(line: string) {
        let parsed: unknown;
        try {
            parsed = JSON.parse(line);
        } catch {
            return;
        }
        if (!isRecord(parsed)) {
            return;
        }
        if (parsed.type === 'response' && typeof parsed.id === 'string') {
            const pending = this.pending.get(parsed.id);
            if (!pending) {
                return;
            }
            this.pending.delete(parsed.id);
            clearTimeout(pending.timer);
            if (parsed.success === false) {
                const errText = recordString(parsed, 'error') ?? 'Pi RPC request failed.';
                pending.reject(new Error(sanitizeAssistantProviderText(errText)));
                return;
            }
            pending.resolve(parsed.data);
            return;
        }
        this.onEvent(parsed);
    }

    private handleClose(message: string) {
        if (this.closed) {
            return;
        }
        this.closed = true;
        const error = new Error(message);
        for (const pending of this.pending.values()) {
            clearTimeout(pending.timer);
            pending.reject(error);
        }
        this.pending.clear();
        this.onExit(message);
    }

    request(payload: Record<string, unknown>, timeoutMs = PI_CONTROL_TIMEOUT_MS): Promise<unknown> {
        if (this.closed || this.child.stdin.destroyed || !this.child.stdin.writable) {
            return Promise.reject(new Error(this.diagnostic() || 'Pi process is closed.'));
        }
        const id = `evb-pi-${this.nextId++}`;
        const operation = typeof payload.type === 'string' ? payload.type : 'request';
        return new Promise<unknown>((resolve, reject) => {
            const timer = setTimeout(() => {
                this.pending.delete(id);
                reject(new Error(`Pi RPC ${operation} timed out after ${Math.ceil(timeoutMs / 1000)}s.`));
            }, timeoutMs);
            this.pending.set(id, { resolve, reject, timer });
            try {
                this.child.stdin.write(`${JSON.stringify({ ...payload, id })}\n`, (writeError) => {
                    if (!writeError) {
                        return;
                    }
                    const current = this.pending.get(id);
                    if (current) {
                        this.pending.delete(id);
                        clearTimeout(current.timer);
                        current.reject(new Error(this.diagnostic() || getErrorMessage(writeError)));
                    }
                });
            } catch (error) {
                this.pending.delete(id);
                clearTimeout(timer);
                reject(error instanceof Error ? error : new Error(String(error)));
            }
        });
    }

    async shutdown() {
        if (!this.closed) {
            this.closed = true;
            const error = new Error('EVB Assistant stopped.');
            for (const pending of this.pending.values()) {
                clearTimeout(pending.timer);
                pending.reject(error);
            }
            this.pending.clear();
        }
        try {
            if (!this.child.stdin.destroyed) {
                this.child.stdin.end();
            }
        } catch {
            // Best-effort EOF before process termination.
        }
        await terminateDetachedChildProcess(this.child, 1_500).catch(() => false);
        await waitForBoundedOperation(this.exitPromise, {
            timeoutMs: 1_500,
            timeoutError: () => new Error('Pi exit wait timed out.'),
        }).catch(() => undefined);
    }
}

/**
 * Probes Pi models and readiness using an offline, zero-tool disposable RPC child.
 * Adapted from T3 Code packages/provider-pi/src/server/status.ts (1feecb3713), MIT.
 */
export async function probePiAssistant(
    context: IAssistantLaunchContext,
    cwd: string,
    budgetMs = PI_PROBE_BUDGET_MS,
    signal?: AbortSignal,
): Promise<IPiProbeResult> {
    signal?.throwIfAborted();
    if (!context.binaryPath) {
        throw new Error(te('dialogs.agentAssistant.piMissing'));
    }
    const client = new PiRpcClient(
        context.binaryPath,
        ['--mode', 'rpc', '--offline', '--no-session', '--no-extensions', '--no-mcp', '--no-tools', ...context.launchArgs],
        sanitizePiChildEnv(context.env),
        cwd,
        () => undefined,
        () => undefined,
    );
    let stopping: Promise<void> | undefined;
    const stop = () => (stopping ??= client.shutdown());
    const abort = () => {
        void stop();
    };
    signal?.addEventListener('abort', abort, { once: true });
    const work = (async (): Promise<IPiProbeResult> => {
        try {
            const stateData = await client.request({ type: 'get_state' }, PI_CONTROL_TIMEOUT_MS);
            const modelsData = await client.request({ type: 'get_available_models' }, PI_CONTROL_TIMEOUT_MS);
            const { models, defaultModel } = normalizePiModels(modelsData, stateData);
            return {
                auth: models.length > 0 ? 'authenticated' : 'unauthenticated',
                models,
                defaultModel,
            };
        } catch (error) {
            const diagnostic = `${client.diagnostic()}\n${getErrorMessage(error)}`;
            if (isPiNoModelsError(diagnostic)) {
                return {
                    auth: 'unauthenticated',
                    models: [],
                    defaultModel: null,
                };
            }
            throw error;
        }
    })();
    try {
        return await waitForBoundedOperation(work, {
            timeoutMs: budgetMs,
            timeoutError: () =>
                new Error(
                    te('dialogs.agentAssistant.statusTimeout', {
                        provider: 'Pi',
                        seconds: PI_PROBE_BUDGET_MS / 1000,
                    }),
                ),
        });
    } finally {
        signal?.removeEventListener('abort', abort);
        await stop();
    }
}

function summarizeToolArgs(args: unknown): string | undefined {
    if (!isRecord(args) || Object.keys(args).length === 0) {
        return undefined;
    }
    try {
        return JSON.stringify(args, null, 2).slice(0, 4_000);
    } catch {
        return undefined;
    }
}

function extractPiUsage(message: unknown): IAgentAssistantTokenUsage | null {
    if (!isRecord(message) || !isRecord(message.usage)) {
        return null;
    }
    const usage = message.usage;
    const input = recordNumber(usage, 'input') ?? 0;
    const output = recordNumber(usage, 'output') ?? 0;
    const cacheRead = recordNumber(usage, 'cacheRead') ?? 0;
    const cacheWrite = recordNumber(usage, 'cacheWrite') ?? 0;
    const total = recordNumber(usage, 'totalTokens') ?? input + output + cacheRead + cacheWrite;
    if (total <= 0 && input <= 0 && output <= 0) {
        return null;
    }
    return {
        inputTokens: input + cacheRead + cacheWrite,
        outputTokens: output,
        ...(cacheRead > 0 ? { cachedInputTokens: cacheRead } : {}),
    };
}

interface IActivePiTurn {
    id: string;
    promptSent: boolean;
    promptAccepted: boolean;
    interrupted: boolean;
    interruptPromise: Promise<void> | null;
    failure: string | null;
    messageIndex: number;
    streamedAssistantIndices: Set<number>;
    streamedReasoningIndices: Set<number>;
    toolNames: Map<string, string>;
    usage: { inputTokens: number; outputTokens: number; cachedInputTokens: number } | null;
    settleWaiters: Array<() => void>;
}

/**
 * One live Pi chat process isolated strictly to EVB's seven document MCP tools.
 * Adapted from T3 Code packages/provider-pi/src/server/adapter.ts (1feecb3713), MIT.
 */
export class PiAssistantSession {
    private client: PiRpcClient | null = null;
    private startingClient: PiRpcClient | null = null;
    private starting: Promise<PiRpcClient> | null = null;
    private expectedVerifyNonce: string | null = null;
    private isolationVerified = false;
    private activeTurn: IActivePiTurn | null = null;
    private appliedModel: string | null = null;
    private appliedThinking: string | null = null;
    private closing = false;

    private readonly options: {
        cwd: string;
        executablePath: string;
        launchArgs: readonly string[];
        env: NodeJS.ProcessEnv;
        mcpServerUrl: string;
        mcpToken: string;
        extensionPath?: string;
        callbacks: IPiChatCallbacks;
    };

    constructor(options: {
        cwd: string;
        executablePath: string;
        launchArgs: readonly string[];
        env: NodeJS.ProcessEnv;
        mcpServerUrl: string;
        mcpToken: string;
        extensionPath?: string;
        callbacks: IPiChatCallbacks;
    }) {
        this.options = options;
    }

    isClosed() {
        return this.closing;
    }

    private settleTurnWaiters(turn: IActivePiTurn) {
        for (const resolve of turn.settleWaiters.splice(0)) {
            resolve();
        }
    }

    private async ensureStarted(): Promise<PiRpcClient> {
        if (this.closing) {
            throw new Error('EVB Assistant stopped.');
        }
        if (this.client) {
            return this.client;
        }
        if (this.starting) {
            return this.starting;
        }
        const extensionPath = this.options.extensionPath ?? resolvePiMcpExtensionPath();
        const allowedCsv = ASSISTANT_MCP_TOOLS.join(',');
        const verifyNonce = randomUUID();
        this.expectedVerifyNonce = verifyNonce;
        this.isolationVerified = false;

        const pending = (async () => {
            const client = new PiRpcClient(
                this.options.executablePath,
                [
                    '--mode',
                    'rpc',
                    '--offline',
                    '--no-session',
                    '--no-extensions',
                    '--no-mcp',
                    '--no-builtin-tools',
                    '--no-skills',
                    '--no-prompt-templates',
                    '--no-themes',
                    '--no-context-files',
                    '--no-approve',
                    '--system-prompt',
                    ASSISTANT_ROLE_PROMPT,
                    '-e',
                    extensionPath,
                    '--tools',
                    allowedCsv,
                    ...this.options.launchArgs,
                ],
                sanitizePiChildEnv(this.options.env, {
                    EVB_MCP_URL: this.options.mcpServerUrl,
                    [ASSISTANT_MCP_TOKEN_ENV]: this.options.mcpToken,
                    EVB_MCP_ALLOWED_TOOLS: allowedCsv,
                    EVB_PI_VERIFY_NONCE: verifyNonce,
                }),
                this.options.cwd,
                (event) => this.handleEvent(client, event),
                (message) => this.handleExit(client, message),
            );
            this.startingClient = client;
            try {
                // get_state runs after session_start; require the extension's per-process
                // isolation verification nonce before accepting the process.
                const state = await client.request({ type: 'get_state' }, PI_CONTROL_TIMEOUT_MS);
                if (this.closing) {
                    await client.shutdown();
                    throw new Error('EVB Assistant stopped.');
                }
                if (!this.isolationVerified) {
                    await client.shutdown();
                    throw new Error('Pi failed to confirm EVB document-only tool isolation.');
                }
                const activeModel = isRecord(state) && isRecord(state.model) ? state.model : null;
                const activeProvider = recordString(activeModel, 'provider');
                const activeId = recordString(activeModel, 'id');
                this.appliedModel = activeProvider && activeId ? `${activeProvider}/${activeId}` : null;
                this.appliedThinking = recordString(state, 'thinkingLevel') ?? null;
                this.client = client;
                return client;
            } catch (error) {
                await client.shutdown();
                throw error;
            } finally {
                if (this.startingClient === client) {
                    this.startingClient = null;
                }
            }
        })();
        this.starting = pending;
        try {
            return await pending;
        } finally {
            if (this.starting === pending) {
                this.starting = null;
            }
        }
    }

    private streamItemId(turn: IActivePiTurn, kind: 'assistant' | 'reasoning', contentIndex: number) {
        return `${turn.id}:${kind}:${turn.messageIndex}:${contentIndex}`;
    }

    private handleEvent(source: PiRpcClient, event: Record<string, unknown>) {
        const type = recordString(event, 'type');
        if (
            (source === this.startingClient || source === this.client) &&
            type === 'extension_ui_request' &&
            recordString(event, 'method') === 'setStatus' &&
            recordString(event, 'statusKey') === PI_VERIFY_STATUS_KEY &&
            this.expectedVerifyNonce &&
            recordString(event, 'statusText') === this.expectedVerifyNonce
        ) {
            this.isolationVerified = true;
            return;
        }
        const turn = this.activeTurn;
        if (this.client !== source || !turn || !turn.promptSent) {
            return;
        }
        const turnId = turn.id;
        if (type === 'message_update') {
            const delta = isRecord(event.assistantMessageEvent) ? event.assistantMessageEvent : null;
            const deltaType = recordString(delta, 'type');
            const contentIndex = recordNumber(delta, 'contentIndex') ?? 0;
            if (deltaType === 'text_delta') {
                turn.streamedAssistantIndices.add(contentIndex);
                this.options.callbacks.onAssistantDelta(
                    turnId,
                    this.streamItemId(turn, 'assistant', contentIndex),
                    recordString(delta, 'delta') ?? '',
                );
            } else if (deltaType === 'text_end') {
                turn.streamedAssistantIndices.add(contentIndex);
                const content = recordString(delta, 'content');
                if (content !== undefined) {
                    this.options.callbacks.onAssistantComplete(turnId, this.streamItemId(turn, 'assistant', contentIndex), content);
                }
            } else if (deltaType === 'thinking_delta') {
                turn.streamedReasoningIndices.add(contentIndex);
                this.options.callbacks.onReasoningDelta(
                    turnId,
                    this.streamItemId(turn, 'reasoning', contentIndex),
                    recordString(delta, 'delta') ?? '',
                );
            } else if (deltaType === 'thinking_end') {
                turn.streamedReasoningIndices.add(contentIndex);
                const thinking = recordString(delta, 'content') ?? recordString(delta, 'thinking');
                if (thinking !== undefined) {
                    this.options.callbacks.onReasoningComplete(turnId, this.streamItemId(turn, 'reasoning', contentIndex), thinking);
                }
            }
            return;
        }
        if (type === 'tool_execution_start') {
            const toolId = recordString(event, 'toolCallId');
            const name = recordString(event, 'toolName');
            if (!toolId || !name) {
                return;
            }
            turn.toolNames.set(toolId, name);
            const detail = summarizeToolArgs(event.args);
            this.options.callbacks.onToolActivity(turnId, {
                toolId,
                name,
                ...(detail ? { detail } : {}),
                phase: 'running',
            });
            return;
        }
        if (type === 'tool_execution_end') {
            const toolId = recordString(event, 'toolCallId');
            if (!toolId) {
                return;
            }
            const name = turn.toolNames.get(toolId) ?? recordString(event, 'toolName') ?? 'tool';
            turn.toolNames.delete(toolId);
            this.options.callbacks.onToolActivity(turnId, {
                toolId,
                name,
                phase: event.isError === true ? 'failed' : 'completed',
            });
            return;
        }
        if (type === 'message_end') {
            const message = event.message;
            if (recordString(message, 'role') !== 'assistant') {
                return;
            }
            if (isRecord(message) && Array.isArray(message.content)) {
                message.content.forEach((block, index) => {
                    if (!isRecord(block)) {
                        return;
                    }
                    if (block.type === 'text' && typeof block.text === 'string' && !turn.streamedAssistantIndices.has(index)) {
                        this.options.callbacks.onAssistantComplete(turnId, this.streamItemId(turn, 'assistant', index), block.text);
                    } else if (
                        block.type === 'thinking' &&
                        typeof block.thinking === 'string' &&
                        !turn.streamedReasoningIndices.has(index)
                    ) {
                        this.options.callbacks.onReasoningComplete(turnId, this.streamItemId(turn, 'reasoning', index), block.thinking);
                    }
                });
            }
            const usage = extractPiUsage(message);
            if (usage) {
                turn.usage = {
                    inputTokens: (turn.usage?.inputTokens ?? 0) + usage.inputTokens,
                    outputTokens: (turn.usage?.outputTokens ?? 0) + usage.outputTokens,
                    cachedInputTokens: (turn.usage?.cachedInputTokens ?? 0) + (usage.cachedInputTokens ?? 0),
                };
                this.options.callbacks.onUsage(turnId, {
                    inputTokens: turn.usage.inputTokens,
                    outputTokens: turn.usage.outputTokens,
                    ...(turn.usage.cachedInputTokens > 0 ? { cachedInputTokens: turn.usage.cachedInputTokens } : {}),
                });
            }
            if (recordString(message, 'stopReason') === 'error') {
                turn.failure = recordString(message, 'errorMessage') ?? 'Pi reported a model error.';
            } else {
                turn.failure = null;
            }
            turn.messageIndex += 1;
            turn.streamedAssistantIndices.clear();
            turn.streamedReasoningIndices.clear();
            return;
        }
        if (type === 'auto_retry_end') {
            if (event.success === true) {
                turn.failure = null;
            } else if (event.success === false) {
                turn.failure = recordString(event, 'finalError') ?? turn.failure ?? 'Pi reported a model error.';
            }
            return;
        }
        if (type === 'agent_settled') {
            const failure = turn.failure;
            const wasInterrupted = turn.interrupted || event.aborted === true;
            if (this.activeTurn === turn) {
                this.activeTurn = null;
            }
            this.settleTurnWaiters(turn);
            if (wasInterrupted) {
                return;
            }
            if (failure) {
                this.options.callbacks.onError(turnId, new Error(failure));
            } else {
                this.options.callbacks.onTurnCompleted(turnId);
            }
        }
    }

    private handleExit(source: PiRpcClient, message: string) {
        if (this.client !== source) {
            return;
        }
        const wasClosing = this.closing;
        this.closing = true;
        this.client = null;
        const turn = this.activeTurn;
        this.activeTurn = null;
        if (turn) {
            this.settleTurnWaiters(turn);
        }
        if (!wasClosing && !turn?.interrupted) {
            this.options.callbacks.onError(turn?.id ?? null, new Error(message));
        }
    }

    async sendMessage(
        turnId: string,
        text: string,
        attachments: readonly IAgentAssistantImageAttachment[],
        model: string,
        effort: string,
        modelOptions: readonly IAgentAssistantModelOption[] = [],
    ) {
        const turn: IActivePiTurn = {
            id: turnId,
            promptSent: false,
            promptAccepted: false,
            interrupted: false,
            interruptPromise: null,
            failure: null,
            messageIndex: 0,
            streamedAssistantIndices: new Set(),
            streamedReasoningIndices: new Set(),
            toolNames: new Map(),
            usage: null,
            settleWaiters: [],
        };
        this.activeTurn = turn;
        const stillCurrent = () => this.activeTurn === turn && !turn.interrupted && !this.closing;
        try {
            const client = await this.ensureStarted();
            if (!stillCurrent()) {
                return;
            }
            if (model && model !== this.appliedModel) {
                const pair = resolvePiModelPair(model);
                if (!pair) {
                    throw new Error(`Pi model "${model}" must use provider/model format.`);
                }
                await client.request({ type: 'set_model', provider: pair.provider, modelId: pair.modelId }, PI_CONTROL_TIMEOUT_MS);
                this.appliedModel = model;
                // Pi resets thinking to the target model's default on set_model.
                this.appliedThinking = null;
                if (!stillCurrent()) {
                    return;
                }
            }
            const modelInfo = modelOptions.find((candidate) => candidate.id === model);
            const advertisedEfforts = modelInfo?.reasoningEfforts?.map((option) => option.id) ?? [];
            if (effort && advertisedEfforts.includes(effort) && effort !== this.appliedThinking) {
                await client.request({ type: 'set_thinking_level', level: effort }, PI_CONTROL_TIMEOUT_MS);
                this.appliedThinking = effort;
                if (!stillCurrent()) {
                    return;
                }
            }

            const images = attachments
                .map((attachment) => {
                    const parsed = parseAssistantImageDataUrl(attachment.dataUrl);
                    if (!parsed) {
                        return null;
                    }
                    return {
                        type: 'image' as const,
                        data: parsed.base64,
                        mimeType: parsed.mimeType,
                    };
                })
                .filter((image) => image !== null);

            turn.promptSent = true;
            const response = await client.request(
                {
                    type: 'prompt',
                    message: text.trim() ? text : ASSISTANT_IMAGE_ONLY_PROMPT,
                    ...(images.length > 0 ? { images } : {}),
                },
                PI_CONTROL_TIMEOUT_MS,
            );
            turn.promptAccepted = true;
            if (isRecord(response) && response.disposition === 'handled' && this.activeTurn === turn) {
                this.activeTurn = null;
                this.settleTurnWaiters(turn);
                if (!turn.interrupted) {
                    this.options.callbacks.onTurnCompleted(turnId);
                }
            }
        } catch (error) {
            if (this.activeTurn === turn) {
                this.activeTurn = null;
            }
            this.settleTurnWaiters(turn);
            if (turn.interrupted || this.closing) {
                return;
            }
            throw error;
        }
    }

    async interrupt() {
        const turn = this.activeTurn;
        if (!turn) {
            if (this.starting || this.startingClient) {
                await this.retire('while interrupting startup');
            }
            return;
        }
        if (turn.interruptPromise) {
            return turn.interruptPromise;
        }
        turn.interrupted = true;
        const work = (async () => {
            if (!turn.promptSent) {
                if (!this.client) {
                    await this.retire('while interrupting startup');
                    return;
                }
                if (this.activeTurn === turn) {
                    this.activeTurn = null;
                }
                this.settleTurnWaiters(turn);
                return;
            }
            if (!turn.promptAccepted) {
                // Prompt was dispatched but Pi has not acknowledged it yet (may be in preflight).
                // Retire the child before releasing the document grant so it cannot start later.
                await this.retire('while interrupting unaccepted prompt');
                return;
            }
            const client = this.client;
            if (!client) {
                if (this.activeTurn === turn) {
                    this.activeTurn = null;
                }
                this.settleTurnWaiters(turn);
                return;
            }
            const settled = new Promise<void>((resolve) => {
                if (this.activeTurn !== turn) {
                    resolve();
                    return;
                }
                turn.settleWaiters.push(resolve);
            });
            try {
                await client.request({ type: 'abort' }, PI_INTERRUPT_GRACE_MS);
                await waitForBoundedOperation(settled, {
                    timeoutMs: PI_INTERRUPT_GRACE_MS,
                    timeoutError: () => new Error('Pi abort did not settle in time.'),
                });
            } catch {
                if (this.activeTurn === turn) {
                    await this.retire('after unconfirmed interrupt');
                }
            }
        })();
        turn.interruptPromise = work;
        return work;
    }

    async retire(reason: string) {
        this.closing = true;
        const client = this.client;
        const startingClient = this.startingClient;
        const starting = this.starting;
        const turn = this.activeTurn;
        this.client = null;
        this.startingClient = null;
        this.activeTurn = null;
        if (turn) {
            turn.interrupted = true;
            this.settleTurnWaiters(turn);
        }
        const targets = [client, startingClient].filter((target) => target !== null);
        if (targets.length > 0) {
            logger.info('Retiring Pi assistant session', { reason });
            await Promise.all(targets.map((target) => target.shutdown()));
        }
        await starting?.catch(() => undefined);
    }
}
