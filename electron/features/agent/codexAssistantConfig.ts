import { ASSISTANT_MCP_TOOLS } from '@contracts/mcp/mcpToolPolicy';

export { ASSISTANT_MCP_TOOLS };

export const ASSISTANT_IMAGE_ONLY_PROMPT = 'Please answer using the attached image.';
// Bump when embedded assistant MCP tool names, annotations, or policy semantics change.
export const ASSISTANT_MCP_CONTRACT_VERSION = 4;
export const ASSISTANT_MCP_SERVER_NAME = `evb_viewer_embedded_v${ASSISTANT_MCP_CONTRACT_VERSION}`;
export const ASSISTANT_MCP_TOKEN_ENV = 'EVB_MCP_TOKEN';
export const ASSISTANT_MODEL_CONFIG_DIR = 'assistant';
export const ASSISTANT_MCP_TOOL_TIMEOUT_SECONDS = 300;

function tomlString(value: string) {
    return JSON.stringify(value);
}

const DISABLED_CODEX_FEATURES = ['apps', 'memories', 'multi_agent', 'shell_tool', 'unified_exec', 'shell_snapshot', 'hooks'] as const;

/** What an instance's own Codex configuration would add to EVB's tool surface. */
export interface ICodexUserToolConfig {
    mcpServers: string[];
    plugins: string[];
}

const DOTTED_KEY_SEGMENT = /^[A-Za-z0-9_@-]+$/u;

export function readCodexUserToolConfig(configReadResponse: unknown): ICodexUserToolConfig {
    const config =
        typeof configReadResponse === 'object' && configReadResponse !== null
            ? (configReadResponse as { config?: unknown }).config
            : undefined;
    const record = typeof config === 'object' && config !== null ? (config as Record<string, unknown>) : {};
    const keys = (value: unknown) => (typeof value === 'object' && value !== null ? Object.keys(value) : []);
    return {
        mcpServers: keys(record.mcp_servers).filter((name) => name !== ASSISTANT_MCP_SERVER_NAME),
        plugins: keys(record.plugins),
    };
}

function readOptionalNullableString(value: unknown): string | null | undefined {
    if (value === undefined || value === null) {
        return value;
    }
    return typeof value === 'string' ? value : undefined;
}

/**
 * Adapted from T3 Code apps/server/src/provider/CodexProvider.ts (1feecb3713), MIT.
 * Null is Codex's auth-dependent OpenAI default; undefined is a route that cannot be read.
 */
function codexRouteBaseUrl(configReadResponse: unknown): string | null | undefined {
    const config =
        typeof configReadResponse === 'object' && configReadResponse !== null
            ? (configReadResponse as { config?: unknown }).config
            : undefined;
    if (typeof config !== 'object' || config === null || Array.isArray(config)) {
        return undefined;
    }
    const record = config as Record<string, unknown>;
    const modelProviderRaw = record.model_provider;
    if (modelProviderRaw !== undefined && modelProviderRaw !== null && typeof modelProviderRaw !== 'string') {
        return undefined;
    }
    const providerId = modelProviderRaw ?? 'openai';
    if (providerId === 'openai') {
        const openaiBaseUrl = record.openai_base_url;
        if (openaiBaseUrl !== undefined && openaiBaseUrl !== null && typeof openaiBaseUrl !== 'string') {
            return undefined;
        }
        return openaiBaseUrl || null;
    }
    const modelProviders = record.model_providers;
    if (typeof modelProviders !== 'object' || modelProviders === null || Array.isArray(modelProviders)) {
        return undefined;
    }
    const provider = (modelProviders as Record<string, unknown>)[providerId];
    if (typeof provider !== 'object' || provider === null || Array.isArray(provider)) {
        return undefined;
    }
    const baseUrlRaw = (provider as Record<string, unknown>).base_url;
    if (baseUrlRaw !== undefined && baseUrlRaw !== null && typeof baseUrlRaw !== 'string') {
        return undefined;
    }
    return readOptionalNullableString(baseUrlRaw) ?? null;
}

/** Adapted from T3 Code apps/server/src/provider/CodexProvider.ts (1feecb3713), MIT. */
function routesToNativeOpenai(configReadResponse: unknown): boolean {
    const baseUrl = codexRouteBaseUrl(configReadResponse);
    if (baseUrl === undefined) {
        return false;
    }
    if (baseUrl === null) {
        return true;
    }
    if (!URL.canParse(baseUrl)) {
        return false;
    }
    const url = new URL(baseUrl);
    return url.protocol === 'https:' && (url.hostname === 'api.openai.com' || url.hostname === 'chatgpt.com');
}

