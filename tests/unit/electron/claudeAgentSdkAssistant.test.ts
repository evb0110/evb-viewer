import type * as FsPromises from 'node:fs/promises';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { IAssistantEvent } from '@contracts/assistant';
import { requireDocumentInstanceId } from '@contracts/documentInstanceId';
import { requireTabId } from '@contracts/windowTabs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    ClaudeAgentAssistantSession,
    normalizeClaudeSdkModelList,
    discoverClaudeAssistantModels,
    shouldRefuseClaudeContextContinuation,
} from '@electron/features/agent/claudeAgentSdkAssistant';
import {
    getClaudeAgentSdkInfo,
    isCustomClaudeApiEndpoint,
    resolveClaudeProbeAuth,
    resolveClaudeSdkExecutablePath,
} from '@electron/features/agent/claudeProviderMetadata';

const sdkMocks = vi.hoisted(() => ({
    readdir: vi.fn(),
    query: vi.fn(),
}));

vi.mock('@anthropic-ai/claude-agent-sdk', () => ({ query: sdkMocks.query }));

vi.mock('node:fs/promises', async (importOriginal) => ({
    ...(await importOriginal<typeof FsPromises>()),
    readdir: sdkMocks.readdir,
}));

vi.mock('electron', () => ({ app: { getVersion: () => 'test' } }));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

class FakeClaudeQuery {
    private readonly messages: unknown[] = [];
    private readonly resolvers: Array<(value: IteratorResult<unknown>) => void> = [];
    private closed = false;

    readonly accountInfo = vi.fn<() => Promise<unknown>>(async () => null);
    readonly initializationResult = async () => ({ models: await this.supportedModels(), account: await this.accountInfo() });
    readonly supportedModels = vi.fn<() => Promise<unknown[]>>(async () => []);
    readonly setModel = vi.fn(async () => undefined);
    readonly interrupt = vi.fn(async () => undefined);
    readonly close = vi.fn(() => {
        this.closed = true;
        while (this.resolvers.length > 0) {
            const resolve = this.resolvers.shift();
            resolve?.({
                value: undefined,
                done: true,
            });
        }
    });

    push(message: unknown) {
        const resolver = this.resolvers.shift();
        if (resolver) {
            resolver({
                value: message,
                done: false,
            });
            return;
        }
        this.messages.push(message);
    }

    [Symbol.asyncIterator](): AsyncIterator<unknown> {
        return {
            next: () => {
                if (this.closed) {
                    return Promise.resolve({
                        value: undefined,
                        done: true,
                    });
                }
                const message = this.messages.shift();
                if (message) {
                    return Promise.resolve({
                        value: message,
                        done: false,
                    });
                }
                return new Promise<IteratorResult<unknown>>((resolve) => this.resolvers.push(resolve));
            },
        };
    }
}

async function settleAsyncTicks(count = 3) {
    for (let index = 0; index < count; index += 1) {
        await new Promise((resolve) => setImmediate(resolve));
    }
}

