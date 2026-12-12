#!/usr/bin/env node

import process from 'node:process';

const DEFAULT_EVB_MCP_HOST = '127.0.0.1';
const DEFAULT_EVB_MCP_PORT = '38672';
const EVB_MCP_REQUEST_TIMEOUT_MS = 300_000;
const EVB_MCP_URL = resolveTargetUrl();
const EVB_MCP_TOKEN = process.env.EVB_MCP_TOKEN?.trim() || '';

let inputBuffer = Buffer.alloc(0);
const inFlightByRequestId = new Map();

process.stdin.on('data', (chunk) => {
    inputBuffer = Buffer.concat([inputBuffer, chunk]);
    drainInputBuffer();
});
process.stdin.on('error', (error) => {
    process.stderr.write(`[evb-mcp-proxy] stdin error: ${getErrorMessage(error)}\n`);
});

function drainInputBuffer() {
    while (true) {
        let message;
        try {
            message = readNextMessage();
        } catch (error) {
            writeMessage(
                JSON.stringify({
                    jsonrpc: '2.0',
                    id: null,
                    error: {
                        code: -32700,
                        message: getErrorMessage(error),
                    },
                }),
            );
            continue;
        }
        if (message === null) {
            return;
        }
        if (message.length === 0) {
            continue;
        }
        void dispatchMessage(message);
    }
}

function getCancelledRequestIds(payload) {
    const items = Array.isArray(payload) ? payload : [payload];
    const cancelled = [];
    for (const item of items) {
        if (
            item !== null &&
            typeof item === 'object' &&
            item.method === 'notifications/cancelled' &&
            item.params !== null &&
            typeof item.params === 'object' &&
            (typeof item.params.requestId === 'string' || typeof item.params.requestId === 'number')
        ) {
            cancelled.push(item.params.requestId);
        }
    }
    return cancelled;
}

function parseJsonPayload(message) {
    try {
        return JSON.parse(message.toString('utf8'));
    } catch {
        return undefined;
    }
}

const MAX_JSON_RPC_BATCH_SIZE = 32;

function cancelInFlightRequests(parsed) {
    const cancelledIds = getCancelledRequestIds(parsed);
    for (const cancelledId of cancelledIds) {
        const entry = inFlightByRequestId.get(cancelledId);
        if (entry) {
            entry.cancelled = true;
            entry.controller.abort(new Error('Request cancelled by MCP client.'));
            inFlightByRequestId.delete(cancelledId);
        }
    }
}

async function dispatchMessage(message) {
    const parsed = parseJsonPayload(message);
    if (parsed !== undefined) {
        cancelInFlightRequests(parsed);
    }

    if (Array.isArray(parsed) && parsed.length > 0 && parsed.length <= MAX_JSON_RPC_BATCH_SIZE) {
        const results = await Promise.all(parsed.map((item) => dispatchBatchItem(item)));
        const responses = results.filter((item) => item !== null);
        if (responses.length > 0) {
            writeMessage(JSON.stringify(responses));
        }
        return;
    }

    const requestIds = getRequestIds(message, parsed);
    const entry = createInFlightEntry(requestIds);

    try {
        const response = await forwardMessage(message, entry.controller.signal);
        if (response.length > 0 && !entry.cancelled) {
            writeMessage(response);
        }
    } catch (error) {
        if (entry.cancelled) {
            return;
        }
        const messageText = `EVB Viewer MCP endpoint is unavailable at ${EVB_MCP_URL}: ${getErrorMessage(error)}`;
        for (const id of requestIds) {
            writeMessage(
                JSON.stringify({
                    jsonrpc: '2.0',
                    id,
                    error: {
                        code: -32603,
                        message: messageText,
                    },
                }),
            );
        }
    } finally {
        releaseInFlightEntry(entry);
    }
}

async function dispatchBatchItem(item) {
    if (Array.isArray(item)) {
        return {
            jsonrpc: '2.0',
            id: null,
            error: {
                code: -32600,
                message: 'Invalid Request',
            },
        };
    }
    const requestIds = getRequestIds(null, item);
    const entry = createInFlightEntry(requestIds);
    try {
        const response = await forwardMessage(Buffer.from(JSON.stringify(item), 'utf8'), entry.controller.signal);
        if (response.length === 0 || entry.cancelled) {
            return null;
        }
        return parseJsonPayload(response) ?? null;
    } catch (error) {
        if (entry.cancelled || requestIds.length === 0) {
            return null;
        }
        return {
            jsonrpc: '2.0',
            id: requestIds[0],
            error: {
                code: -32603,
                message: `EVB Viewer MCP endpoint is unavailable at ${EVB_MCP_URL}: ${getErrorMessage(error)}`,
            },
        };
    } finally {
        releaseInFlightEntry(entry);
    }
}

function createInFlightEntry(requestIds) {
    const controller = new AbortController();
    const timeout = setTimeout(() => {
        controller.abort(new Error(`MCP HTTP request timed out after ${EVB_MCP_REQUEST_TIMEOUT_MS}ms`));
    }, EVB_MCP_REQUEST_TIMEOUT_MS);
    timeout.unref?.();

    const trackedIds = requestIds.filter((id) => id !== null);
    const entry = {
        controller,
        timeout,
        trackedIds,
        cancelled: false,
    };
    for (const id of trackedIds) {
        inFlightByRequestId.set(id, entry);
    }
    return entry;
}

