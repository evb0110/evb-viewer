import http from 'node:http';

/**
 * EVB Viewer Pi MCP extension.
 * Adapted from T3 Code packages/provider-pi/src/server/mcpExtensionSource.ts (1feecb3713), MIT.
 *
 * Connects Pi directly to EVB Viewer's embedded loopback HTTP MCP server via
 * node:http (bypassing global fetch / HTTP proxy dispatchers and rejecting
 * redirects), registers only EVB's allowlisted document tools, verifies that
 * active and registered tools match that exact allowlist on session_start,
 * emits EVB's per-process verification nonce via setStatus, and exits non-zero
 * on any isolation mismatch.
 */
const PROTOCOL_VERSION = '2025-03-26';
const URL_ENV = 'EVB_MCP_URL';
const TOKEN_ENV = 'EVB_MCP_TOKEN';
const ALLOWED_TOOLS_ENV = 'EVB_MCP_ALLOWED_TOOLS';
const VERIFY_NONCE_ENV = 'EVB_PI_VERIFY_NONCE';
const TOOL_TIMEOUT_ENV = 'EVB_MCP_TOOL_TIMEOUT_MS';
const VERIFY_STATUS_KEY = 'evb-mcp-isolation';
const FAIL_CLOSED_EXIT_CODE = 7;
const STARTUP_TIMEOUT_MS = 10_000;
const DEFAULT_TOOL_CALL_TIMEOUT_MS = 120_000;
const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '::1', '[::1]']);

/** @returns {number} */
function resolveToolCallTimeoutMs() {
    const raw = process.env[TOOL_TIMEOUT_ENV]?.trim();
    if (!raw) {
        return DEFAULT_TOOL_CALL_TIMEOUT_MS;
    }
    const parsed = Number(raw);
    return Number.isFinite(parsed) && parsed > 0 ? Math.trunc(parsed) : DEFAULT_TOOL_CALL_TIMEOUT_MS;
}

const TOOL_CALL_TIMEOUT_MS = resolveToolCallTimeoutMs();

/** @param {string} rawUrl */
function parseLoopbackEndpoint(rawUrl) {
    let parsed;
    try {
        parsed = new URL(rawUrl);
    } catch {
        throw new Error('EVB_MCP_URL is not a valid URL.');
    }
    if (parsed.protocol !== 'http:' || !LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase())) {
        throw new Error('EVB_MCP_URL must use http:// on a loopback address.');
    }
    return parsed;
}

/** @param {Record<string, unknown> | undefined} schema */
function normalizeObjectSchema(schema) {
    if (typeof schema === 'object' && schema !== null && !Array.isArray(schema)) {
        return {
            ...schema,
            type: schema.type ?? 'object',
            ...(schema.properties === undefined && schema.oneOf === undefined && schema.anyOf === undefined ? { properties: {} } : {}),
        };
    }
    return {
        type: 'object',
        properties: {},
        additionalProperties: true,
    };
}

/** @param {unknown} result */
function isMcpToolError(result) {
    return typeof result === 'object' && result !== null && 'isError' in result && result.isError === true;
}

/** @param {unknown} result */
function toPiModelContent(result) {
    if (result === null || result === undefined) {
        return [];
    }
    if (typeof result !== 'object') {
        return [{ type: 'text', text: String(result) }];
    }
    const record = /** @type {Record<string, unknown>} */ (result);
    /** @type {Array<{type: 'text', text: string} | {type: 'image', data: string, mimeType: string}>} */
    const content = [];
    if (Array.isArray(record.content)) {
        for (const part of record.content) {
            if (part?.type === 'text' && typeof part.text === 'string') {
                content.push({ type: 'text', text: part.text });
            } else if (part?.type === 'image' && typeof part.data === 'string' && typeof part.mimeType === 'string') {
                content.push({ type: 'image', data: part.data, mimeType: part.mimeType });
            }
        }
    }
    if (content.length === 0) {
        content.push({
            type: 'text',
            text: JSON.stringify(record.structuredContent ?? result),
        });
    }
    return content;
}

/**
 * Direct loopback HTTP POST via node:http so Pi's global fetch proxy dispatcher
 * can never intercept the MCP bearer token and redirects are never followed.
 * @param {URL} endpoint
 * @param {Record<string, string>} requestHeaders
 * @param {string} payload
 * @param {AbortSignal} signal
 * @returns {Promise<{statusCode: number; headers: http.IncomingHttpHeaders; body: string}>}
 */
