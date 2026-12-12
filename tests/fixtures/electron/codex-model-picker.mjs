#!/usr/bin/env node
import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

// Replay captured provider metadata so the real-app picker needs no installed
// Codex CLI, credentials or network. Turns return a deterministic local reply.
if (process.argv.includes('--version')) {
    process.stdout.write('codex-cli 0.157.1\n');
} else if (process.argv.includes('login')) {
    process.stdout.write('Logged in using ChatGPT\n');
} else {
    const catalog = JSON.parse(readFileSync(new URL('./codex-app-server-model-list-0.157.1.json', import.meta.url), 'utf8'));
    const notify = (method, params) => process.stdout.write(JSON.stringify({
        method,
        params,
    }) + '\n');
    const finishTurn = (emit, turnId, text) => {
        emit('item/agentMessage/delta', {
            itemId: turnId,
            delta: text,
        });
        emit('item/completed', { item: {
            type: 'agentMessage',
            id: turnId,
            text,
        } });
        emit('turn/completed');
    };
    // Calls the embedded EVB MCP server the way Codex does: the URL from the
    // server override EVB passes on the command line, the bearer token from
    // the environment.
    const callEvbToolJson = async (name, args, callId) => {
        const override = process.argv.find(arg => arg.startsWith('mcp_servers.evb_viewer_embedded_v4='));
        const url = /url="([^"]+)"/u.exec(override ?? '')?.[1];
        const response = await fetch(url, {
            method: 'POST',
            headers: {
                'content-type': 'application/json',
                authorization: `Bearer ${process.env.EVB_MCP_TOKEN}`,
            },
            body: JSON.stringify({
                jsonrpc: '2.0',
                id: callId,
                method: 'tools/call',
                params: {
                    name,
                    arguments: args,
                },
            }),
        });
        const payload = await response.json();
        return {
            response,
            payload,
        };
    };
    const callEvbTool = async (name, args, callId) => {
        const {
            response, payload: {
                result, error,
            },
        } = await callEvbToolJson(name, args, callId);
        if (error) {return `error ${JSON.stringify(error)}`;}
        if (!response.ok || !result) {throw new Error(`MCP request failed: HTTP ${response.status}`);}
        return result.isError ? `error ${result.content?.[0]?.text ?? ''}` : 'ok';
    };
    createInterface({ input: process.stdin }).on('line', line => {
        const request = JSON.parse(line);
        if (request.id !== undefined) {
            const threadId = request.params?.threadId ?? `thread-${process.pid}-${request.id}`;
            const turnId = `turn-${process.pid}-${request.id}`;
            const result = request.method === 'model/list' ? catalog
                : request.method === 'account/read' ? { account: {
                    type: 'chatgpt',
                    email: 'local-fixture@example.test',
                } }
                    : request.method === 'getAuthStatus' ? {
                        requiresOpenaiAuth: false,
                        authMethod: 'chatgpt',
                    }
                        : request.method === 'mcpServerStatus/list' ? { data: [{
                            name: 'evb_viewer_embedded_v4',
                            tools: {},
                        }] }
                            : request.method === 'thread/start' || request.method === 'thread/resume' ? { thread: { id: threadId } }
                                : request.method === 'turn/start' ? { turn: { id: turnId } } : {};
            process.stdout.write(`${JSON.stringify({
                id: request.id,
                result,
            })}\n`);
            if (request.method === 'turn/start') {
                const emit = (method, params = {}) => notify(method, {
                    threadId,
                    turnId,
                    ...params,
                });
                notify('turn/started', {
                    threadId,
                    turn: { id: turnId },
                });
                const prompt = request.params?.input?.find(item => item.type === 'text')?.text ?? '';
                if (prompt.includes('AP-B01 fenced table')) {
                    finishTurn(emit, turnId, [
                        'Before',
                        '```js',
                        'const value = 1;',
                        '| a | b |',
                        '| --- | --- |',
                        '| c | d |',
                        '```',
                        'After',
                    ].join('\n'));
                } else if (prompt.includes('A10-4 own save')) {
                    // The turn saves its own document, then must still read it.
                    void (async () => {
                        const save = await callEvbTool('evb_run_action', {
                            id: 'file.save',
                            input: {},
                        }, `${turnId}-save`);
                        const read = await callEvbTool('evb_workspace_snapshot', {}, `${turnId}-read`);
                        finishTurn(emit, turnId, `save:${save} read:${read}`);
                    })().catch(error => finishTurn(emit, turnId, `fixture:${error.message}`));
                } else if (prompt.includes('PER-TAB-BG-READ')) {
                    // Wait briefly so the user switches to another tab mid-turn, then discover
                    // workspace snapshot and read page-labels on the discovered activeTabId.
                    void (async () => {
                        await new Promise(resolve => setTimeout(resolve, 600));
                        const { payload: snapPayload } = await callEvbToolJson('evb_workspace_snapshot', {}, `${turnId}-snap`);
                        const snap = snapPayload.result?.structuredContent;
                        const discoveredTabId = snap?.activeTabId ?? '';
                        const tabCount = Array.isArray(snap?.tabs) ? snap.tabs.length : -1;
                        const fileName = snap?.tabs?.[0]?.fileName ?? '';
                        const labels = await callEvbTool('evb_read_resource', {
                            uri: `evb://document/${encodeURIComponent(discoveredTabId)}/page-labels`,
                        }, `${turnId}-labels`);
                        finishTurn(emit, turnId, `bg-done count:${tabCount} file:${fileName} labels:${labels}`);
                    })().catch(error => finishTurn(emit, turnId, `fixture:${error.message}`));
                } else {
                    finishTurn(emit, turnId, 'Image received.');
                }
            }
        }
    });
}
