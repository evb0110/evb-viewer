import {describe, expect, it} from 'vitest';
import {spawn} from 'node:child_process';
import {createServer} from 'node:http';
import {once} from 'node:events';

interface IProxyClient {
    send(message: Record<string, unknown>): void;
    sendRaw(payload: string): void;
    waitForResponse(id: string | number): Promise<IProxyResponse>;
    stop(): Promise<void>;
}

interface IProxyResponse {
    id?: string | number | null;
    result?: unknown;
    error?: unknown;
}

interface IReceivedMessage {
    authorization: string | undefined;
    message: Record<string, unknown>;
}

function asRecord(value: unknown): Record<string, unknown> {
    expect(value).toBeTypeOf('object');
    expect(value).not.toBeNull();
    return value as Record<string, unknown>;
}

function createProxyClient(url: string, token = 'proxy-test-token'): IProxyClient {
    const child = spawn(process.execPath, ['scripts/evb-mcp-proxy.mjs', '--url', url], {
        cwd: process.cwd(),
        env: {
            ...process.env,
            EVB_MCP_TOKEN: token,
        },
        stdio: ['pipe', 'pipe', 'pipe'],
    });

    let buffer = '';
    const responses: IProxyResponse[] = [];
    const listeners = new Set<() => void>();

    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (chunk: string) => {
        buffer += chunk;
        while (true) {
            const lineEnd = buffer.indexOf('\n');
            if (lineEnd < 0) {
                break;
            }
            const line = buffer.slice(0, lineEnd).trim();
            buffer = buffer.slice(lineEnd + 1);
            if (line) {
                responses.push(JSON.parse(line) as IProxyResponse);
                for (const listener of listeners) {
                    listener();
                }
            }
        }
    });
    child.stderr.resume();

    return {
        send(message: Record<string, unknown>) {
            child.stdin.write(`${JSON.stringify(message)}\n`);
        },
        sendRaw(payload: string) {
            child.stdin.write(payload);
        },
        async waitForResponse(id: string | number) {
            const existing = responses.find((response) => response.id === id);
            if (existing) {
                return existing;
            }

            return new Promise<IProxyResponse>((resolve, reject) => {
                const timeout = setTimeout(() => {
                    listeners.delete(check);
                    reject(new Error(`Timed out waiting for MCP response ${id}.`));
                }, 2000);
                const check = () => {
                    const response = responses.find((candidate) => candidate.id === id);
                    if (!response) {
                        return;
                    }
                    clearTimeout(timeout);
                    listeners.delete(check);
                    resolve(response);
                };
                listeners.add(check);
            });
        },
        async stop() {
            const exited = once(child, 'exit');
            child.stdin.end();
            const stopped = await Promise.race([
                exited.then(() => true),
                new Promise<false>((resolve) => setTimeout(() => resolve(false), 1000)),
            ]);
            if (!stopped) {
                child.kill();
                await once(child, 'exit');
            }
        },
    };
}