function postLoopbackJson(endpoint, requestHeaders, payload, signal) {
    return new Promise((resolve, reject) => {
        if (signal.aborted) {
            reject(signal.reason instanceof Error ? signal.reason : new Error('EVB MCP request aborted.'));
            return;
        }
        const bodyBuffer = Buffer.from(payload, 'utf8');
        let settled = false;
        /** @param {(value: any) => void} fn @param {any} value */
        const finish = (fn, value) => {
            if (settled) {
                return;
            }
            settled = true;
            signal.removeEventListener('abort', onAbort);
            fn(value);
        };
        const req = http.request(
            {
                protocol: endpoint.protocol,
                hostname: endpoint.hostname.replace(/^\[|\]$/gu, ''),
                port: endpoint.port || 80,
                path: `${endpoint.pathname}${endpoint.search}`,
                method: 'POST',
                agent: false,
                headers: {
                    ...requestHeaders,
                    'content-length': String(bodyBuffer.byteLength),
                },
            },
            (res) => {
                const statusCode = res.statusCode ?? 0;
                if (statusCode >= 300 && statusCode < 400) {
                    res.resume();
                    finish(reject, new Error(`EVB MCP refused redirect (${statusCode}).`));
                    return;
                }
                /** @type {Buffer[]} */
                const chunks = [];
                res.on('data', (chunk) => chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)));
                res.on('error', (error) => finish(reject, error));
                res.on('end', () => {
                    finish(resolve, {
                        statusCode,
                        headers: res.headers,
                        body: Buffer.concat(chunks).toString('utf8'),
                    });
                });
            },
        );
        const onAbort = () => {
            const reason = signal.reason instanceof Error ? signal.reason : new Error('EVB MCP request aborted.');
            req.destroy(reason);
            finish(reject, reason);
        };
        signal.addEventListener('abort', onAbort, { once: true });
        req.on('error', (error) => finish(reject, error));
        req.end(bodyBuffer);
    });
}

/** @param {URL} endpoint @param {string} token */
function createMcpClient(endpoint, token) {
    let nextId = 1;
    /** @type {string | undefined} */
    let sessionId;

    const headers = () => ({
        accept: 'application/json',
        authorization: token.startsWith('Bearer ') ? token : `Bearer ${token}`,
        'content-type': 'application/json',
        'mcp-protocol-version': PROTOCOL_VERSION,
        ...(sessionId ? { 'mcp-session-id': sessionId } : {}),
    });

    /** @param {string} method @param {unknown} params @param {AbortSignal} signal */
    const request = async (method, params, signal) => {
        const id = nextId++;
        const response = await postLoopbackJson(endpoint, headers(), JSON.stringify({ jsonrpc: '2.0', id, method, params }), signal).catch(
            (error) => {
                if (method === 'tools/call' && (signal.aborted || error.code === 'ECONNRESET' || error.code === 'EPIPE')) {
                    throw new Error('Result unknown: no tool reply was received. Check the document before retrying.', { cause: error });
                }
                throw error;
            },
        );
        const nextSession = response.headers['mcp-session-id'];
        if (typeof nextSession === 'string' && nextSession) {
            sessionId = nextSession;
        }
        if (response.statusCode < 200 || response.statusCode >= 300) {
            throw new Error(`EVB MCP ${method} failed (${response.statusCode}): ${response.body.slice(0, 400)}`);
        }
        if (!response.body) {
            return undefined;
        }
        const parsed = JSON.parse(response.body);
        if (parsed.error) {
            throw new Error(parsed.error.message ?? `EVB MCP ${method} returned an error.`);
        }
        return parsed.result;
    };

    /** @param {string} method @param {unknown} params @param {AbortSignal} signal */
    const notify = async (method, params, signal) => {
        await postLoopbackJson(endpoint, headers(), JSON.stringify({ jsonrpc: '2.0', method, params }), signal);
    };

    return {
        /** @param {AbortSignal} signal */
        async connect(signal) {
            await request(
                'initialize',
                {
                    protocolVersion: PROTOCOL_VERSION,
                    capabilities: {},
                    clientInfo: { name: 'evb-pi-mcp', version: '1.0.0' },
                },
                signal,
            );
            await notify('notifications/initialized', {}, signal).catch(() => undefined);
        },
        /** @param {AbortSignal} signal */
        async listTools(signal) {
            const tools = [];
            /** @type {string | undefined} */
            let cursor;
            do {
                const result = await request('tools/list', cursor === undefined ? {} : { cursor }, signal);
                if (Array.isArray(result?.tools)) {
                    tools.push(...result.tools);
                }
                cursor = typeof result?.nextCursor === 'string' && result.nextCursor ? result.nextCursor : undefined;
            } while (cursor);
            return tools;
        },
        /** @param {string} name @param {Record<string, unknown>} args @param {AbortSignal | undefined} signal */
        callTool(name, args, signal) {
            if (signal) {
                signal.throwIfAborted();
            }
            const timeoutSignal = AbortSignal.timeout(TOOL_CALL_TIMEOUT_MS);
            const combinedSignal = signal ? AbortSignal.any([signal, timeoutSignal]) : timeoutSignal;
            return request('tools/call', { name, arguments: args }, combinedSignal);
        },
    };
}

