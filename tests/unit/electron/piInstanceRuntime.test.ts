import {existsSync} from 'node:fs';
import {createServer, type Server} from 'node:http';
import {chmod, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type {IAgentAssistantTokenUsage} from '@contracts/agent';
import {ASSISTANT_MCP_TOOLS} from '@electron/features/agent/mcp/mcpToolPolicy';
import {resolveInstalledAssistantExecutable} from '@electron/features/agent/assistantLocalSetups';
import {
    normalizePiModels,
    PiAssistantSession,
    PiRpcClient,
    probePiAssistant,
    resolvePiModelPair,
    sanitizePiChildEnv,
    type IPiToolActivity,
} from '@electron/features/agent/piInstanceRuntime';

vi.mock('electron', () => ({
    default: {
        app: {
            getAppPath: () => process.cwd(),
        },
    },
}));

vi.mock('@electron/te', async () => {
    const {default: en} = await import('@i18n-app/messages/en');
    return {
        te: (key: string, params: Record<string, unknown> = {}) => {
            const text: unknown = key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], en);
            return String(text).replace(/\{(\w+)\}/gu, (_match, name: string) => String(params[name]));
        },
    };
});

let tempDir = '';

beforeEach(async () => {
    tempDir = await mkdtemp(join(tmpdir(), 'evb-pi-runtime-'));
});

afterEach(async () => {
    if (tempDir) {
        await rm(tempDir, {recursive: true, force: true});
        tempDir = '';
    }
});

async function writeFakeNodeCli(name: string, scriptBody: string) {
    const scriptPath = join(tempDir, `${name}.mjs`);
    await writeFile(scriptPath, scriptBody, 'utf8');
    if (process.platform === 'win32') {
        const cmdPath = join(tempDir, `${name}.cmd`);
        const ps1Path = join(tempDir, `${name}.ps1`);
        await writeFile(cmdPath, `@echo off\r\n"${process.execPath}" "${scriptPath}" %*\r\n`, 'utf8');
        await writeFile(
            ps1Path,
            `& '${process.execPath.replace(/'/gu, "''")}' '${scriptPath.replace(/'/gu, "''")}' @args\r\nexit $LASTEXITCODE\r\n`,
            'utf8',
        );
        return cmdPath;
    }
    const shPath = join(tempDir, name);
    await writeFile(shPath, `#!/bin/sh\nexec "${process.execPath}" "${scriptPath}" "$@"\n`, 'utf8');
    await chmod(shPath, 0o755);
    return shPath;
}

