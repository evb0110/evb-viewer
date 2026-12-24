import assert from 'node:assert/strict';
import { once } from 'node:events';
import { readFile } from 'node:fs/promises';
import http from 'node:http';
import test from 'node:test';

test('losing the tool connection reports an unknown result without repeating the work', async (t) => {
    const { piExtension } = JSON.parse(await readFile(new URL('../src/assistant/mcp/contract.json', import.meta.url), 'utf8'));
    const admitted = Promise.withResolvers();
    const start = Promise.withResolvers();
    const finish = Promise.withResolvers();
    const done = Promise.withResolvers();
    let calls = 0;
    let committed = 0;
    const server = http.createServer(async (request, response) => {
        const chunks = [];
        for await (const chunk of request) {
            chunks.push(chunk);
        }
        const { method, id } = JSON.parse(Buffer.concat(chunks).toString());
        let result = {};
        if (method === 'tools/list') {
            result = { tools: [{ name: 'edit' }] };
        }
        if (method === 'tools/call') {
            calls++;
            admitted.resolve();
            await start.promise;
            await finish.promise;
            committed++;
            done.resolve();
        }
        response.end(JSON.stringify({ jsonrpc: '2.0', id, result }));
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    t.after(() => {
        start.resolve();
        finish.resolve();
        server.closeAllConnections();
        server.close();
    });
    const env = {
        EVB_MCP_URL: `http://127.0.0.1:${server.address().port}`,
        EVB_MCP_TOKEN: 'fixture',
        EVB_MCP_ALLOWED_TOOLS: 'edit',
        EVB_PI_VERIFY_NONCE: 'fixture',
    };
    for (const [key, value] of Object.entries(env)) {
        const previous = process.env[key];
        process.env[key] = value;
        t.after(() => {
            if (previous === undefined) {
                Reflect.deleteProperty(process.env, key);
            } else {
                process.env[key] = previous;
            }
        });
    }
    const { default: extension } = await import(`data:text/javascript;base64,${Buffer.from(piExtension).toString('base64')}`);
    let tool;
    await extension({
        registerTool(value) {
            tool = value;
        },
        on() {},
    });
    const peer = new AbortController();
    const answer = tool.execute('call', {}, peer.signal);
    await admitted.promise;
    start.resolve();
    peer.abort(new Error('connection closed'));
    await assert.rejects(answer, /result unknown/i);
    assert.equal(committed, 0);
    finish.resolve();
    await done.promise;
    assert.equal(committed, 1);
    assert.equal(calls, 1);
});
