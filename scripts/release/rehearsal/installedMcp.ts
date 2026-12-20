/** Drive the stdio command already registered by an Electron installation.
 * The child must relay a real JSON-RPC ping over authenticated loopback.
 * Only the disposable listener and the process under test receive the token. */
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { promisify } from 'node:util';
import * as v from 'valibot';

const exec = promisify(execFile);

export async function checkLegacyProxy(executable: string, asar: string, whileConnected?: () => Promise<void>) {
    const script = join(asar, 'scripts', 'evb-mcp-proxy.mjs');
    assert.match(executable, /\s/u);
    assert.match(script, /\s/u);
    const token = randomUUID();
    let calls = 0;
    const ping = (id: number) => JSON.stringify({ jsonrpc: '2.0', id, method: 'ping' });
    const server = createServer((request, response) => {
        const id = calls + 1;
        const expected = ping(id);
        if (
            request.method !== 'POST' ||
            request.url !== '/' ||
            request.headers.authorization !== 'Bearer ' + token ||
            request.headers['content-length'] !== String(Buffer.byteLength(expected))
        ) {
            response.writeHead(403).end();
            return;
        }
        let body = '';
        request.setEncoding('utf8').on('data', (chunk: string) => {
            body += chunk;
        });
        request.on('end', () => {
            if (body !== expected || id !== calls + 1) {
                response.writeHead(400).end();
                return;
            }
            calls++;
            response.setHeader('Content-Type', 'application/json').end(JSON.stringify({ jsonrpc: '2.0', id, result: {} }));
        });
    });
    server.listen(0, '127.0.0.1');
    try {
        await once(server, 'listening');
        const bound = server.address();
        assert.ok(bound && typeof bound !== 'string');
        const command = exec(executable, [script], {
            env: {
                ...process.env,
                ELECTRON_RUN_AS_NODE: '1',
                EVB_MCP_URL: 'http://127.0.0.1:' + bound.port,
                EVB_MCP_TOKEN: token,
            },
            timeout: whileConnected ? 150_000 : 20_000,
            killSignal: 'SIGKILL',
            windowsHide: true,
            maxBuffer: 64 * 1024,
        });
        const { stdin, stdout } = command.child;
        assert.ok(stdin && stdout);
        const lines = createInterface({ input: stdout });
        const replies = lines[Symbol.asyncIterator]();
        const exchange = async (id: number) => {
            stdin.write(ping(id) + '\n');
            const reply = await replies.next();
            assert.ok(!reply.done, 'The legacy proxy closed its pipe');
            const schema = v.strictObject({ jsonrpc: v.literal('2.0'), id: v.literal(id), result: v.strictObject({}) });
            assert.ok(v.safeParse(schema, JSON.parse(reply.value)).success, 'Unexpected MCP response');
            assert.equal(calls, id, 'Proxy did not reach the authenticated listener');
        };
        const exercise = async () => {
            try {
                await exchange(1);
                if (whileConnected) {
                    await whileConnected();
                    await exchange(2);
                }
            } finally {
                stdin.end();
            }
        };
        try {
            const [{ stdout: transcript }] = await Promise.all([command, exercise()]);
            assert.equal(transcript.trim().split('\n').length, calls);
        } finally {
            lines.close();
            if (command.child.exitCode === null && command.child.signalCode === null) {
                command.child.kill('SIGKILL');
                await command.catch(() => undefined);
            }
        }
        console.log('Legacy MCP registration relayed', calls, 'authenticated pings and exited on EOF');
    } finally {
        server.closeAllConnections();
        server.close();
    }
}