describe('piInstanceRuntime', () => {
    it('strips runtime preload and EVB-owned bridge env variables case-insensitively', () => {
        const cleaned = sanitizePiChildEnv(
            {
                PATH: '/usr/bin',
                NODE_OPTIONS: '--require=/tmp/evil.cjs',
                node_path: '/tmp/injected',
                ELECTRON_RUN_AS_NODE: '1',
                LD_PRELOAD: '/tmp/evil.so',
                DYLD_INSERT_LIBRARIES: '/tmp/evil.dylib',
                EVB_MCP_TOKEN: 'leaked',
                EVB_PI_VERIFY_NONCE: 'spoofed',
                OPENAI_API_KEY: 'keep-me',
            },
            {EVB_PI_VERIFY_NONCE: 'fresh-nonce'},
        );
        expect(cleaned.NODE_OPTIONS).toBeUndefined();
        expect(cleaned.node_path).toBeUndefined();
        expect(cleaned.ELECTRON_RUN_AS_NODE).toBeUndefined();
        expect(cleaned.LD_PRELOAD).toBeUndefined();
        expect(cleaned.DYLD_INSERT_LIBRARIES).toBeUndefined();
        expect(cleaned.EVB_MCP_TOKEN).toBeUndefined();
        expect(cleaned.EVB_PI_VERIFY_NONCE).toBe('fresh-nonce');
        expect(cleaned.OPENAI_API_KEY).toBe('keep-me');
        expect(cleaned.NO_COLOR).toBe('1');
    });

    it('splits Pi provider/model slugs on the first slash while keeping nested model IDs intact', () => {
        expect(resolvePiModelPair('anthropic/claude-sonnet-4-5')).toEqual({
            provider: 'anthropic',
            modelId: 'claude-sonnet-4-5',
        });
        expect(resolvePiModelPair('openrouter/anthropic/claude-sonnet-4')).toEqual({
            provider: 'openrouter',
            modelId: 'anthropic/claude-sonnet-4',
        });
        expect(resolvePiModelPair('claude-sonnet-4-5')).toBeNull();
        expect(resolvePiModelPair('/missing-provider')).toBeNull();
        expect(resolvePiModelPair('missing-model/')).toBeNull();
    });

    it('normalizes Pi models, thinkingLevelMap capabilities, and active defaults', () => {
        const normalized = normalizePiModels(
            {
                models: [
                    {
                        provider: 'anthropic',
                        id: 'claude-sonnet-4-5',
                        name: 'Claude Sonnet 4.5',
                        reasoning: true,
                        thinkingLevelMap: {
                            off: null,
                            minimal: null,
                            low: 'low',
                            medium: 'medium',
                            high: 'high',
                            xhigh: 'max',
                        },
                    },
                    {
                        provider: 'openai',
                        id: 'gpt-4o-mini',
                        name: 'GPT-4o mini',
                        reasoning: false,
                    },
                ],
            },
            {
                model: {provider: 'anthropic', id: 'claude-sonnet-4-5'},
                thinkingLevel: 'minimal',
            },
        );

        expect(normalized.defaultModel).toBe('anthropic/claude-sonnet-4-5');
        expect(normalized.models).toEqual([
            {
                id: 'anthropic/claude-sonnet-4-5',
                label: 'Claude Sonnet 4.5',
                isDefault: true,
                reasoningEfforts: [
                    {id: 'low', label: 'Low'},
                    {id: 'medium', label: 'Medium'},
                    {id: 'high', label: 'High'},
                    {id: 'xhigh', label: 'Extra High'},
                ],
                defaultReasoningEffort: 'low',
            },
            {
                id: 'openai/gpt-4o-mini',
                label: 'GPT-4o mini',
            },
        ]);
        expect(() => normalizePiModels({}, {})).toThrow('invalid model catalog');
    });

    it('frames Pi RPC stdout strictly on LF, preserves U+2028/U+2029, and handles stdin EPIPE without uncaught errors', async () => {
        const fakePi = await writeFakeNodeCli(
            'fake-pi-framing',
            `
process.stdin.setEncoding('utf8');
let buf = '';
process.stdin.on('data', (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf('\\n')) >= 0) {
        const line = buf.slice(0, idx);
        buf = buf.slice(idx + 1);
        if (!line.trim()) continue;
        const req = JSON.parse(line);
        const payload = JSON.stringify({
            id: req.id,
            type: 'response',
            command: req.type,
            success: true,
            data: {text: 'a\\u2028b\\u2029c'},
        }) + '\\r\\n';
        process.stdout.write(payload.slice(0, 17));
        setTimeout(() => process.stdout.write(payload.slice(17)), 10);
    }
});
`,
        );

        const events: Record<string, unknown>[] = [];
        const client = new PiRpcClient(
            fakePi,
            ['--mode', 'rpc'],
            process.env,
            tempDir,
            (event) => events.push(event),
            () => undefined,
        );
        try {
            const response = await client.request({type: 'get_state'});
            expect(response).toEqual({text: 'a\u2028b\u2029c'});
            expect(events).toEqual([]);
        } finally {
            await client.shutdown();
        }

        // Immediate child exit during a large buffered stdin write must reject cleanly without EPIPE crashing the host.
        const immediateExitPi = await writeFakeNodeCli('fake-pi-epipe', 'process.exit(0);');
        const exitClient = new PiRpcClient(
            immediateExitPi,
            ['--mode', 'rpc'],
            process.env,
            tempDir,
            () => undefined,
            () => undefined,
        );
        try {
            await expect(exitClient.request({type: 'prompt', message: 'x'.repeat(256 * 1024)}, 2_000)).rejects.toThrow();
        } finally {
            await exitClient.shutdown();
        }
    });

    it('probes authenticated, empty, startup-exit unauthenticated, and timed-out Pi setups', async () => {
        const fakePi = await writeFakeNodeCli(
            'fake-pi-probe',
            `
const mode = process.env.FAKE_PI_MODE || 'auth';
if (mode === 'no-models-exit') {
    process.stderr.write('No models available. Use /login to log into a provider via OAuth or API key.\\n');
    process.exit(1);
}
process.stdin.setEncoding('utf8');
let buf = '';
process.stdin.on('data', (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf('\\n')) >= 0) {
        const line = buf.slice(0, idx);
        buf = buf.slice(idx + 1);
        if (!line.trim()) continue;
        const req = JSON.parse(line);
        if (mode === 'hang') return;
        if (req.type === 'get_state') {
            process.stdout.write(JSON.stringify({
                id: req.id,
                type: 'response',
                command: 'get_state',
                success: true,
                data: mode === 'auth' ? {model: {provider: 'openai', id: 'gpt-5'}, thinkingLevel: 'high'} : {model: null, thinkingLevel: 'off'},
            }) + '\\n');
        } else if (req.type === 'get_available_models') {
            process.stdout.write(JSON.stringify({
                id: req.id,
                type: 'response',
                command: 'get_available_models',
                success: true,
                data: {
                    models: mode === 'auth'
                        ? [{provider: 'openai', id: 'gpt-5', name: 'GPT-5', reasoning: true}]
                        : [],
                },
            }) + '\\n');
        }
    }
});
`,
        );

        const makeContext = (mode: string) => ({
            instance: {id: 'pi', driver: 'pi' as const, displayName: 'Pi', enabled: true},
            binaryPath: fakePi,
            homePath: null,
            launchArgs: [],
            claudeExtraArgs: {},
            env: {...process.env, FAKE_PI_MODE: mode},
        });

        const authResult = await probePiAssistant(makeContext('auth'), tempDir, 5_000);
        expect(authResult.auth).toBe('authenticated');
        expect(authResult.defaultModel).toBe('openai/gpt-5');
        expect(authResult.models).toHaveLength(1);

        expect(await probePiAssistant(makeContext('unauth'), tempDir, 5_000)).toEqual({
            auth: 'unauthenticated',
            models: [],
            defaultModel: null,
        });

        expect(await probePiAssistant(makeContext('no-models-exit'), tempDir, 5_000)).toEqual({
            auth: 'unauthenticated',
            models: [],
            defaultModel: null,
        });

        await expect(probePiAssistant(makeContext('hang'), tempDir, 250)).rejects.toThrow('Pi');
    });

    it('requires isolation nonce, settles on agent_settled, accumulates usage, and handles stop during setup and overlap', async () => {
        const syncState: {releaseSetModel: (() => void) | null} = {releaseSetModel: null};
        let onSetModelHeld: (() => void) | null = null;
        const setModelHeld = new Promise<void>((resolveHeld) => {
            onSetModelHeld = resolveHeld;
        });
        let onPromptHeld: (() => void) | null = null;
        const promptHeld = new Promise<void>((resolveHeld) => {
            onPromptHeld = resolveHeld;
        });
        const syncServer = createServer((req, res) => {
            if (req.url === '/hold-set-model') {
                onSetModelHeld?.();
                syncState.releaseSetModel = () => {
                    res.end('ok');
                };
                return;
            }
            if (req.url === '/hold-prompt') {
                onPromptHeld?.();
                return;
            }
            res.end('ok');
        });
        await new Promise<void>((resolveListen) => syncServer.listen(0, '127.0.0.1', () => resolveListen()));
        const syncAddress = syncServer.address();
        if (!syncAddress || typeof syncAddress === 'string') {
            throw new Error('Failed to bind sync server.');
        }
        const syncBaseUrl = `http://127.0.0.1:${syncAddress.port}`;

        const fakePi = await writeFakeNodeCli(
            'fake-pi-session',
            `
import http from 'node:http';
const argv = process.argv.slice(2);
const prompts = [];
const commands = [];
let currentModel = {provider: 'openai', id: 'gpt-5'};
let thinkingLevel = 'medium';

function send(obj) {
    process.stdout.write(JSON.stringify(obj) + '\\n');
}

if (process.env.FAKE_PI_SKIP_NONCE !== '1') {
    send({
        type: 'extension_ui_request',
        id: 'verify-1',
        method: 'setStatus',
        statusKey: 'evb-mcp-isolation',
        statusText: process.env.EVB_PI_VERIFY_NONCE || '',
    });
}

process.stdin.setEncoding('utf8');
let buf = '';
process.stdin.on('data', (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf('\\n')) >= 0) {
        const line = buf.slice(0, idx);
        buf = buf.slice(idx + 1);
        if (!line.trim()) continue;
        const req = JSON.parse(line);
        commands.push(req.type);
        if (req.type === 'get_state') {
            send({id: req.id, type: 'response', command: 'get_state', success: true, data: {model: currentModel, thinkingLevel}});
        } else if (req.type === 'set_model') {
            const finishSetModel = () => {
                currentModel = {provider: req.provider, id: req.modelId};
                thinkingLevel = 'medium';
                send({id: req.id, type: 'response', command: 'set_model', success: true, data: currentModel});
            };
            if (req.modelId === 'slow-model' && process.env.FAKE_PI_SYNC_URL) {
                http.get(process.env.FAKE_PI_SYNC_URL + '/hold-set-model', (res) => {
                    res.resume();
                    res.on('end', finishSetModel);
                });
            } else {
                finishSetModel();
            }
        } else if (req.type === 'set_thinking_level') {
            thinkingLevel = req.level;
            send({id: req.id, type: 'response', command: 'set_thinking_level', success: true});
        } else if (req.type === 'prompt') {
            if (req.message === 'hold-prompt-ack' && process.env.FAKE_PI_SYNC_URL) {
                http.get(process.env.FAKE_PI_SYNC_URL + '/hold-prompt', (res) => res.resume()).on('error', () => undefined);
                return;
            }
            prompts.push(req.message);
            send({id: req.id, type: 'response', command: 'prompt', success: true, data: {disposition: 'started'}});
            if (req.message === 'hang-for-abort') {
                send({type: 'message_update', assistantMessageEvent: {type: 'text_delta', contentIndex: 0, delta: 'Working...'}});
                return;
            }
            if (req.message === 'retry-recover') {
                send({type: 'message_end', message: {role: 'assistant', stopReason: 'error', errorMessage: '429 Too Many Requests'}});
                send({type: 'agent_end', messages: []});
                send({type: 'message_update', assistantMessageEvent: {type: 'text_delta', contentIndex: 0, delta: 'Recovered answer'}});
                send({type: 'message_update', assistantMessageEvent: {type: 'text_end', contentIndex: 0, content: 'Recovered answer'}});
                send({type: 'message_end', message: {role: 'assistant', stopReason: 'stop'}});
                send({type: 'auto_retry_end', success: true});
                send({type: 'agent_settled', aborted: false});
                return;
            }
            if (req.message === 'retry-exhaust') {
                send({type: 'message_end', message: {role: 'assistant', stopReason: 'error', errorMessage: '429 Initial'}});
                send({type: 'auto_retry_end', success: false, finalError: '503 Final Overload'});
                send({type: 'agent_settled', aborted: false});
                return;
            }
            if (req.message === 'crash-exit') {
                process.exit(2);
            }
            send({type: 'message_update', assistantMessageEvent: {type: 'thinking_delta', contentIndex: 0, delta: 'Plan'}});
            send({type: 'message_update', assistantMessageEvent: {type: 'thinking_end', contentIndex: 0, content: 'Plan complete'}});
            send({type: 'tool_execution_start', toolCallId: 'tc-1', toolName: 'evb_workspace_snapshot', args: {includeOpenDocuments: true}});
            send({type: 'tool_execution_end', toolCallId: 'tc-1', toolName: 'evb_workspace_snapshot', isError: false});
            // First model call (tool round) usage + agent_end (must NOT settle turn yet).
            send({
                type: 'message_end',
                message: {
                    role: 'assistant',
                    stopReason: 'toolUse',
                    usage: {input: 100, output: 25, cacheRead: 10, cacheWrite: 5, totalTokens: 140},
                },
            });
            send({type: 'agent_end', messages: []});
            // Second model call (final answer) usage + agent_settled.
            const reply = JSON.stringify({argv, commands, prompts, model: currentModel, thinkingLevel});
            send({type: 'message_update', assistantMessageEvent: {type: 'text_delta', contentIndex: 0, delta: reply}});
            send({type: 'message_update', assistantMessageEvent: {type: 'text_end', contentIndex: 0, content: reply}});
            send({
                type: 'message_end',
                message: {
                    role: 'assistant',
                    stopReason: 'stop',
                    usage: {input: 50, output: 15, cacheRead: 20, cacheWrite: 0, totalTokens: 85},
                },
            });
            send({type: 'agent_end', messages: []});
            send({type: 'agent_settled', aborted: false});
        } else if (req.type === 'abort') {
            send({id: req.id, type: 'response', command: 'abort', success: true});
            send({type: 'agent_settled', aborted: true});
        }
    }
});
`,
        );

        const modelOptions = [
            {
                id: 'anthropic/claude-sonnet-4-5',
                label: 'Claude Sonnet 4.5',
                reasoningEfforts: [
                    {id: 'medium', label: 'Medium'},
                    {id: 'high', label: 'High'},
                ],
            },
            {
                id: 'anthropic/slow-model',
                label: 'Slow Model',
            },
        ];

        // 1. Missing verification nonce fails closed before any prompt is sent.
        const unverifiedSession = new PiAssistantSession({
            cwd: tempDir,
            executablePath: fakePi,
            launchArgs: [],
            env: {...process.env, FAKE_PI_SKIP_NONCE: '1'},
            mcpServerUrl: 'http://127.0.0.1:43210/mcp',
            mcpToken: 'test-token',
            extensionPath: resolve(process.cwd(), 'scripts/evb-pi-mcp-extension.mjs'),
            callbacks: {
                onReasoningDelta: () => undefined,
                onReasoningComplete: () => undefined,
                onAssistantDelta: () => undefined,
                onAssistantComplete: () => undefined,
                onToolActivity: () => undefined,
                onUsage: () => undefined,
                onTurnCompleted: () => undefined,
                onError: () => undefined,
            },
        });
        try {
            await expect(unverifiedSession.sendMessage('turn-unverified', 'hello', [], 'openai/gpt-5', '', [])).rejects.toThrow(
                'document-only tool isolation',
            );
        } finally {
            await unverifiedSession.retire('cleanup');
        }

        // 2. Full turn: agent_settled boundary, cumulative usage, no set_auto_retry, --offline flag.
        const reasoningDeltas: string[] = [];
        const reasoningComplete: string[] = [];
        const assistantComplete: string[] = [];
        const tools: IPiToolActivity[] = [];
        const usages: IAgentAssistantTokenUsage[] = [];
        const errors: unknown[] = [];
        let completedResolve: () => void = () => undefined;
        let completedPromise = new Promise<void>((resolveDone) => {
            completedResolve = resolveDone;
        });

        const session = new PiAssistantSession({
            cwd: tempDir,
            executablePath: fakePi,
            launchArgs: [],
            env: {...process.env, FAKE_PI_SYNC_URL: syncBaseUrl},
            mcpServerUrl: 'http://127.0.0.1:43210/mcp',
            mcpToken: 'test-token',
            extensionPath: resolve(process.cwd(), 'scripts/evb-pi-mcp-extension.mjs'),
            callbacks: {
                onReasoningDelta: (_turnId, _itemId, delta) => reasoningDeltas.push(delta),
                onReasoningComplete: (_turnId, _itemId, text) => reasoningComplete.push(text),
                onAssistantDelta: () => undefined,
                onAssistantComplete: (_turnId, _itemId, text) => assistantComplete.push(text),
                onToolActivity: (_turnId, activity) => tools.push(activity),
                onUsage: (_turnId, usage) => usages.push(usage),
                onTurnCompleted: () => completedResolve(),
                onError: (_turnId, error) => {
                    errors.push(error);
                    completedResolve();
                },
            },
        });

        try {
            await session.sendMessage('turn-1', 'Inspect document', [], 'anthropic/claude-sonnet-4-5', 'high', modelOptions);
            await completedPromise;

            expect(errors).toEqual([]);
            expect(reasoningDeltas).toEqual(['Plan']);
            expect(reasoningComplete).toEqual(['Plan complete']);
            expect(tools).toEqual([
                {
                    toolId: 'tc-1',
                    name: 'evb_workspace_snapshot',
                    detail: JSON.stringify({includeOpenDocuments: true}, null, 2),
                    phase: 'running',
                },
                {
                    toolId: 'tc-1',
                    name: 'evb_workspace_snapshot',
                    phase: 'completed',
                },
            ]);
            // Usage accumulates across both model calls in the turn.
            expect(usages).toEqual([
                {inputTokens: 115, outputTokens: 25, cachedInputTokens: 10},
                {inputTokens: 185, outputTokens: 40, cachedInputTokens: 30},
            ]);

            const parsed = JSON.parse(assistantComplete[0] ?? '{}') as {
                argv: string[];
                commands: string[];
                prompts: string[];
                model: {provider: string; id: string};
                thinkingLevel: string;
            };
            expect(parsed.argv).toEqual(
                expect.arrayContaining([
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
                    '--tools',
                    ASSISTANT_MCP_TOOLS.join(','),
                ]),
            );
            // Must never mutate global Pi settings via set_auto_retry.
            expect(parsed.commands).not.toContain('set_auto_retry');
            expect(parsed.model).toEqual({provider: 'anthropic', id: 'claude-sonnet-4-5'});
            expect(parsed.thinkingLevel).toBe('high');

            // 3. Synchronized Stop while set_model is pending must NOT send the cancelled prompt.
            const cancelledSend = session.sendMessage('turn-cancelled', 'must-never-be-sent', [], 'anthropic/slow-model', '', modelOptions);
            await setModelHeld;
            await session.interrupt();
            syncState.releaseSetModel?.();
            await cancelledSend;
            expect(session.isClosed()).toBe(false);

            // 4. Overlapping interrupts during an active accepted prompt settle single-flight and keep the warm process usable.
            await session.sendMessage('turn-2', 'hang-for-abort', [], 'anthropic/claude-sonnet-4-5', 'high', modelOptions);
            await Promise.all([session.interrupt(), session.interrupt()]);
            expect(session.isClosed()).toBe(false);

            // Next prompt on the same warm process uses refreshed catalog efforts (xhigh) and confirms 'must-never-be-sent' was never sent.
            const refreshedModelOptions = [
                {
                    id: 'anthropic/claude-sonnet-4-5',
                    label: 'Claude Sonnet 4.5',
                    reasoningEfforts: [
                        {id: 'medium', label: 'Medium'},
                        {id: 'high', label: 'High'},
                        {id: 'xhigh', label: 'Extra High'},
                    ],
                },
            ];
            completedPromise = new Promise<void>((resolveDone) => {
                completedResolve = resolveDone;
            });
            await session.sendMessage('turn-3', 'after-cancel', [], 'anthropic/claude-sonnet-4-5', 'xhigh', refreshedModelOptions);
            await completedPromise;
            const afterCancel = JSON.parse(assistantComplete[1] ?? '{}') as {prompts: string[]; thinkingLevel: string};
            expect(afterCancel.prompts).not.toContain('must-never-be-sent');
            expect(afterCancel.prompts).toContain('after-cancel');
            expect(afterCancel.thinkingLevel).toBe('xhigh');

            // 5. Retried failure that recovers completes without surfacing the stale 429 error.
            completedPromise = new Promise<void>((resolveDone) => {
                completedResolve = resolveDone;
            });
            await session.sendMessage('turn-retry-ok', 'retry-recover', [], 'anthropic/claude-sonnet-4-5', 'high', modelOptions);
            await completedPromise;
            expect(errors).toEqual([]);
            expect(assistantComplete[2]).toBe('Recovered answer');

            // 6. Retry exhaustion reports finalError rather than the stale initial error.
            completedPromise = new Promise<void>((resolveDone) => {
                completedResolve = resolveDone;
            });
            await session.sendMessage('turn-retry-fail', 'retry-exhaust', [], 'anthropic/claude-sonnet-4-5', 'high', modelOptions);
            await completedPromise;
            expect(errors).toHaveLength(1);
            expect(String(errors[0])).toContain('503 Final Overload');

            // 7. Unexpected Pi crash marks the session closed so caller emits fresh-context notice on replacement.
            completedPromise = new Promise<void>((resolveDone) => {
                completedResolve = resolveDone;
            });
            await session.sendMessage('turn-crash', 'crash-exit', [], 'anthropic/claude-sonnet-4-5', 'high', modelOptions);
            await completedPromise;
            expect(session.isClosed()).toBe(true);
        } finally {
            await session.retire('test cleanup');
        }

        // 8. Stop arriving after prompt is dispatched but before Pi acknowledges it retires the child.
        const unacceptedSession = new PiAssistantSession({
            cwd: tempDir,
            executablePath: fakePi,
            launchArgs: [],
            env: {...process.env, FAKE_PI_SYNC_URL: syncBaseUrl},
            mcpServerUrl: 'http://127.0.0.1:43210/mcp',
            mcpToken: 'test-token',
            extensionPath: resolve(process.cwd(), 'scripts/evb-pi-mcp-extension.mjs'),
            callbacks: {
                onReasoningDelta: () => undefined,
                onReasoningComplete: () => undefined,
                onAssistantDelta: () => undefined,
                onAssistantComplete: () => undefined,
                onToolActivity: () => undefined,
                onUsage: () => undefined,
                onTurnCompleted: () => undefined,
                onError: () => undefined,
            },
        });
        try {
            const pendingPrompt = unacceptedSession.sendMessage('turn-unaccepted', 'hold-prompt-ack', [], 'openai/gpt-5', '', []);
            await promptHeld;
            await unacceptedSession.interrupt();
            await pendingPrompt;
            expect(unacceptedSession.isClosed()).toBe(true);
        } finally {
            await unacceptedSession.retire('cleanup');
            syncServer.closeAllConnections();
            await new Promise<void>((resolveClose) => syncServer.close(() => resolveClose()));
        }
    });
});