/**
 * Adapted from T3 Code apps/server/src/provider/CodexProvider.ts (1feecb3713), MIT.
 * Returns the origin of the custom HTTP(S) endpoint Codex sends model requests to, if any.
 */
export function codexCustomEndpoint(configReadResponse: unknown): string | undefined {
    const baseUrl = codexRouteBaseUrl(configReadResponse);
    if (!baseUrl || !URL.canParse(baseUrl)) {
        return undefined;
    }
    const url = new URL(baseUrl);
    return /^https?:$/u.test(url.protocol) && !routesToNativeOpenai(configReadResponse) ? url.origin : undefined;
}

/**
 * Per-process overrides that turn an instance's real Codex home into EVB's
 * document assistant. Codex merges `-c` tables, so every MCP server and
 * plugin of the user's own configuration is disabled by name before EVB's
 * server is added. The runtime still verifies the result after startup.
 */
export function createCodexIsolationArgs(serverUrl: string, reasoningEffort: string | undefined, userTools: ICodexUserToolConfig) {
    const enabledTools = ASSISTANT_MCP_TOOLS.map(tomlString).join(', ');
    const overrides = [
        ...userTools.mcpServers.filter((name) => DOTTED_KEY_SEGMENT.test(name)).map((name) => `mcp_servers.${name}.enabled=false`),
        ...userTools.plugins.filter((name) => DOTTED_KEY_SEGMENT.test(name)).map((name) => `plugins.${name}.enabled=false`),
        ...DISABLED_CODEX_FEATURES.map((feature) => `features.${feature}=false`),
        ...(reasoningEffort ? [`model_reasoning_effort=${tomlString(reasoningEffort)}`] : []),
        'web_search="disabled"',
        'sandbox_mode="read-only"',
        'approval_policy="never"',
        'project_doc_max_bytes=0',
        'default_permissions="evb-mcp-only"',
        'permissions.evb-mcp-only.filesystem={":minimal"="read"}',
        'permissions.evb-mcp-only.network={enabled=false}',
        `mcp_servers.${ASSISTANT_MCP_SERVER_NAME}={url=${tomlString(serverUrl)},bearer_token_env_var=${tomlString(ASSISTANT_MCP_TOKEN_ENV)},tool_timeout_sec=${ASSISTANT_MCP_TOOL_TIMEOUT_SECONDS},enabled_tools=[${enabledTools}]}`,
    ];
    return overrides.flatMap((override) => ['-c', override]);
}

/**
 * Reads one page of `mcpServerStatus/list`: the servers other than EVB's that
 * still expose tools, and the cursor of the next page. A response that is not
 * in the documented shape throws, so isolation fails closed.
 */
export function readCodexMcpStatusPage(response: unknown) {
    const record =
        typeof response === 'object' && response !== null
            ? (response as {
                  data?: unknown;
                  nextCursor?: unknown;
              })
            : null;
    if (
        !record ||
        !Array.isArray(record.data) ||
        (record.nextCursor !== undefined && record.nextCursor !== null && typeof record.nextCursor !== 'string')
    ) {
        throw new Error('Codex returned an unreadable MCP server status, so EVB Assistant cannot confirm which tools are available.');
    }
    const leaks: string[] = [];
    for (const server of record.data as unknown[]) {
        const entry =
            typeof server === 'object' && server !== null
                ? (server as {
                      name?: unknown;
                      tools?: unknown;
                  })
                : null;
        if (
            !entry ||
            typeof entry.name !== 'string' ||
            typeof entry.tools !== 'object' ||
            entry.tools === null ||
            Array.isArray(entry.tools)
        ) {
            throw new Error('Codex returned an unreadable MCP server status, so EVB Assistant cannot confirm which tools are available.');
        }
        const toolCount = Object.keys(entry.tools).length;
        if (entry.name !== ASSISTANT_MCP_SERVER_NAME && toolCount > 0) {
            leaks.push(entry.name);
        }
    }
    return {
        leaks,
        nextCursor: typeof record.nextCursor === 'string' && record.nextCursor.length > 0 ? record.nextCursor : null,
    };
}