describe('claudeAgentSdkAssistant', () => {
    it('keeps a Windows native wrapper identity and rejects named script wrappers readably', () => {
        vi.stubGlobal('process', { ...process, platform: 'win32' });
        try {
            expect(resolveClaudeSdkExecutablePath('claude-proxy.exe')).toBe('claude-proxy.exe');
            for (const extension of ['cmd', 'bat', 'ps1']) {
                expect(() => resolveClaudeSdkExecutablePath(`claude-proxy.${extension}`)).toThrow(
                    'Select its native executable in Settings.',
                );
            }
        } finally {
            vi.unstubAllGlobals();
        }
    });
    afterEach(() => vi.useRealTimers());
    beforeEach(() => {
        sdkMocks.readdir.mockReset();
        sdkMocks.readdir.mockImplementation(async (path: string) =>
            path.endsWith('projects') ? ['fixture-project'] : ['2c8c2b8a-6d31-4b77-a8c0-0aef9c8e2e5e.jsonl'],
        );
        sdkMocks.query.mockReset();
    });

    it('lists the model the default pointer resolves to once, marked as the default', () => {
        expect(
            normalizeClaudeSdkModelList([
                {
                    value: 'default',
                    resolvedModel: 'claude-opus-5-5[1m]',
                    displayName: 'Default (recommended)',
                },
                {
                    value: 'opus[1m]',
                    resolvedModel: 'claude-opus-5-5[1m]',
                    displayName: 'Opus (1M context)',
                },
                {
                    value: 'fable',
                    resolvedModel: 'claude-fable-5-1',
                    displayName: 'Fable',
                },
                {
                    value: 'opus',
                    resolvedModel: 'claude-opus-5-5',
                    displayName: 'Opus',
                },
                {
                    value: 'custom',
                    resolvedModel: 'vendor-model',
                    displayName: 'Custom model',
                },
            ]).map((model) => [model.id, model.label, model.shortLabel, model.isDefault === true]),
        ).toEqual([
            ['opus[1m]', 'Claude Opus 5.5 (1M context)', 'Opus 5.5 (1M context)', true],
            ['fable', 'Claude Fable 5.1', 'Fable 5.1', false],
            ['opus', 'Claude Opus 5.5', 'Opus 5.5', false],
            ['custom', 'Custom model', 'Custom model', false],
        ]);
    });

    it('refuses continuation when display history has no provider-owned context', () => {
        expect(shouldRefuseClaudeContextContinuation(1, null)).toBe(true);
        expect(shouldRefuseClaudeContextContinuation(1, '')).toBe(true);
        expect(shouldRefuseClaudeContextContinuation(1, '   ')).toBe(true);
        expect(shouldRefuseClaudeContextContinuation(1, 'provider-session')).toBe(false);
        expect(shouldRefuseClaudeContextContinuation(0, null)).toBe(false);
    });

    it('does not fail setup when SDK package metadata is missing but env CLI exists', async () => {
        const result = await getClaudeAgentSdkInfo({
            env: { CLAUDE_CODE_PATH: '/opt/claude/bin/claude' },
            resolveSdkPackageDir: () => {
                throw new Error('Cannot find module @anthropic-ai/claude-agent-sdk');
            },
            findClaudeOnPath: vi.fn(async () => null),
            pathIsExecutable: vi.fn(async (path) => path === '/opt/claude/bin/claude'),
        });

        expect(result).toEqual({
            installed: true,
            version: null,
            executablePath: '/opt/claude/bin/claude',
        });
    });

    it.each(['success', 'error_during_execution'])('retains ordered snapshots and individual tool outcomes through %s', async (subtype) => {
        const fakeQuery = new FakeClaudeQuery();
        sdkMocks.query.mockReturnValue(fakeQuery);
        const events: unknown[] = [];
        const callbacks = {
            onInitialized: vi.fn(),
            onTurnStarted: vi.fn(),
            onReasoningDelta: vi.fn(),
            onToolActivity: (turnId: string | null, activity: unknown) => events.push({ turnId, activity }),
            onUsage: vi.fn(),
            onAssistantMessage: (turnId: string | null, id: string, text: string) => events.push({ turnId, id, text }),
            onTurnCompleted: vi.fn(),
            onError: vi.fn(),
        };
        const session = new ClaudeAgentAssistantSession({
            cwd: '/tmp',
            model: 'opus',
            effort: 'low',
            speedMode: 'standard',
            mcpServerName: 'evb_viewer_embedded',
            mcpServerUrl: 'http://127.0.0.1:3000',
            mcpToken: 'token',
            executablePath: '/usr/bin/claude',
            env: {
                CLAUDE_CONFIG_DIR: '/fixture/claude-home',
                INSTANCE_MARKER: 'fixture',
            },
            callbacks,
        });

        const turnId = await session.sendMessage('Hello', [], 'opus');
        fakeQuery.push({
            type: 'stream_event',
            event: {
                type: 'content_block_delta',
                delta: {
                    type: 'thinking_delta',
                    thinking: 'First inspect the document.',
                },
            },
        });
        fakeQuery.push({
            type: 'assistant',
            uuid: 'progress-1',
            message: {
                content: [
                    {
                        type: 'text',
                        text: 'Inspecting the document.',
                    },
                ],
            },
        });
        fakeQuery.push({
            type: 'assistant',
            uuid: 'progress-2',
            message: {
                content: [
                    {
                        type: 'text',
                        text: 'Reading the pages.',
                    },
                    {
                        type: 'tool_use',
                        id: 'tool-1',
                        name: 'mcp__evb_viewer_embedded__evb_read_resource',
                        input: {},
                    },
                    {
                        type: 'tool_use',
                        id: 'tool-2',
                        name: 'mcp__evb_viewer_embedded__evb_run_action',
                        input: {},
                    },
                ],
            },
        });
        await settleAsyncTicks();
        const tool = (toolId: string, name: string, phase: string) => ({
            turnId,
            activity: {
                toolId,
                name: `mcp__evb_viewer_embedded__${name}`,
                phase,
            },
        });
        expect(events).toEqual([
            { turnId, id: 'progress-1', text: 'Inspecting the document.' },
            { turnId, id: 'progress-2', text: 'Reading the pages.' },
            tool('tool-1', 'evb_read_resource', 'running'),
            tool('tool-2', 'evb_run_action', 'running'),
        ]);
        const runningEvents = [...events];
        fakeQuery.push({ type: 'tool_use_summary', summary: 'Working', preceding_tool_use_ids: ['tool-1', 'tool-2'] });
        await settleAsyncTicks();
        expect(events).toEqual(runningEvents);
        fakeQuery.push({
            type: 'user',
            message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'tool-1', content: 'Page text' }] },
        });
        await settleAsyncTicks();
        expect(events.at(-1)).toEqual(tool('tool-1', 'evb_read_resource', 'completed'));
        expect(events).not.toContainEqual(tool('tool-2', 'evb_run_action', 'completed'));
        fakeQuery.push({
            type: 'tool_progress',
            tool_use_id: 'tool-2',
            tool_name: 'mcp__evb_viewer_embedded__evb_run_action',
            elapsed_time_seconds: 1,
        });
        fakeQuery.push({
            type: 'user',
            message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'tool-2', is_error: true, content: 'Action refused' }] },
        });
        await settleAsyncTicks();
        expect(events.at(-1)).toEqual(tool('tool-2', 'evb_run_action', 'failed'));
        expect(callbacks.onTurnCompleted).not.toHaveBeenCalled();
        // Assistant result blocks use the same native correlation, in content order.
        fakeQuery.push({
            type: 'assistant',
            uuid: 'last-tool',
            message: {
                content: [
                    { type: 'tool_use', id: 'tool-3', name: 'mcp__evb_viewer_embedded__evb_workspace_snapshot', input: {} },
                    { type: 'tool_result', tool_use_id: 'tool-3', content: 'Verified' },
                ],
            },
        });
        await settleAsyncTicks();
        expect(events.slice(-2)).toEqual([
            tool('tool-3', 'evb_workspace_snapshot', 'running'),
            tool('tool-3', 'evb_workspace_snapshot', 'completed'),
        ]);
        const settledEvents = [...events];
        fakeQuery.push({
            type: 'tool_use_summary',
            summary: 'Done',
            preceding_tool_use_ids: ['tool-1', 'tool-2', 'tool-3'],
        });
        // Late progress and duplicate results must not resurrect a settled call.
        fakeQuery.push({ type: 'tool_progress', tool_use_id: 'tool-2', tool_name: 'ignored', elapsed_time_seconds: 2 });
        fakeQuery.push({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'tool-2', content: 'Duplicate' }] } });
        fakeQuery.push({
            type: 'assistant',
            uuid: 'final-answer',
            message: { content: [{ type: 'text', text: 'Finished; one action was refused.' }] },
        });
        fakeQuery.push({
            type: 'result',
            subtype,
            is_error: subtype !== 'success',
            usage: {
                input_tokens: 13,
                output_tokens: 8,
                cache_read_input_tokens: 5,
                cache_creation_input_tokens: 2,
            },
            result: 'Claude exploded politely.',
        });
        await settleAsyncTicks();

        expect(callbacks.onTurnStarted).toHaveBeenCalledWith(turnId);
        expect(callbacks.onReasoningDelta).toHaveBeenCalledWith(turnId, 'First inspect the document.');
        expect(events).toEqual([...settledEvents, { turnId, id: 'final-answer', text: 'Finished; one action was refused.' }]);
        expect(callbacks.onUsage).toHaveBeenCalledWith(turnId, {
            inputTokens: 13,
            outputTokens: 8,
            cachedInputTokens: 7,
        });
        if (subtype === 'success') {
            expect(callbacks.onTurnCompleted).toHaveBeenCalledWith(turnId);
            expect(callbacks.onError).not.toHaveBeenCalled();
        } else {
            expect(callbacks.onError).toHaveBeenCalledWith(turnId, 'Claude exploded politely.');
        }
        await session.close();
    });

    it('resumes the provider-owned transcript when a replacement query is created', async () => {
        const fakeQuery = new FakeClaudeQuery();
        sdkMocks.query.mockReturnValue(fakeQuery);
        const resumeSessionId = '2c8c2b8a-6d31-4b77-a8c0-0aef9c8e2e5e';
        const session = new ClaudeAgentAssistantSession({
            cwd: '/tmp',
            model: 'opus',
            effort: 'medium',
            speedMode: 'fast',
            modelOptions: [
                {
                    id: 'opus',
                    label: 'Opus',
                    reasoningEfforts: [{ id: 'medium', label: 'Medium' }],
                    serviceTiers: [{ id: 'fast', label: 'Fast' }],
                },
            ],
            resumeSessionId,
            mcpServerName: 'evb_viewer_embedded',
            mcpServerUrl: 'http://127.0.0.1:3000',
            mcpToken: 'token',
            executablePath: '/usr/bin/claude',
            env: {
                CLAUDE_CONFIG_DIR: '/fixture/claude-home',
                INSTANCE_MARKER: 'fixture',
            },
            callbacks: {
                onInitialized: vi.fn(),
                onTurnStarted: vi.fn(),
                onReasoningDelta: vi.fn(),
                onToolActivity: vi.fn(),
                onUsage: vi.fn(),
                onAssistantMessage: vi.fn(),
                onTurnCompleted: vi.fn(),
                onError: vi.fn(),
            },
        });

        await session.sendMessage(
            'Continue',
            [
                {
                    type: 'image',
                    id: 'image-1',
                    name: 'context.png',
                    mimeType: 'image/png',
                    sizeBytes: 1,
                    dataUrl: 'data:image/png;base64,AA==',
                },
            ],
            'opus',
        );

        const queryOptions = sdkMocks.query.mock.calls[0]?.[0]?.options;
        expect(queryOptions).toMatchObject({
            resume: resumeSessionId,
            env: expect.objectContaining({
                CLAUDE_CONFIG_DIR: '/fixture/claude-home',
                INSTANCE_MARKER: 'fixture',
            }),
            persistSession: true,
            effort: 'medium',
            settings: { fastMode: true },
            systemPrompt: {
                type: 'preset',
                preset: 'claude_code',
                append: expect.any(String),
            },
        });
        const prompt = sdkMocks.query.mock.calls[0]?.[0]?.prompt;
        const promptMessage = await prompt[Symbol.asyncIterator]().next();
        expect(promptMessage.value).toMatchObject({
            message: {
                role: 'user',
                content: [
                    {
                        type: 'text',
                        text: 'Continue',
                    },
                    {
                        type: 'image',
                        source: {
                            type: 'base64',
                            media_type: 'image/png',
                            data: 'AA==',
                        },
                    },
                ],
            },
        });
        // A refreshed setup may withdraw capabilities the live query was created with.
        expect(await session.prepareForSettings('opus', 'medium', 'fast', [{ id: 'opus', label: 'Opus' }])).toBe(false);
        expect(session.isUsable).toBe(false);
    });

    it('refuses an unavailable provider transcript before starting the SDK query', async () => {
        sdkMocks.readdir.mockRejectedValueOnce(new Error('ENOENT'));
        const session = new ClaudeAgentAssistantSession({
            cwd: '/tmp',
            model: 'opus',
            effort: 'medium',
            speedMode: 'standard',
            resumeSessionId: '2c8c2b8a-6d31-4b77-a8c0-0aef9c8e2e5e',
            mcpServerName: 'evb_viewer_embedded',
            mcpServerUrl: 'http://127.0.0.1:3000',
            mcpToken: 'token',
            executablePath: '/usr/bin/claude',
            env: {
                CLAUDE_CONFIG_DIR: '/fixture/claude-home',
                INSTANCE_MARKER: 'fixture',
            },
            callbacks: {
                onInitialized: vi.fn(),
                onTurnStarted: vi.fn(),
                onReasoningDelta: vi.fn(),
                onToolActivity: vi.fn(),
                onUsage: vi.fn(),
                onAssistantMessage: vi.fn(),
                onTurnCompleted: vi.fn(),
                onError: vi.fn(),
            },
        });

        await expect(session.sendMessage('Do not submit', [], 'opus')).rejects.toThrow(
            'Claude could not restore this chat context. Start a new chat to continue.',
        );
        expect(sdkMocks.readdir).toHaveBeenCalledWith('/fixture/claude-home/projects');
        expect(sdkMocks.query).not.toHaveBeenCalled();
    });

    it('does not create a resumed query after close wins during context verification', async () => {
        let resolveSessionInfo: ((value: unknown) => void) | undefined;
        sdkMocks.readdir.mockReturnValueOnce(
            new Promise((resolve) => {
                resolveSessionInfo = resolve;
            }),
        );
        const session = new ClaudeAgentAssistantSession({
            cwd: '/tmp',
            model: 'opus',
            effort: 'medium',
            speedMode: 'standard',
            resumeSessionId: '2c8c2b8a-6d31-4b77-a8c0-0aef9c8e2e5e',
            mcpServerName: 'evb_viewer_embedded',
            mcpServerUrl: 'http://127.0.0.1:3000',
            mcpToken: 'token',
            executablePath: '/usr/bin/claude',
            env: {
                CLAUDE_CONFIG_DIR: '/fixture/claude-home',
                INSTANCE_MARKER: 'fixture',
            },
            callbacks: {
                onInitialized: vi.fn(),
                onTurnStarted: vi.fn(),
                onReasoningDelta: vi.fn(),
                onToolActivity: vi.fn(),
                onUsage: vi.fn(),
                onAssistantMessage: vi.fn(),
                onTurnCompleted: vi.fn(),
                onError: vi.fn(),
            },
        });

        const sendPromise = session.sendMessage('Do not submit after close', [], 'opus');
        await vi.waitFor(() => {
            expect(sdkMocks.readdir).toHaveBeenCalledOnce();
        });
        await session.close();
        resolveSessionInfo?.(['fixture-project']);

        await expect(sendPromise).rejects.toThrow('Claude assistant session is closed.');
        expect(sdkMocks.query).not.toHaveBeenCalled();
    });

    it('retires a query when interruption fails before accepting another turn', async () => {
        const firstQuery = new FakeClaudeQuery();
        const secondQuery = new FakeClaudeQuery();
        let rejectInterrupt: ((error: Error) => void) | undefined;
        firstQuery.interrupt.mockImplementationOnce(
            () =>
                new Promise((_, reject) => {
                    rejectInterrupt = reject;
                }),
        );
        sdkMocks.query.mockReturnValueOnce(firstQuery).mockReturnValueOnce(secondQuery);
        const callbacks = {
            onInitialized: vi.fn(),
            onTurnStarted: vi.fn(),
            onReasoningDelta: vi.fn(),
            onToolActivity: vi.fn(),
            onUsage: vi.fn(),
            onAssistantMessage: vi.fn(),
            onTurnCompleted: vi.fn(),
            onError: vi.fn(),
        };
        const session = new ClaudeAgentAssistantSession({
            cwd: '/tmp',
            model: 'opus',
            effort: 'low',
            speedMode: 'standard',
            mcpServerName: 'evb_viewer_embedded',
            mcpServerUrl: 'http://127.0.0.1:3000',
            mcpToken: 'token',
            executablePath: '/usr/bin/claude',
            env: {
                CLAUDE_CONFIG_DIR: '/fixture/claude-home',
                INSTANCE_MARKER: 'fixture',
            },
            callbacks,
        });

        const firstTurnId = await session.sendMessage('A', [], 'opus');
        const interruptPromise = session.interrupt();
        firstQuery.push({
            type: 'stream_event',
            event: {
                type: 'content_block_delta',
                delta: {
                    type: 'text_delta',
                    text: 'late A',
                },
            },
        });
        firstQuery.push({
            type: 'assistant',
            uuid: 'retired-answer',
            message: {
                content: [
                    {
                        type: 'text',
                        text: 'late assistant A',
                    },
                    {
                        type: 'tool_use',
                        id: 'late-tool',
                        name: 'mcp__evb_viewer_embedded__evb_run_action',
                        input: {},
                    },
                ],
            },
        });
        firstQuery.push({
            type: 'tool_progress',
            tool_use_id: 'late-tool',
            tool_name: 'mcp__evb_viewer_embedded__evb_run_action',
            elapsed_time_seconds: 1,
        });
        firstQuery.push({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'late-tool', is_error: true }] } });
        firstQuery.push({
            type: 'result',
            subtype: 'success',
            is_error: false,
            usage: {
                input_tokens: 1,
                output_tokens: 1,
            },
        });
        await settleAsyncTicks();
        expect(rejectInterrupt).toBeTypeOf('function');
        rejectInterrupt?.(new Error('interrupt rejected'));
        await interruptPromise;

        const secondTurnId = await session.sendMessage('B', [], 'opus');
        secondQuery.push({
            type: 'assistant',
            uuid: 'current-answer',
            message: { content: [{ type: 'text', text: 'B' }] },
        });
        await settleAsyncTicks();

        expect(firstTurnId).not.toBe(secondTurnId);
        expect(callbacks.onAssistantMessage.mock.calls).toEqual([[secondTurnId, 'current-answer', 'B']]);
        expect(callbacks.onToolActivity).not.toHaveBeenCalled();
        expect(callbacks.onTurnCompleted).toHaveBeenCalledWith(firstTurnId);
        expect(sdkMocks.query).toHaveBeenCalledTimes(2);
        expect(firstQuery.close).toHaveBeenCalledTimes(1);
        await session.close();
    });

    it('discovers instance models and account with its environment and without submitting a prompt', async () => {
        const metadata = new FakeClaudeQuery();
        metadata.supportedModels.mockResolvedValue([
            {
                value: 'opus',
                displayName: 'Opus',
                resolvedModel: 'claude-opus-5-5',
            },
        ]);
        metadata.accountInfo.mockResolvedValue({ email: 'reader@example.test' });
        sdkMocks.query.mockReturnValue(metadata);
        const env = {
            CLAUDE_CONFIG_DIR: '/fixture/claude-home',
            ANTHROPIC_BASE_URL: 'https://proxy.example.test',
        };
        expect(await discoverClaudeAssistantModels('/fixture/cwd', '/fixture/claude', env)).toMatchObject({
            models: [
                {
                    id: 'opus',
                    label: 'Claude Opus 5.5',
                    shortLabel: 'Opus 5.5',
                },
            ],
            account: { email: 'reader@example.test' },
        });
        const request = sdkMocks.query.mock.calls[0]![0];
        expect(request.options).toMatchObject({
            env,
            cwd: '/fixture/cwd',
            pathToClaudeCodeExecutable: '/fixture/claude',
            tools: [],
            mcpServers: {},
            strictMcpConfig: true,
            settingSources: [],
            persistSession: false,
        });
        expect(await request.prompt[Symbol.asyncIterator]().next()).toMatchObject({ done: true });
        expect(metadata.close).toHaveBeenCalled();
    });

    it.each(['success', 'error_during_execution'])(
        'publishes completed snapshot items and preserves individual outcomes through %s',
        async (subtype) => {
            vi.resetModules();
            const root = await mkdtemp(join(tmpdir(), 'claude-item-events-'));
            const events: IAssistantEvent[] = [];
            const app = { getPath: () => root, getVersion: () => 'test', getName: () => 'EVB Viewer', isPackaged: false };
            const config = { id: 'claude', driver: 'claude', displayName: 'Claude', enabled: true };
            vi.doMock('electron', () => ({ default: { app }, app }));
            vi.doMock('@electron/settings', () => ({ loadSettings: async () => ({ assistantPanelEnabled: true }) }));
            vi.doMock('@electron/features/agent/assistantInstances', () => ({
                getAssistantInstanceConfigs: async () => [config],
                getAssistantInstanceFingerprints: async () => new Map([['claude', 'fixture']]),
                assistantInstanceLabel: () => 'Claude',
                onAssistantInstancesChanged: () => undefined,
                refreshAssistantLocalSetups: async () => undefined,
                resolveAssistantLaunchContext: async () => ({
                    binaryPath: '/fixture/claude',
                    env: {},
                    homePath: null,
                }),
            }));
            vi.doMock('@electron/features/agent/assistantLocalSetups', () => ({ identifyAssistantExecutable: async () => 'fixture' }));
            vi.doMock('@electron/features/agent/mcpServer', () => ({
                startEmbeddedMcpServer: async () => ({ descriptor: { url: 'http://127.0.0.1:3000' }, token: 'fixture' }),
                shutdownEmbeddedMcpServer: async () => undefined,
                abortActiveEmbeddedMcpRequests: () => undefined,
            }));
            vi.doMock('@electron/features/agent/assistantChatPersistence', () => ({
                AssistantChatPersistence: class {
                    getMaxSessionBytes() {
                        return 1_000_000;
                    }
                    recoverSessions() {
                        return Promise.resolve([]);
                    }
                    recoverSession() {
                        return Promise.resolve(null);
                    }
                    recordSessionSnapshot() {
                        /* Persistence is outside this event-boundary test. */
                    }
                    flush() {
                        return Promise.resolve();
                    }
                },
            }));
            vi.doMock('@electron/window/registry', () => ({
                getAllRegisteredAppWindows: () => [{}],
                getWindowByIdFromRegistry: () => ({ id: 1, once: () => undefined }),
            }));
            vi.doMock('@electron/utils/sendPlatformEvent', () => ({
                sendPlatformEvent: (_window: unknown, _channel: unknown, event: IAssistantEvent) => events.push(structuredClone(event)),
            }));
            const metadata = new FakeClaudeQuery();
            metadata.supportedModels.mockResolvedValue([{ value: 'opus', displayName: 'Opus', resolvedModel: 'claude-opus-5-5' }]);
            const query = new FakeClaudeQuery();
            sdkMocks.query.mockReturnValueOnce(metadata).mockReturnValue(query);
            const service = await import('@electron/features/agent/assistantService');
            try {
                const sent = await service.sendAgentAssistantMessage(
                    {
                        text: 'Inspect the document',
                        scope: { kind: 'document', key: 'fixture', title: 'fixture.pdf', tabId: requireTabId('fixture') },
                        selection: { instanceId: 'claude', model: 'opus', effort: 'low', speedMode: 'standard' },
                    },
                    { windowId: 1 },
                );
                expect(sent.ok).toBe(true);
                const text = (uuid: string, value: string) => ({
                    type: 'assistant',
                    uuid,
                    message: { content: [{ type: 'text', text: value }] },
                });
                query.push(text('progress-one', 'Inspecting.'));
                query.push({
                    type: 'assistant',
                    uuid: 'progress-two',
                    message: {
                        content: [
                            { type: 'text', text: 'Reading.' },
                            ...['read', 'write', 'unfinished'].map((id) => ({
                                type: 'tool_use',
                                id,
                                name: `mcp__evb_viewer_embedded__${id}`,
                                input: {},
                            })),
                        ],
                    },
                });
                query.push({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'read', content: 'Text' }] } });
                await settleAsyncTicks();
                const items = () => events.flatMap((event) => (event.type === 'item' ? [event.item] : []));
                expect(items().findLast((item) => item.id === 'read')).toMatchObject({
                    status: 'completed',
                    completedAt: expect.any(String),
                });
                expect(items().findLast((item) => item.id === 'write')).toMatchObject({ status: 'streaming' });
                query.push({
                    type: 'user',
                    message: { content: [{ type: 'tool_result', tool_use_id: 'write', is_error: true, content: 'Refused' }] },
                });
                query.push({ type: 'tool_use_summary', preceding_tool_use_ids: ['read', 'write', 'unfinished'], summary: 'Working' });
                query.push(text('answer', 'Finished.'));
                await settleAsyncTicks();
                expect(items().findLast((item) => item.id === 'write')).toMatchObject({
                    status: 'failed',
                    completedAt: expect.any(String),
                });
                expect(items().findLast((item) => item.id === 'unfinished')).toMatchObject({ status: 'streaming' });
                const messages = items().filter((item) => item.kind === 'assistant');
                expect(messages.map((item) => [item.id, item.text, item.status])).toEqual([
                    ['progress-one', 'Inspecting.', 'completed'],
                    ['progress-two', 'Reading.', 'completed'],
                    ['answer', 'Finished.', 'completed'],
                ]);
                expect(messages.every((item) => item.completedAt)).toBe(true);
                expect(items().at(-1)?.id).toBe('answer');
                query.push({
                    type: 'result',
                    subtype,
                    is_error: subtype !== 'success',
                    errors: subtype === 'success' ? [] : ['Turn failed'],
                    usage: {
                        input_tokens: 1,
                        output_tokens: 1,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    },
                });
                await settleAsyncTicks();
                expect(items().findLast((item) => item.id === 'read')?.status).toBe('completed');
                expect(items().findLast((item) => item.id === 'write')?.status).toBe('failed');
                expect(items().findLast((item) => item.id === 'unfinished')).toMatchObject({
                    status: subtype === 'success' ? 'completed' : 'failed',
                    completedAt: expect.any(String),
                });
                expect(items().filter((item) => item.kind === 'assistant')).toEqual(messages);
            } finally {
                await service.shutdownAgentAssistant();
                await rm(root, { recursive: true, force: true });
                for (const module of [
                    'electron',
                    '@electron/settings',
                    '@electron/features/agent/assistantInstances',
                    '@electron/features/agent/assistantLocalSetups',
                    '@electron/features/agent/mcpServer',
                    '@electron/features/agent/assistantChatPersistence',
                    '@electron/window/registry',
                    '@electron/utils/sendPlatformEvent',
                ]) {
                    vi.doUnmock(module);
                }
                vi.resetModules();
            }
        },
    );

    async function withMockedClaudeService(
        options: {
            id?: string;
            displayName?: string;
            binaryPath: string;
            env: Record<string, string>;
            account?: unknown;
            turnQuery?: FakeClaudeQuery;
            recoverSession?: (key: string) => Promise<unknown>;
            onRecordSnapshot?: (key: string, session: { scope: { key: string } }) => void;
            onSupportedModels?: () => Promise<Array<{ value: string; displayName: string; resolvedModel: string }>>;
            isWindowOpen?: (windowId: number) => boolean;
        },
        run: (context: { service: typeof import('@electron/features/agent/assistantService'); events: IAssistantEvent[] }) => Promise<void>,
    ) {
        vi.resetModules();
        const root = await mkdtemp(join(tmpdir(), 'evb-claude-auth-'));
        const app = { getPath: () => root, getVersion: () => 'unit-test', isPackaged: false };
        const events: IAssistantEvent[] = [];
        const id = options.id ?? 'claude';
        const displayName = options.displayName ?? 'Claude';
        const config = {
            id,
            driver: 'claude' as const,
            displayName,
            enabled: true,
            binaryPath: options.binaryPath,
            homePath: options.env.CLAUDE_CONFIG_DIR,
        };
        vi.doMock('electron', () => ({ default: { app }, app }));
        vi.doMock('@electron/settings', () => ({ loadSettings: async () => ({ assistantPanelEnabled: true }) }));
        vi.doMock('@electron/features/agent/assistantInstances', () => ({
            getAssistantInstanceConfigs: async () => [config],
            getAssistantInstanceFingerprints: async () => new Map([[id, `fixture-${id}`]]),
            assistantInstanceLabel: () => displayName,
            onAssistantInstancesChanged: () => undefined,
            refreshAssistantLocalSetups: async () => undefined,
            resolveAssistantLaunchContext: async () => ({
                instance: config,
                binaryPath: options.binaryPath,
                env: options.env,
                launchArgs: [],
                homePath: options.env.CLAUDE_CONFIG_DIR ?? null,
                claudeExtraArgs: {},
            }),
        }));
        vi.doMock('@electron/features/agent/assistantLocalSetups', () => ({ identifyAssistantExecutable: async () => '2.1.333' }));
        vi.doMock('@electron/features/agent/mcpServer', () => ({
            startEmbeddedMcpServer: async () => ({ descriptor: { url: 'http://127.0.0.1:3000' }, token: 'fixture' }),
            shutdownEmbeddedMcpServer: async () => undefined,
            abortActiveEmbeddedMcpRequests: () => undefined,
        }));
        vi.doMock('@electron/features/agent/assistantChatPersistence', () => ({
            AssistantChatPersistence: class {
                getMaxSessionBytes() {
                    return 1_000_000;
                }
                recoverSessions() {
                    return Promise.resolve([]);
                }
                recoverSession(key: string) {
                    return options.recoverSession ? options.recoverSession(key) : Promise.resolve(null);
                }
                recordSessionSnapshot(key: string, session: { scope: { key: string } }) {
                    options.onRecordSnapshot?.(key, session);
                }
                archiveSession() {
                    /* Archive is outside this test. */
                }
                flush() {
                    return Promise.resolve();
                }
            },
        }));
        vi.doMock('@electron/window/registry', () => ({
            getAllRegisteredAppWindows: () => [{}],
            getWindowByIdFromRegistry: (windowId: number) =>
                options.isWindowOpen && !options.isWindowOpen(windowId) ? null : { id: windowId, once: () => undefined },
        }));
        vi.doMock('@electron/utils/sendPlatformEvent', () => ({
            sendPlatformEvent: (_win: unknown, _channel: unknown, event: IAssistantEvent) => events.push(structuredClone(event)),
        }));
        const metadata = new FakeClaudeQuery();
        if (options.onSupportedModels) {
            metadata.supportedModels.mockImplementation(options.onSupportedModels);
        } else {
            metadata.supportedModels.mockResolvedValue([{ value: 'opus', displayName: 'Opus', resolvedModel: 'claude-opus-5-5' }]);
        }
        if (options.account !== undefined) {
            metadata.accountInfo.mockResolvedValue(options.account);
        }
        if (options.turnQuery) {
            sdkMocks.query.mockReturnValueOnce(metadata).mockReturnValue(options.turnQuery);
        } else {
            sdkMocks.query.mockReturnValueOnce(metadata);
        }
        const service = await import('@electron/features/agent/assistantService');
        try {
            await run({ service, events });
        } finally {
            await service.shutdownAgentAssistant();
            await rm(root, { recursive: true, force: true });
            for (const module of [
                'electron',
                '@electron/settings',
                '@electron/features/agent/assistantInstances',
                '@electron/features/agent/assistantLocalSetups',
                '@electron/features/agent/mcpServer',
                '@electron/features/agent/assistantChatPersistence',
                '@electron/window/registry',
                '@electron/utils/sendPlatformEvent',
            ]) {
                vi.doUnmock(module);
            }
            vi.resetModules();
        }
    }

    it('publishes unredacted CLI login guidance with configured binary and dotted home on turn-time Claude auth failures', async () => {
        const dottedHome = '/Users/test/.claude.work';
        const customBinary = '/opt/$EVB_PROFILE/claude custom';
        const expectedQuotedBinary = process.platform === 'win32' ? `& '${customBinary}'` : `'${customBinary}'`;
        const query = new FakeClaudeQuery();
        await withMockedClaudeService(
            {
                binaryPath: customBinary,
                env: { CLAUDE_CONFIG_DIR: dottedHome },
                turnQuery: query,
            },
            async ({ service, events }) => {
                await service.getAgentAssistantState({ probe: true });
                await vi.waitFor(async () => {
                    const state = await service.getAgentAssistantState();
                    expect(state.instances[0]?.state).toBe('ready');
                });
                const sent = await service.sendAgentAssistantMessage(
                    {
                        text: 'Inspect',
                        scope: { kind: 'document', key: 'fixture', title: 'fixture.pdf', tabId: requireTabId('fixture') },
                        selection: { instanceId: 'claude', model: 'opus', effort: 'low', speedMode: 'standard' },
                    },
                    { windowId: 1 },
                );
                expect(sent.ok).toBe(true);
                query.push({
                    type: 'result',
                    subtype: 'error_during_execution',
                    is_error: true,
                    errors: ['Not logged in · Please run /login'],
                    usage: {
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    },
                });
                await settleAsyncTicks();
                const state = await service.getAgentAssistantState();
                expect(state.instances[0]).toMatchObject({
                    state: 'error',
                    auth: 'unauthenticated',
                    message: expect.stringContaining(`${expectedQuotedBinary} auth login`),
                });
                expect(state.instances[0]?.message).toContain(dottedHome);
                expect(state.instances[0]?.message).not.toContain('[redacted host]');
                const systemItems = events.flatMap((event) => (event.type === 'item' && event.item.kind === 'system' ? [event.item] : []));
                expect(systemItems.some((item) => item.text.includes('Not logged in'))).toBe(true);
            },
        );
    });

    it('distinguishes custom Claude API endpoints from first-party and invalid URLs', () => {
        expect(isCustomClaudeApiEndpoint('http://127.0.0.1:8317')).toBe(true);
        expect(isCustomClaudeApiEndpoint('https://proxy.example.test/v1')).toBe(true);
        expect(isCustomClaudeApiEndpoint('https://api.anthropic.com')).toBe(false);
        expect(isCustomClaudeApiEndpoint('https://API.ANTHROPIC.COM/v1')).toBe(false);
        expect(isCustomClaudeApiEndpoint('')).toBe(false);
        expect(isCustomClaudeApiEndpoint(undefined)).toBe(false);
        expect(isCustomClaudeApiEndpoint('not-a-url')).toBe(false);
        expect(isCustomClaudeApiEndpoint('ftp://proxy.example.test')).toBe(false);
    });

    it('classifies Claude probe account info like T3 Code instead of treating tokenSource=none as authenticated', () => {
        expect(resolveClaudeProbeAuth({ tokenSource: 'none', apiProvider: 'firstParty' }, false)).toBe('unauthenticated');
        expect(resolveClaudeProbeAuth({ tokenSource: 'none', apiKeySource: 'none', apiProvider: 'firstParty' }, false)).toBe(
            'unauthenticated',
        );
        expect(resolveClaudeProbeAuth({ tokenSource: 'none', apiProvider: 'firstParty' }, true)).toBe('authenticated');
        expect(resolveClaudeProbeAuth({ tokenSource: 'ANTHROPIC_AUTH_TOKEN', apiProvider: 'firstParty' }, false)).toBe('authenticated');
        expect(resolveClaudeProbeAuth({ tokenSource: 'none', apiKeySource: 'ANTHROPIC_API_KEY', apiProvider: 'firstParty' }, false)).toBe(
            'authenticated',
        );
        expect(resolveClaudeProbeAuth({ tokenSource: 'none', email: 'reader@example.test', apiProvider: 'firstParty' }, false)).toBe(
            'authenticated',
        );
        expect(resolveClaudeProbeAuth({ tokenSource: 'none', subscriptionType: 'max', apiProvider: 'firstParty' }, false)).toBe(
            'authenticated',
        );
        expect(resolveClaudeProbeAuth({ tokenSource: 'none', apiProvider: 'bedrock' }, false)).toBe('authenticated');
        expect(resolveClaudeProbeAuth(null, false)).toBe('unknown');
        expect(resolveClaudeProbeAuth({}, false)).toBe('unknown');
        expect(resolveClaudeProbeAuth({ apiProvider: 'firstParty' }, false)).toBe('unknown');
    });

    it.each([
        {
            name: 'signed-out first-party Claude reports unauthenticated on probe without waiting for a turn',
            env: { CLAUDE_CONFIG_DIR: '/Users/test/.claude-proxy' },
            account: { tokenSource: 'none', apiProvider: 'firstParty' },
            expectedState: 'error',
            expectedAuth: 'unauthenticated',
            expectedCustomEndpoint: false,
            expectSignInGuidance: true,
        },
        {
            name: 'custom proxy ANTHROPIC_BASE_URL reports authenticated with customEndpoint',
            env: {
                CLAUDE_CONFIG_DIR: '/Users/test/.claude-proxy',
                ANTHROPIC_BASE_URL: 'http://127.0.0.1:8317',
                ANTHROPIC_AUTH_TOKEN: 'agent-proxy',
            },
            account: { tokenSource: 'ANTHROPIC_AUTH_TOKEN', apiProvider: 'firstParty' },
            expectedState: 'ready',
            expectedAuth: 'authenticated',
            expectedCustomEndpoint: true,
            expectSignInGuidance: false,
        },
    ])('$name', async ({ env, account, expectedState, expectedAuth, expectedCustomEndpoint, expectSignInGuidance }) => {
        const customBinary = '/Users/test/bin/t3-claude-yolo';
        const expectedQuotedBinary = process.platform === 'win32' ? `& '${customBinary}'` : `'${customBinary}'`;
        await withMockedClaudeService(
            {
                id: 'claude_b',
                displayName: 'B',
                binaryPath: customBinary,
                env,
                account,
            },
            async ({ service }) => {
                await service.getAgentAssistantState({ probe: true });
                await vi.waitFor(async () => {
                    const state = await service.getAgentAssistantState();
                    expect(state.instances[0]?.checkedAt).not.toBeNull();
                    expect(state.instances[0]?.state).not.toBe('checking');
                });
                const state = await service.getAgentAssistantState();
                const instance = state.instances[0];
                expect(instance).toMatchObject({
                    state: expectedState,
                    auth: expectedAuth,
                    customEndpoint: expectedCustomEndpoint,
                    models: [expect.objectContaining({ id: 'opus' })],
                });
                if (expectSignInGuidance) {
                    expect(instance?.message).toContain(`${expectedQuotedBinary} auth login`);
                    expect(instance?.message).toContain(env.CLAUDE_CONFIG_DIR);
                    expect(instance?.message).not.toContain('[redacted host]');
                } else {
                    expect(instance?.message).toBeUndefined();
                    expect(instance?.authLabel).toBeUndefined();
                }
            },
        );
    });

    it('runs two tabs concurrently without otherDocumentBusy, isolates duplicate same-file tabs, and disposes only the closed tab', async () => {
        await withMockedClaudeService(
            {
                id: 'claude',
                displayName: 'Claude',
                binaryPath: '/fixture/claude',
                env: {},
                account: { tokenSource: 'ANTHROPIC_AUTH_TOKEN', apiProvider: 'firstParty' },
            },
            async ({ service }) => {
                const queryA = new FakeClaudeQuery();
                const queryB = new FakeClaudeQuery();
                sdkMocks.query.mockReturnValueOnce(queryA).mockReturnValueOnce(queryB);

                const selection = { instanceId: 'claude', model: 'opus', effort: 'low', speedMode: 'standard' as const };
                const scopeA = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/a.pdf',
                    title: 'a.pdf',
                    tabId: requireTabId('tab-a'),
                    documentInstanceId: requireDocumentInstanceId('inst-a'),
                };
                const scopeB = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/b.pdf',
                    title: 'b.pdf',
                    tabId: requireTabId('tab-b'),
                    documentInstanceId: requireDocumentInstanceId('inst-b'),
                };
                const scopeSameFileTabC = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/a.pdf',
                    title: 'a.pdf',
                    tabId: requireTabId('tab-c'),
                    documentInstanceId: requireDocumentInstanceId('inst-c'),
                };

                const sentA = await service.sendAgentAssistantMessage({ text: 'Bookmark A', scope: scopeA, selection }, { windowId: 1 });
                expect(sentA.ok).toBe(true);

                // Tab B starts concurrently while Tab A's turn is still running (no otherDocumentBusy).
                const sentB = await service.sendAgentAssistantMessage({ text: 'Bookmark B', scope: scopeB, selection }, { windowId: 1 });
                expect(sentB.ok).toBe(true);
                expect(sentB.state.chat?.sessionKey).not.toBe(sentA.state.chat?.sessionKey);

                // Tab C opened the same file as Tab A: gets a distinct empty session key and never shares Tab A's items.
                const stateCBeforeSend = await service.getAgentAssistantState({ scope: scopeSameFileTabC, selection }, { windowId: 1 });
                expect(stateCBeforeSend.chat?.items).toEqual([]);
                expect(stateCBeforeSend.chat?.sessionKey).not.toBe(sentA.state.chat?.sessionKey);

                // Disposing Tab A retires only Tab A; Tab B remains active.
                await service.disposeAgentAssistantTab({ tabId: requireTabId('tab-a') }, { windowId: 1 });
                expect(queryA.close).toHaveBeenCalled();
                expect(queryB.close).not.toHaveBeenCalled();
                const stateB = await service.getAgentAssistantState({ scope: scopeB, selection }, { windowId: 1 });
                expect(stateB.chat?.turn?.phase).not.toBe('cancelled');
            },
        );
    });

    it('serializes concurrent first sends for duplicate same-file tabs so only one claims the persisted session key', async () => {
        let releaseRecovery: (() => void) | null = null;
        let recoverCalls = 0;
        await withMockedClaudeService(
            {
                id: 'claude',
                displayName: 'Claude',
                binaryPath: '/fixture/claude',
                env: {},
                account: { tokenSource: 'ANTHROPIC_AUTH_TOKEN', apiProvider: 'firstParty' },
                recoverSession: async () => {
                    recoverCalls += 1;
                    if (recoverCalls === 1) {
                        await new Promise<void>((resolve) => {
                            releaseRecovery = resolve;
                        });
                    }
                    return null;
                },
            },
            async ({ service }) => {
                const queryA = new FakeClaudeQuery();
                const queryB = new FakeClaudeQuery();
                sdkMocks.query.mockReturnValueOnce(queryA).mockReturnValueOnce(queryB);
                const selection = { instanceId: 'claude', model: 'opus', effort: 'low', speedMode: 'standard' as const };
                const scopeA = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/dup.pdf',
                    title: 'dup.pdf',
                    tabId: requireTabId('tab-dup-a'),
                    documentInstanceId: requireDocumentInstanceId('inst-dup-a'),
                };
                const scopeB = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/dup.pdf',
                    title: 'dup.pdf',
                    tabId: requireTabId('tab-dup-b'),
                    documentInstanceId: requireDocumentInstanceId('inst-dup-b'),
                };

                const sendAPromise = service.sendAgentAssistantMessage({ text: 'Hello A', scope: scopeA, selection }, { windowId: 1 });
                const sendBPromise = service.sendAgentAssistantMessage({ text: 'Hello B', scope: scopeB, selection }, { windowId: 1 });
                await vi.waitFor(() => expect(releaseRecovery).not.toBeNull());
                releaseRecovery?.();
                const [sentA, sentB] = await Promise.all([sendAPromise, sendBPromise]);
                expect(sentA.ok).toBe(true);
                expect(sentB.ok).toBe(true);
                expect(sentA.state.chat?.sessionKey).toBe('claude:document:electron:/tmp/dup.pdf');
                expect(sentB.state.chat?.sessionKey).toBe('claude:document:electron:/tmp/dup.pdf#tab:1:tab-dup-b');
            },
        );
    });

    it('migrates the persisted session key and scope together on Save As and aborts sends if the window closes during probing', async () => {
        const recorded: Array<{ key: string; scopeKey: string }> = [];
        let windowOpen = true;
        let releaseModels: (() => void) | null = null;
        await withMockedClaudeService(
            {
                id: 'claude',
                displayName: 'Claude',
                binaryPath: '/fixture/claude',
                env: {},
                account: { tokenSource: 'ANTHROPIC_AUTH_TOKEN', apiProvider: 'firstParty' },
                onRecordSnapshot: (key, session) => {
                    recorded.push({ key, scopeKey: session.scope.key });
                },
                onSupportedModels: async () => {
                    if (releaseModels === null) {
                        await new Promise<void>((resolve) => {
                            releaseModels = resolve;
                        });
                    }
                    return [{ value: 'opus', displayName: 'Opus', resolvedModel: 'claude-opus-5-5' }];
                },
                isWindowOpen: (windowId) => windowId !== 2 || windowOpen,
            },
            async ({ service }) => {
                const selection = { instanceId: 'claude', model: 'opus', effort: 'low', speedMode: 'standard' as const };
                // Trigger send on window 2 while model probe is pending, then close window 2 before probe resolves.
                const scopeClosed = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/closed-win.pdf',
                    title: 'closed-win.pdf',
                    tabId: requireTabId('tab-win-2'),
                    documentInstanceId: requireDocumentInstanceId('inst-win-2'),
                };
                const pendingSend = service.sendAgentAssistantMessage({ text: 'Hi', scope: scopeClosed, selection }, { windowId: 2 });
                await vi.waitFor(() => expect(releaseModels).not.toBeNull());
                windowOpen = false;
                releaseModels?.();
                const closedResult = await pendingSend;
                expect(closedResult.ok).toBe(false);
                // Only the single metadata probe ran; no turn query was started for the closed window.
                expect(sdkMocks.query).toHaveBeenCalledTimes(1);

                // Now send on window 1, finish turn, Save As to a new path with the same documentInstanceId, and verify journal key matches scope.key.
                const querySaveAs = new FakeClaudeQuery();
                sdkMocks.query.mockReturnValueOnce(querySaveAs);
                const docInst = requireDocumentInstanceId('inst-save-as');
                const oldScope = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/old.pdf',
                    title: 'old.pdf',
                    tabId: requireTabId('tab-save-as'),
                    documentInstanceId: docInst,
                };
                const sent = await service.sendAgentAssistantMessage({ text: 'Initial', scope: oldScope, selection }, { windowId: 1 });
                expect(sent.ok).toBe(true);
                querySaveAs.push({
                    type: 'result',
                    subtype: 'success',
                    is_error: false,
                    errors: [],
                    usage: {
                        input_tokens: 1,
                        output_tokens: 1,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    },
                });
                await vi.waitFor(async () => {
                    const st = await service.getAgentAssistantState({ scope: oldScope, selection }, { windowId: 1 });
                    expect(st.chat?.turn?.phase).toBe('done');
                });

                const newScope = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/new.pdf',
                    title: 'new.pdf',
                    tabId: requireTabId('tab-save-as'),
                    documentInstanceId: docInst,
                };
                const afterSaveAs = await service.getAgentAssistantState({ scope: newScope, selection }, { windowId: 1 });
                expect(afterSaveAs.chat?.sessionKey).toBe('claude:document:electron:/tmp/new.pdf');
                expect(afterSaveAs.chat?.scope.key).toBe('document:electron:/tmp/new.pdf');
                expect(recorded.at(-1)).toEqual({
                    key: 'claude:document:electron:/tmp/new.pdf',
                    scopeKey: 'document:electron:/tmp/new.pdf',
                });

                // Save As mid-turn defers migration until turn settlement and persists under the newest path.
                const queryMidTurnSaveAs = new FakeClaudeQuery();
                sdkMocks.query.mockReturnValueOnce(queryMidTurnSaveAs);
                const sentMid = await service.sendAgentAssistantMessage({ text: 'Mid-turn', scope: newScope, selection }, { windowId: 1 });
                expect(sentMid.ok).toBe(true);
                const renamedMidScope = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/new-v2.pdf',
                    title: 'new-v2.pdf',
                    tabId: requireTabId('tab-save-as'),
                    documentInstanceId: docInst,
                };
                await service.getAgentAssistantState({ scope: renamedMidScope, selection }, { windowId: 1 });
                queryMidTurnSaveAs.push({
                    type: 'result',
                    subtype: 'success',
                    is_error: false,
                    errors: [],
                    usage: {
                        input_tokens: 1,
                        output_tokens: 1,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    },
                });
                await vi.waitFor(() => {
                    expect(recorded.at(-1)).toEqual({
                        key: 'claude:document:electron:/tmp/new-v2.pdf',
                        scopeKey: 'document:electron:/tmp/new-v2.pdf',
                    });
                });

                // Resetting a chat after a mid-turn Save As must not let deferred settlement migration re-insert the cleared transcript.
                const queryResetMidTurn = new FakeClaudeQuery();
                sdkMocks.query.mockReturnValueOnce(queryResetMidTurn);
                const sentReset = await service.sendAgentAssistantMessage(
                    { text: 'Before reset', scope: renamedMidScope, selection },
                    { windowId: 1 },
                );
                expect(sentReset.ok).toBe(true);
                const renamedBeforeResetScope = {
                    kind: 'document' as const,
                    key: 'document:electron:/tmp/new-v3.pdf',
                    title: 'new-v3.pdf',
                    tabId: requireTabId('tab-save-as'),
                    documentInstanceId: docInst,
                };
                await service.getAgentAssistantState({ scope: renamedBeforeResetScope, selection }, { windowId: 1 });
                await service.resetAgentAssistantChat({ scope: renamedBeforeResetScope, instanceId: 'claude' }, { windowId: 1 });
                const afterReset = await service.getAgentAssistantState({ scope: renamedBeforeResetScope, selection }, { windowId: 1 });
                expect(afterReset.chat?.items ?? []).toEqual([]);
            },
        );
    });

    it('suppresses synthetic error assistant messages and surfaces api_retry progress', async () => {
        const fakeQuery = new FakeClaudeQuery();
        sdkMocks.query.mockReturnValue(fakeQuery);
        const onAssistantMessage = vi.fn();
        const onApiRetry = vi.fn();
        const onError = vi.fn();
        const session = new ClaudeAgentAssistantSession({
            cwd: '/tmp',
            model: 'haiku',
            effort: 'low',
            speedMode: 'standard',
            mcpServerName: 'evb_viewer_embedded',
            mcpServerUrl: 'http://127.0.0.1:4123/mcp',
            mcpToken: 'tok',
            executablePath: '/opt/claude/bin/claude',
            env: {},
            callbacks: {
                onInitialized: vi.fn(),
                onTurnStarted: vi.fn(),
                onReasoningDelta: vi.fn(),
                onToolActivity: vi.fn(),
                onUsage: vi.fn(),
                onApiRetry,
                onAssistantMessage,
                onTurnCompleted: vi.fn(),
                onError,
            },
        });

        await session.sendMessage('Add bookmarks', [], 'haiku');
        fakeQuery.push({
            type: 'system',
            subtype: 'api_retry',
            attempt: 2,
            max_retries: 10,
            retry_delay_ms: 4000,
            error_status: null,
            error: 'unknown',
            uuid: 'retry-1',
            session_id: 'sess-1',
        });
        fakeQuery.push({
            type: 'assistant',
            uuid: 'synthetic-err',
            error: 'unknown',
            message: {
                content: [{ type: 'text', text: 'API Error: Connection refused (ECONNREFUSED)' }],
            },
        });
        fakeQuery.push({
            type: 'result',
            subtype: 'success',
            is_error: true,
            result: 'API Error: Connection refused (ECONNREFUSED)',
            errors: [],
            usage: { input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 },
        });
        await settleAsyncTicks();

        expect(onApiRetry).toHaveBeenCalledWith(expect.any(String), {
            attempt: 2,
            maxRetries: 10,
            delayMs: 4000,
            errorStatus: null,
            error: 'unknown',
        });
        expect(onAssistantMessage).not.toHaveBeenCalled();
        expect(onError).toHaveBeenCalledWith(expect.any(String), 'API Error: Connection refused (ECONNREFUSED)');
    });

    it('falls back to synthetic error assistant text when result has empty error payload', async () => {
        const fakeQuery = new FakeClaudeQuery();
        sdkMocks.query.mockReturnValue(fakeQuery);
        const onAssistantMessage = vi.fn();
        const onError = vi.fn();
        const session = new ClaudeAgentAssistantSession({
            cwd: '/tmp',
            model: 'haiku',
            effort: 'low',
            speedMode: 'standard',
            mcpServerName: 'evb_viewer_embedded',
            mcpServerUrl: 'http://127.0.0.1:4123/mcp',
            mcpToken: 'tok',
            executablePath: '/opt/claude/bin/claude',
            env: {},
            callbacks: {
                onInitialized: vi.fn(),
                onTurnStarted: vi.fn(),
                onReasoningDelta: vi.fn(),
                onToolActivity: vi.fn(),
                onUsage: vi.fn(),
                onAssistantMessage,
                onTurnCompleted: vi.fn(),
                onError,
            },
        });

        await session.sendMessage('Check', [], 'haiku');
        fakeQuery.push({
            type: 'assistant',
            uuid: 'synthetic-err-2',
            error: 'server_error',
            message: {
                content: [{ type: 'text', text: 'Upstream 502 error' }],
            },
        });
        fakeQuery.push({
            type: 'result',
            subtype: 'error_during_execution',
            is_error: true,
            errors: [''],
            api_error_status: 502,
            usage: { input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 },
        });
        await settleAsyncTicks();

        expect(onAssistantMessage).not.toHaveBeenCalled();
        expect(onError).toHaveBeenCalledWith(expect.any(String), {
            message: 'Upstream 502 error',
            status: 502,
            code: 'api_error_502',
        });
    });
});