function releaseInFlightEntry(entry) {
    clearTimeout(entry.timeout);
    for (const id of entry.trackedIds) {
        if (inFlightByRequestId.get(id) === entry) {
            inFlightByRequestId.delete(id);
        }
    }
}

function isJsonRpcResponseObject(value) {
    return (
        value !== null &&
        typeof value === 'object' &&
        value.jsonrpc === '2.0' &&
        (Object.hasOwn(value, 'result') || Object.hasOwn(value, 'error'))
    );
}

function isJsonRpcResponsePayload(value) {
    if (Array.isArray(value)) {
        return value.length > 0 && value.every(isJsonRpcResponseObject);
    }
    return isJsonRpcResponseObject(value);
}

async function forwardMessage(message, signal) {
    const headers = {
        accept: 'application/json, text/event-stream',
        'content-type': 'application/json',
        ...(EVB_MCP_TOKEN ? { authorization: `Bearer ${EVB_MCP_TOKEN}` } : {}),
    };

    const response = await fetch(EVB_MCP_URL, {
        method: 'POST',
        headers,
        body: message,
        signal,
    });
    const body = Buffer.from(await response.arrayBuffer());
    if (!response.ok) {
        const parsedError = parseJsonPayload(body);
        if (isJsonRpcResponsePayload(parsedError)) {
            return body;
        }
        const detail =
            parsedError && typeof parsedError === 'object' && typeof parsedError.error === 'string'
                ? parsedError.error
                : body.toString('utf8').trim() || response.statusText || 'HTTP error';
        throw new Error(`HTTP ${response.status}: ${detail}`);
    }
    return body;
}

function getRequestIds(message, parsed = parseJsonPayload(message)) {
    if (parsed === undefined) {
        return [null];
    }

    const requests = Array.isArray(parsed) ? parsed : [parsed];
    return requests.flatMap((request) => {
        if (request === null || typeof request !== 'object' || !Object.hasOwn(request, 'id')) {
            return [];
        }
        const { id } = request;
        return id === null || typeof id === 'string' || typeof id === 'number' ? [id] : [null];
    });
}

function readNextMessage() {
    if (inputBuffer.length === 0) {
        return null;
    }

    if (startsWithContentLengthHeader(inputBuffer)) {
        return readNextHeaderFramedMessage();
    }

    const lineEnd = inputBuffer.indexOf('\n');
    if (lineEnd < 0) {
        return null;
    }

    let line = inputBuffer.subarray(0, lineEnd);
    inputBuffer = inputBuffer.subarray(lineEnd + 1);
    if (line.at(-1) === 13) {
        line = line.subarray(0, -1);
    }
    return line;
}

function readNextHeaderFramedMessage() {
    const headerEnd = findHeaderEnd(inputBuffer);
    if (!headerEnd) {
        return null;
    }
    const headerText = inputBuffer.subarray(0, headerEnd.index).toString('utf8');
    const contentLengthMatch = /^Content-Length:\s*(\d+)$/imu.exec(headerText);
    if (!contentLengthMatch) {
        inputBuffer = inputBuffer.subarray(headerEnd.index + headerEnd.length);
        throw new Error('MCP stdio message is missing Content-Length header.');
    }

    const contentLength = Number.parseInt(contentLengthMatch[1], 10);
    const bodyStart = headerEnd.index + headerEnd.length;
    const bodyEnd = bodyStart + contentLength;
    if (inputBuffer.length < bodyEnd) {
        return null;
    }

    const body = inputBuffer.subarray(bodyStart, bodyEnd);
    inputBuffer = inputBuffer.subarray(bodyEnd);
    return body;
}

function findHeaderEnd(buffer) {
    const crlfIndex = buffer.indexOf('\r\n\r\n');
    if (crlfIndex >= 0) {
        return {
            index: crlfIndex,
            length: 4,
        };
    }

    const lfIndex = buffer.indexOf('\n\n');
    if (lfIndex >= 0) {
        return {
            index: lfIndex,
            length: 2,
        };
    }
    return null;
}

function writeMessage(message) {
    const payload = Buffer.isBuffer(message) ? message : Buffer.from(message, 'utf8');
    process.stdout.write(payload);
    if (payload.at(-1) !== 10) {
        process.stdout.write('\n');
    }
}

function startsWithContentLengthHeader(buffer) {
    return buffer.subarray(0, Math.min(buffer.length, 16)).toString('ascii').toLowerCase().startsWith('content-length:');
}

function resolveTargetUrl() {
    const urlArgIndex = process.argv.indexOf('--url');
    const urlArg = urlArgIndex >= 0 ? process.argv[urlArgIndex + 1] : undefined;
    const explicitUrl = urlArg?.trim() || process.env.EVB_MCP_URL?.trim();
    if (explicitUrl) {
        return explicitUrl;
    }

    const host = process.env.EVB_MCP_HOST?.trim() || DEFAULT_EVB_MCP_HOST;
    const port = process.env.EVB_MCP_PORT?.trim() || DEFAULT_EVB_MCP_PORT;
    return `http://${host}:${port}`;
}

function getErrorMessage(error) {
    return error instanceof Error ? error.message : String(error);
}