async function createMcpEndpoint() {
    const requests: IReceivedMessage[] = [];
    const tools = Array.from({length: 15}, (_, index) => ({
        name: `server-owned-tool-${index + 1}`,
        inputSchema: {type: 'object'},
    }));
    const server = createServer((request, response) => {
        let body = '';
        request.setEncoding('utf8');
        request.on('data', (chunk: string) => {
            body += chunk;
        });
        request.on('end', () => {
            const message = JSON.parse(body) as Record<string, unknown>;
            requests.push({
                authorization: request.headers.authorization?.toString(),
                message,
            });
            if (message.method === 'notifications/initialized') {
                response.writeHead(202, {Connection: 'close'});
                response.end();
                return;
            }

            let result: unknown = {};
            switch (message.method) {
                case 'initialize':
                    result = {
                        protocolVersion: '2025-11-25',
                        capabilities: {},
                        serverInfo: {name: 'server-owned-name'},
                    };
                    break;
                case 'tools/list':
                    result = {tools};
                    break;
                case 'resources/templates/list':
                    result = {resourceTemplates: [{name: 'server-owned-resource'}]};
                    break;
                case 'prompts/list':
                    result = {prompts: [{name: 'server-owned-prompt'}]};
                    break;
                case 'tools/call':
                    result = {
                        content: [
                            {
                                type: 'text',
                                text: 'server-owned tool result',
                            },
                        ],
                    };
                    break;
            }
            response.writeHead(200, {
                Connection: 'close',
                'Content-Type': 'application/json',
            });
            response.end(
                JSON.stringify({
                    jsonrpc: '2.0',
                    id: message.id,
                    result,
                }),
            );
        });
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('The MCP test endpoint did not bind a TCP port.');
    }

    return {
        requests,
        tools,
        url: `http://127.0.0.1:${address.port}`,
        async close() {
            await new Promise<void>((resolve, reject) => {
                server.close((error) => (error ? reject(error) : resolve()));
            });
        },
    };
}

describe('evb-mcp-proxy', () => {
    it('relays MCP requests and server responses over newline-delimited stdio', async () => {
        const endpoint = await createMcpEndpoint();
        const client = createProxyClient(endpoint.url);

        try {
            client.send({
                jsonrpc: '2.0',
                id: 1,
                method: 'initialize',
                params: {protocolVersion: '2025-11-25'},
            });
            const initialized = await client.waitForResponse(1);
            expect(asRecord(asRecord(initialized.result).serverInfo).name).toBe('server-owned-name');

            client.send({
                jsonrpc: '2.0',
                method: 'notifications/initialized',
            });
            client.send({
                jsonrpc: '2.0',
                id: 2,
                method: 'tools/list',
            });
            client.send({
                jsonrpc: '2.0',
                id: 3,
                method: 'resources/templates/list',
            });
            client.send({
                jsonrpc: '2.0',
                id: 4,
                method: 'prompts/list',
            });
            client.send({
                jsonrpc: '2.0',
                id: 5,
                method: 'tools/call',
                params: {
                    name: 'server-owned-tool-15',
                    arguments: {},
                },
            });

            const listed = asRecord((await client.waitForResponse(2)).result);
            const listedTools = listed.tools as Array<{name: string}>;
            expect(listedTools).toEqual(endpoint.tools);
            expect(asRecord((await client.waitForResponse(3)).result).resourceTemplates).toEqual([{name: 'server-owned-resource'}]);
            expect(asRecord((await client.waitForResponse(4)).result).prompts).toEqual([{name: 'server-owned-prompt'}]);
            expect(asRecord((await client.waitForResponse(5)).result).content).toEqual([
                {
                    type: 'text',
                    text: 'server-owned tool result',
                },
            ]);

            expect(endpoint.requests.map(({message}) => message.method)).toEqual(
                expect.arrayContaining([
                    'initialize',
                    'notifications/initialized',
                    'tools/list',
                    'resources/templates/list',
                    'prompts/list',
                    'tools/call',
                ]),
            );
            expect(endpoint.requests.every(({authorization}) => authorization === 'Bearer proxy-test-token')).toBe(true);
        } finally {
            await client.stop();
            await endpoint.close();
        }
    });

    it('returns a generic JSON-RPC error when the Electron endpoint is down', async () => {
        const client = createProxyClient('http://127.0.0.1:9');

        try {
            client.send({
                jsonrpc: '2.0',
                id: 'offline',
                method: 'tools/call',
                params: {
                    name: 'unknown-to-proxy',
                    arguments: {},
                },
            });

            const response = await client.waitForResponse('offline');
            expect(response).toMatchObject({
                id: 'offline',
                error: {code: -32603},
            });
            expect(asRecord(response.error).message).toContain('endpoint is unavailable');
            expect(response).not.toHaveProperty('result');
        } finally {
            await client.stop();
        }
    });

    it('recovers after malformed Content-Length input and relays the next frame', async () => {
        const endpoint = await createMcpEndpoint();
        const client = createProxyClient(endpoint.url);

        try {
            client.sendRaw('Content-Length: nope\r\n\r\n');
            const message = JSON.stringify({
                jsonrpc: '2.0',
                id: 'after-bad-frame',
                method: 'ping',
            });
            client.sendRaw(`Content-Length: ${Buffer.byteLength(message)}\r\n\r\n${message}`);

            await expect(client.waitForResponse('after-bad-frame')).resolves.toMatchObject({
                id: 'after-bad-frame',
                result: {},
            });
            expect(endpoint.requests.map(({message: request}) => request.method)).toContain('ping');
        } finally {
            await client.stop();
            await endpoint.close();
        }
    });

    it('returns a correlated JSON-RPC error when the HTTP endpoint rejects a request with 401', async () => {
        const server = createServer((request, response) => {
            request.resume();
            request.on('end', () => {
                response.writeHead(401, {
                    Connection: 'close',
                    'Content-Type': 'application/json',
                });
                response.end(JSON.stringify({error: 'Unauthorized.'}));
            });
        });
        server.listen(0, '127.0.0.1');
        await once(server, 'listening');
        const address = server.address();
        if (!address || typeof address === 'string') {
            throw new Error('Expected TCP address.');
        }
        const client = createProxyClient(`http://127.0.0.1:${address.port}`, 'wrong-token');

        try {
            client.send({
                jsonrpc: '2.0',
                id: 'auth-fail',
                method: 'tools/list',
            });

            const response = await client.waitForResponse('auth-fail');
            expect(response).toMatchObject({
                id: 'auth-fail',
                error: {code: -32603},
            });
            expect(asRecord(response.error).message).toContain('401');
        } finally {
            await client.stop();
            await new Promise<void>((resolve) => server.close(() => resolve()));
        }
    });

    it('forwards a valid HTTP 400 JSON-RPC error envelope verbatim without rewriting it as unavailable', async () => {
        const server = createServer((request, response) => {
            request.resume();
            request.on('end', () => {
                response.writeHead(400, {
                    Connection: 'close',
                    'Content-Type': 'application/json',
                });
                response.end(
                    JSON.stringify({
                        jsonrpc: '2.0',
                        id: null,
                        error: {
                            code: -32600,
                            message: 'JSON-RPC batch is too large.',
                        },
                    }),
                );
            });
        });
        server.listen(0, '127.0.0.1');
        await once(server, 'listening');
        const address = server.address();
        if (!address || typeof address === 'string') {
            throw new Error('Expected TCP address.');
        }

        const child = spawn(process.execPath, ['scripts/evb-mcp-proxy.mjs', '--url', `http://127.0.0.1:${address.port}`], {
            cwd: process.cwd(),
            env: {
                ...process.env,
                EVB_MCP_TOKEN: 'proxy-test-token',
            },
            stdio: ['pipe', 'pipe', 'pipe'],
        });
        const lines: string[] = [];
        const firstLine = Promise.withResolvers<string>();
        let buffer = '';
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk: string) => {
            buffer += chunk;
            while (buffer.includes('\n')) {
                const end = buffer.indexOf('\n');
                const line = buffer.slice(0, end).trim();
                buffer = buffer.slice(end + 1);
                if (line) {
                    lines.push(line);
                    firstLine.resolve(line);
                }
            }
        });
        child.stderr.resume();

        try {
            const batch = Array.from({length: 33}, (_, index) => ({
                jsonrpc: '2.0',
                id: index + 1,
                method: 'tools/list',
            }));
            child.stdin.write(`${JSON.stringify(batch)}\n`);
            const raw = await Promise.race([
                firstLine.promise,
                new Promise<never>((_resolve, reject) => setTimeout(() => reject(new Error('Timed out waiting for 400 error')), 2000)),
            ]);
            expect(JSON.parse(raw)).toEqual({
                jsonrpc: '2.0',
                id: null,
                error: {
                    code: -32600,
                    message: 'JSON-RPC batch is too large.',
                },
            });
            expect(lines).toHaveLength(1);
        } finally {
            child.stdin.end();
            await once(child, 'exit');
            await new Promise<void>((resolve) => server.close(() => resolve()));
        }
    });

    it('rejects array-valued batch items with -32600 without forwarding nested batches', async () => {
        const endpoint = await createMcpEndpoint();
        const child = spawn(process.execPath, ['scripts/evb-mcp-proxy.mjs', '--url', endpoint.url], {
            cwd: process.cwd(),
            env: {
                ...process.env,
                EVB_MCP_TOKEN: 'proxy-test-token',
            },
            stdio: ['pipe', 'pipe', 'pipe'],
        });
        const reply = Promise.withResolvers<string>();
        let buffer = '';
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk: string) => {
            buffer += chunk;
            if (buffer.includes('\n')) {
                reply.resolve(buffer.slice(0, buffer.indexOf('\n')).trim());
            }
        });
        child.stderr.resume();

        try {
            child.stdin.write(
                `${JSON.stringify([
                    [
                        {
                            jsonrpc: '2.0',
                            id: 1,
                            method: 'tools/list',
                        },
                    ],
                ])}\n`,
            );
            const raw = await Promise.race([
                reply.promise,
                new Promise<never>((_resolve, reject) =>
                    setTimeout(() => reject(new Error('Timed out waiting for invalid batch reply')), 2000),
                ),
            ]);
            expect(JSON.parse(raw)).toEqual([
                {
                    jsonrpc: '2.0',
                    id: null,
                    error: {
                        code: -32600,
                        message: 'Invalid Request',
                    },
                },
            ]);
            expect(endpoint.requests).toHaveLength(0);
        } finally {
            const exited = once(child, 'exit');
            child.stdin.end();
            const stopped = await Promise.race([
                exited.then(() => true),
                new Promise<false>((resolve) => setTimeout(() => resolve(false), 1000)),
            ]);
            if (!stopped) {
                child.kill();
                await exited;
            }
            await endpoint.close();
        }
    });

    it('aborts an in-flight HTTP request when notifications/cancelled arrives', async () => {
        const started = Promise.withResolvers<undefined>();
        const aborted = Promise.withResolvers<undefined>();
        const server = createServer((request, response) => {
            let body = '';
            request.setEncoding('utf8');
            request.on('data', (chunk: string) => {
                body += chunk;
            });
            request.on('end', () => {
                const message = JSON.parse(body) as {method?: string};
                if (message.method === 'notifications/cancelled') {
                    response.writeHead(202, {Connection: 'close'});
                    response.end();
                    return;
                }
                started.resolve(undefined);
                response.on('close', () => {
                    if (!response.writableEnded) {
                        aborted.resolve(undefined);
                    }
                });
            });
        });
        server.listen(0, '127.0.0.1');
        await once(server, 'listening');
        const address = server.address();
        if (!address || typeof address === 'string') {
            throw new Error('Expected TCP address.');
        }
        const client = createProxyClient(`http://127.0.0.1:${address.port}`);

        try {
            client.send({
                jsonrpc: '2.0',
                id: 'slow-1',
                method: 'tools/call',
                params: {
                    name: 'slow',
                    arguments: {},
                },
            });
            await Promise.race([
                started.promise,
                new Promise<never>((_resolve, reject) => setTimeout(() => reject(new Error('HTTP request did not start')), 2000)),
            ]);
            client.send({
                jsonrpc: '2.0',
                method: 'notifications/cancelled',
                params: {requestId: 'slow-1'},
            });
            await Promise.race([
                aborted.promise,
                new Promise<never>((_resolve, reject) => setTimeout(() => reject(new Error('HTTP request was not aborted')), 2000)),
            ]);
        } finally {
            await client.stop();
            await new Promise<void>((resolve) => server.close(() => resolve()));
        }
    });

    it('cancels only the targeted item in a JSON-RPC batch without disrupting siblings', async () => {
        const started11 = Promise.withResolvers<undefined>();
        const aborted11 = Promise.withResolvers<undefined>();
        const release12 = Promise.withResolvers<undefined>();
        const server = createServer((request, response) => {
            let body = '';
            request.setEncoding('utf8');
            request.on('data', (chunk: string) => {
                body += chunk;
            });
            request.on('end', () => {
                const message = JSON.parse(body) as {
                    id?: number;
                    method?: string;
                };
                if (message.method === 'notifications/cancelled') {
                    response.writeHead(202, {Connection: 'close'});
                    response.end();
                    return;
                }
                if (message.id === 11) {
                    started11.resolve(undefined);
                    response.on('close', () => {
                        if (!response.writableEnded) {
                            aborted11.resolve(undefined);
                        }
                    });
                    return;
                }
                void release12.promise.then(() => {
                    response.writeHead(200, {
                        Connection: 'close',
                        'Content-Type': 'application/json',
                    });
                    response.end(
                        JSON.stringify({
                            jsonrpc: '2.0',
                            id: message.id,
                            result: {sibling: 'ok'},
                        }),
                    );
                });
            });
        });
        server.listen(0, '127.0.0.1');
        await once(server, 'listening');
        const address = server.address();
        if (!address || typeof address === 'string') {
            throw new Error('Expected TCP address.');
        }

        const child = spawn(process.execPath, ['scripts/evb-mcp-proxy.mjs', '--url', `http://127.0.0.1:${address.port}`], {
            cwd: process.cwd(),
            env: {
                ...process.env,
                EVB_MCP_TOKEN: 'proxy-test-token',
            },
            stdio: ['pipe', 'pipe', 'pipe'],
        });
        const stdoutLines: string[] = [];
        const batchReply = Promise.withResolvers<string>();
        let buffer = '';
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk: string) => {
            buffer += chunk;
            while (buffer.includes('\n')) {
                const end = buffer.indexOf('\n');
                const line = buffer.slice(0, end).trim();
                buffer = buffer.slice(end + 1);
                if (line) {
                    stdoutLines.push(line);
                    batchReply.resolve(line);
                }
            }
        });
        child.stderr.resume();

        try {
            child.stdin.write(
                `${JSON.stringify([
                    {
                        jsonrpc: '2.0',
                        id: 11,
                        method: 'tools/call',
                        params: {
                            name: 'slow',
                            arguments: {},
                        },
                    },
                    {
                        jsonrpc: '2.0',
                        id: 12,
                        method: 'tools/call',
                        params: {
                            name: 'sibling',
                            arguments: {},
                        },
                    },
                ])}\n`,
            );
            await Promise.race([
                started11.promise,
                new Promise<never>((_resolve, reject) => setTimeout(() => reject(new Error('Batch item 11 did not start')), 2000)),
            ]);
            child.stdin.write(
                `${JSON.stringify({
                    jsonrpc: '2.0',
                    method: 'notifications/cancelled',
                    params: {requestId: 11},
                })}\n`,
            );
            await Promise.race([
                aborted11.promise,
                new Promise<never>((_resolve, reject) => setTimeout(() => reject(new Error('Batch item 11 was not aborted')), 2000)),
            ]);
            release12.resolve(undefined);
            const rawReply = await Promise.race([
                batchReply.promise,
                new Promise<never>((_resolve, reject) => setTimeout(() => reject(new Error('Timed out waiting for batch reply')), 2000)),
            ]);
            expect(JSON.parse(rawReply)).toEqual([
                {
                    jsonrpc: '2.0',
                    id: 12,
                    result: {sibling: 'ok'},
                },
            ]);
            expect(stdoutLines).toHaveLength(1);
        } finally {
            release12.resolve(undefined);
            const exited = once(child, 'exit');
            child.stdin.end();
            const stopped = await Promise.race([
                exited.then(() => true),
                new Promise<false>((resolve) => setTimeout(() => resolve(false), 1000)),
            ]);
            if (!stopped) {
                child.kill();
                await exited;
            }
            await new Promise<void>((resolve) => server.close(() => resolve()));
        }
    });
});