async function startStubMcpServer(
    tools: readonly string[],
    expectedToken: string,
): Promise<{
    server: Server;
    url: string;
    methodsSeen: string[];
    authHeadersSeen: string[];
}> {
    const methodsSeen: string[] = [];
    const authHeadersSeen: string[] = [];
    const server = createServer((req, res) => {
        const chunks: Buffer[] = [];
        req.on('data', (chunk: Buffer) => chunks.push(chunk));
        req.on('end', () => {
            const authHeader = req.headers.authorization ?? '';
            authHeadersSeen.push(authHeader);
            if (authHeader !== `Bearer ${expectedToken}`) {
                res.statusCode = 401;
                res.end();
                return;
            }
            const body = JSON.parse(Buffer.concat(chunks).toString('utf8')) as {
                id?: unknown;
                method: string;
            };
            methodsSeen.push(body.method);
            if (body.id === undefined) {
                res.statusCode = 202;
                res.end();
                return;
            }
            res.setHeader('Content-Type', 'application/json');
            if (body.method === 'initialize') {
                res.end(
                    JSON.stringify({
                        jsonrpc: '2.0',
                        id: body.id,
                        result: {
                            protocolVersion: '2025-03-26',
                            capabilities: {tools: {}},
                            serverInfo: {name: 'evb-test-mcp', version: '1.0.0'},
                        },
                    }),
                );
                return;
            }
            if (body.method === 'tools/list') {
                res.end(
                    JSON.stringify({
                        jsonrpc: '2.0',
                        id: body.id,
                        result: {
                            tools: tools.map((name) => ({
                                name,
                                description: `EVB tool ${name}`,
                                inputSchema: {type: 'object', properties: {}},
                            })),
                        },
                    }),
                );
                return;
            }
            res.end(
                JSON.stringify({
                    jsonrpc: '2.0',
                    id: body.id,
                    result: {content: [{type: 'text', text: 'ok'}]},
                }),
            );
        });
    });
    await new Promise<void>((resolveListen) => server.listen(0, '127.0.0.1', () => resolveListen()));
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Failed to bind local stub MCP server.');
    }
    return {
        server,
        url: `http://127.0.0.1:${address.port}/mcp`,
        methodsSeen,
        authHeadersSeen,
    };
}