/** @param {string} reason */
function failClosed(reason) {
    process.stderr.write(`EVB Pi tool isolation failed: ${reason}\n`);
    process.exit(FAIL_CLOSED_EXIT_CODE);
}

/**
 * @param {string[]} toolNames
 * @param {Set<string>} allowedSet
 * @param {string[]} allowedList
 * @param {string} surfaceLabel
 */
function verifyExactToolSurface(toolNames, allowedSet, allowedList, surfaceLabel) {
    const seen = new Set(toolNames);
    const unexpected = toolNames.filter((name) => !allowedSet.has(name));
    const missing = allowedList.filter((name) => !seen.has(name));
    if (unexpected.length > 0 || missing.length > 0) {
        failClosed(
            [
                ...(unexpected.length > 0 ? [`unexpected ${surfaceLabel} (${unexpected.join(', ')})`] : []),
                ...(missing.length > 0 ? [`missing ${surfaceLabel} (${missing.join(', ')})`] : []),
            ].join('; '),
        );
    }
}

/** @param {any} pi */
export default async function evbPiMcpExtension(pi) {
    const rawEndpoint = process.env[URL_ENV]?.trim();
    const token = process.env[TOKEN_ENV]?.trim();
    const verifyNonce = process.env[VERIFY_NONCE_ENV]?.trim();
    const allowedList = (process.env[ALLOWED_TOOLS_ENV] ?? '')
        .split(',')
        .map((entry) => entry.trim())
        .filter(Boolean);
    if (!rawEndpoint || !token || !verifyNonce || allowedList.length === 0) {
        failClosed('missing EVB_MCP_URL, EVB_MCP_TOKEN, EVB_PI_VERIFY_NONCE, or EVB_MCP_ALLOWED_TOOLS.');
        return;
    }

    let endpoint;
    try {
        endpoint = parseLoopbackEndpoint(rawEndpoint);
    } catch (error) {
        failClosed(error instanceof Error ? error.message : String(error));
        return;
    }

    const allowedSet = new Set(allowedList);
    const client = createMcpClient(endpoint, token);
    let catalog;
    try {
        const signal = AbortSignal.timeout(STARTUP_TIMEOUT_MS);
        await client.connect(signal);
        catalog = await client.listTools(signal);
    } catch (error) {
        failClosed(error instanceof Error ? error.message : String(error));
        return;
    }

    const registeredNames = new Set();
    for (const tool of catalog) {
        if (!tool || typeof tool.name !== 'string' || !allowedSet.has(tool.name) || registeredNames.has(tool.name)) {
            continue;
        }
        registeredNames.add(tool.name);
        pi.registerTool({
            name: tool.name,
            label: typeof tool.title === 'string' && tool.title ? tool.title : tool.name,
            description: typeof tool.description === 'string' && tool.description ? tool.description : tool.name,
            parameters: normalizeObjectSchema(tool.inputSchema),
            /**
             * @param {string} _toolCallId
             * @param {Record<string, unknown>} params
             * @param {AbortSignal | undefined} signal
             */
            async execute(_toolCallId, params, signal) {
                const result = await client.callTool(tool.name, params && typeof params === 'object' ? params : {}, signal);
                const content = toPiModelContent(result);
                const isError = isMcpToolError(result);
                if (isError && !content.some((part) => part.type === 'text' && part.text.length > 0)) {
                    content.push({ type: 'text', text: `EVB MCP tool ${tool.name} returned an error.` });
                }
                return {
                    content,
                    details: { server: 'evb-viewer', tool: tool.name },
                    ...(isError ? { isError: true } : {}),
                };
            },
        });
    }

    const missingFromCatalog = allowedList.filter((name) => !registeredNames.has(name));
    if (missingFromCatalog.length > 0) {
        failClosed(`missing expected EVB tools (${missingFromCatalog.join(', ')}).`);
        return;
    }

    /** @param {unknown} _event @param {any} ctx */
    const onSessionStart = async (_event, ctx) => {
        if (typeof pi.getActiveTools !== 'function' || typeof pi.getAllTools !== 'function') {
            failClosed('Pi runtime does not expose both getActiveTools() and getAllTools().');
            return;
        }
        /** @type {string[]} */
        const active = pi.getActiveTools();
        verifyExactToolSurface(active, allowedSet, allowedList, 'active tools');
        /** @type {Array<{name?: unknown}>} */
        const allTools = pi.getAllTools();
        const allNames = allTools.map((entry) => (typeof entry?.name === 'string' ? entry.name : '')).filter(Boolean);
        verifyExactToolSurface(allNames, allowedSet, allowedList, 'registered tools');
        ctx?.ui?.setStatus?.(VERIFY_STATUS_KEY, verifyNonce);
    };

    pi.on('session_start', onSessionStart);
}