describe('real installed pi CLI isolation & probe integration', () => {
    it('isolates EVB MCP tools, bypasses HTTP_PROXY, emits verification nonce, leaves settings.json untouched, and fails closed', async (ctx) => {
        const piBinary = await resolveInstalledAssistantExecutable('pi', process.env);
        if (!piBinary) {
            ctx.skip('pi CLI is not installed on PATH');
            return;
        }
        const emptyAgentDir = join(tempDir, 'empty-pi-agent');
        const emptyHomeDir = join(tempDir, 'empty-home');
        const minimalEnvKeys = ['PATH', 'TMPDIR', 'TEMP', 'TMP', 'SystemRoot', 'WINDIR', 'COMSPEC', 'PATHEXT'] as const;
        const baseCleanEnv: NodeJS.ProcessEnv = {
            HOME: emptyHomeDir,
            USERPROFILE: emptyHomeDir,
            PI_CODING_AGENT_DIR: emptyAgentDir,
        };
        for (const key of minimalEnvKeys) {
            const value = process.env[key];
            if (value !== undefined) {
                baseCleanEnv[key] = value;
            }
        }

        // 1. Empty isolated agent dir reports unauthenticated with 0 models, even if host env has provider keys.
        const probe = await probePiAssistant(
            {
                instance: {id: 'pi', driver: 'pi', displayName: 'Pi', enabled: true},
                binaryPath: piBinary,
                homePath: emptyAgentDir,
                launchArgs: [],
                claudeExtraArgs: {},
                env: baseCleanEnv,
            },
            tempDir,
            15_000,
        );
        expect(probe).toEqual({
            auth: 'unauthenticated',
            models: [],
            defaultModel: null,
        });

        // 2. Real pi loads scripts/evb-pi-mcp-extension.mjs over direct loopback (ignoring broken HTTP_PROXY
        //    and NODE_USE_ENV_PROXY=1 with no NO_PROXY bypass), registers ONLY the 7 allowlisted EVB tools,
        //    emits the EVB_PI_VERIFY_NONCE status confirmation, and does not write settings.json.
        //    Use a dummy model credential so Pi builds that require an active model still reach RPC startup (no inference runs).
        const isolationEnv: NodeJS.ProcessEnv = {
            ...baseCleanEnv,
            HTTP_PROXY: 'http://127.0.0.1:1',
            HTTPS_PROXY: 'http://127.0.0.1:1',
            NODE_USE_ENV_PROXY: '1',
            OPENAI_API_KEY: 'sk-evb-dummy-isolation-test',
        };
        const token = 'evb-live-pi-token';
        const nonce = 'evb-live-verify-nonce';
        const goodServer = await startStubMcpServer([...ASSISTANT_MCP_TOOLS, 'evb_forbidden_extra_tool'], token);
        const extensionPath = resolve(process.cwd(), 'scripts/evb-pi-mcp-extension.mjs');
        const allowedCsv = ASSISTANT_MCP_TOOLS.join(',');
        const seenEvents: Record<string, unknown>[] = [];
        const client = new PiRpcClient(
            piBinary,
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
                '-e',
                extensionPath,
                '--tools',
                allowedCsv,
            ],
            sanitizePiChildEnv(isolationEnv, {
                EVB_MCP_URL: goodServer.url,
                EVB_MCP_TOKEN: token,
                EVB_MCP_ALLOWED_TOOLS: allowedCsv,
                EVB_PI_VERIFY_NONCE: nonce,
            }),
            tempDir,
            (event) => seenEvents.push(event),
            () => undefined,
        );
        try {
            const state = await client.request({type: 'get_state'}, 10_000);
            expect(state).toBeTruthy();
            expect(goodServer.methodsSeen).toContain('initialize');
            expect(goodServer.methodsSeen).toContain('tools/list');
            expect(goodServer.authHeadersSeen.every((header) => header === `Bearer ${token}`)).toBe(true);
            expect(
                seenEvents.some(
                    (event) =>
                        event.type === 'extension_ui_request' &&
                        event.method === 'setStatus' &&
                        event.statusKey === 'evb-mcp-isolation' &&
                        event.statusText === nonce,
                ),
            ).toBe(true);
            expect(existsSync(join(emptyAgentDir, 'settings.json'))).toBe(false);
        } finally {
            await client.shutdown();
            await new Promise<void>((resolveClose) => goodServer.server.close(() => resolveClose()));
        }

        // 3. Fail-closed check: if the MCP server omits an allowlisted tool, the extension exits immediately.
        const incompleteServer = await startStubMcpServer(ASSISTANT_MCP_TOOLS.slice(0, 3), token);
        const failingClient = new PiRpcClient(
            piBinary,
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
                '-e',
                extensionPath,
                '--tools',
                allowedCsv,
            ],
            sanitizePiChildEnv(isolationEnv, {
                EVB_MCP_URL: incompleteServer.url,
                EVB_MCP_TOKEN: token,
                EVB_MCP_ALLOWED_TOOLS: allowedCsv,
                EVB_PI_VERIFY_NONCE: nonce,
            }),
            tempDir,
            () => undefined,
            () => undefined,
        );
        try {
            await expect(failingClient.request({type: 'get_state'}, 10_000)).rejects.toThrow(/isolation failed|exited/iu);
        } finally {
            await failingClient.shutdown();
            await new Promise<void>((resolveClose) => incompleteServer.server.close(() => resolveClose()));
        }
    });
});
