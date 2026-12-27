import { requireDocumentInstanceId } from '@contracts/documentInstanceId';
import { ref } from 'vue';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { requirePageIndex } from '@contracts/pageNumbers';
import { createDocumentAgentBookmarks } from '@app/modules/workspace-shell/agent/createDocumentAgentBookmarks';
import { afterAll, afterEach, describe, expect, it, vi } from 'vitest';
import { runtimeConfig } from '@electron/runtimeConfig';
import { request as createHttpRequest } from 'node:http';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { mkdtempSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import type { IAgentWorkspaceSnapshot, TAgentCommand } from '@contracts/agent';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePaneId } from '@contracts/editorPanes';
import { requireIsoTimestamp } from '@contracts/timestamps';
import { requireTabId } from '@contracts/windowTabs';
import {
    allocateAssistantTurnGeneration,
    clearAssistantMcpSessionScope,
    issueAssistantMcpToken,
    setActiveAssistantMcpSessionScope,
    setAssistantTurnSuccessorListener,
} from '@electron/features/agent/assistantMcpSessionScope';
import { requestAgentCommand, requestAgentWorkspaceSnapshot } from '@electron/features/agent/workspaceBridge';
import { getWindowByIdFromRegistry } from '@electron/window/registry';
import { requireSessionId } from '@contracts/shared';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { ASSISTANT_MCP_TOKEN_ENV } from '@electron/features/agent/codexAssistantConfig';
import {
    getLocalMcpCodexRegistrationTransport,
    getLocalMcpSetupSnippets,
    isLocalMcpServerRunning,
    processMcpRequest,
    shutdownLocalMcpServer,
    shutdownEmbeddedMcpServer,
    startEmbeddedMcpServer,
    startLocalMcpServer,
} from '@electron/features/agent/mcpServer';
import type {
    IAgentDocumentPageReadOptions,
    IAgentDocumentSearchOptions,
    IAgentDocumentTextOperationInput,
} from '@contracts/mcp/mcpServerCoreTypes';

const userDataPath = mkdtempSync(join(tmpdir(), 'evb-unit-mcp-userData-'));

afterAll(async () => {
    await rm(userDataPath, {
        recursive: true,
        force: true,
    });
});

vi.mock('electron', () => ({
    app: {
        getName: () => 'EVB Viewer Dev',
        getAppPath: () => '/tmp/app-root',
        getPath: (name: string) => (name === 'userData' ? userDataPath : join(tmpdir(), name)),
        getVersion: () => 'test',
        isPackaged: false,
    },
    BrowserWindow: { getFocusedWindow: () => null },
}));

vi.mock('@electron/window/registry', () => ({
    getAllRegisteredAppWindows: () => [],
    getRegisteredMainWindow: () => null,
    getWindowByIdFromRegistry: vi.fn(() => null),
}));

vi.mock('@electron/features/agent/workspaceBridge', () => ({
    requestAgentCommand: vi.fn(),
    requestAgentWorkspaceSnapshot: vi.fn(),
}));

const mocks = vi.hoisted(() => ({
    logger: {
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    },
}));

vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => mocks.logger }));

const lazyCopy = vi.hoisted(() => ({ entered: () => {} }));

vi.mock('@electron/file-access/documentStore', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    findWorkingCopyPathByOriginalPath: () => '/tmp/lazy.pdf',
    getWorkingCopyBackingEntry: () => ({}),
    // Materialization completes only when the caller aborts, so a lost signal stalls the test.
    ensureWorkingCopyMaterialized: (_path: string, { signal }: { signal?: AbortSignal }) =>
        new Promise((_resolve, reject) => {
            lazyCopy.entered();
            signal?.addEventListener('abort', () => reject(signal.reason), { once: true });
        }),
}));

interface IListToolsResult {
    tools?: IListToolsResultTool[];
}
interface IListToolsResultTool {
    annotations?: Record<string, unknown>;
    name: string;
}

const workspaceSnapshot: IAgentWorkspaceSnapshot = {
    capturedAt: requireIsoTimestamp('2026-06-01T00:00:00.000Z'),
    activePaneId: requirePaneId('pane-1'),
    activeTabId: requireTabId('tab-1'),
    summary: {
        mode: 'open-document',
        activeDocument: {
            tabId: requireTabId('tab-1'),
            paneId: requirePaneId('pane-1'),
            fileName: 'Grammar.pdf',
            originalPath: requireDocumentRef('/tmp/Grammar.pdf'),
            kind: 'pdf',
        },
        documentCount: 1,
        recentFileCount: 1,
        recentFilesResolved: true,
    },
    panes: [
        {
            paneId: requirePaneId('pane-1'),
            tabIds: [requireTabId('tab-1'), requireTabId('tab-empty')],
            activeTabId: requireTabId('tab-1'),
        },
    ],
    tabs: [
        {
            tabId: requireTabId('tab-1'),
            paneId: requirePaneId('pane-1'),
            fileName: 'Grammar.pdf',
            originalPath: requireDocumentRef('/tmp/Grammar.pdf'),
            isDirty: false,
            kind: 'pdf',
            workspaceAttached: true,
            hasPdf: true,
            isDjvu: false,
            isOpeningDocument: false,
            hasOpenError: false,
            currentPage: 5,
            totalPages: 25,
            readiness: {
                status: 'unknown',
                reasons: ['Page-level OCR coverage is not exposed to agents yet.'],
                ocr: {
                    status: 'unknown',
                    pageCount: 25,
                },
                recommendations: [
                    {
                        id: 'ocr_all_pages',
                        title: 'OCR all pages',
                        reason: 'If any pages lack a searchable text layer, OCRing all pages gives the agent consistent text access.',
                        toolName: 'evb.ocr_all_pages',
                    },
                ],
            },
        },
        {
            tabId: requireTabId('tab-empty'),
            paneId: requirePaneId('pane-1'),
            fileName: null,
            originalPath: null,
            isDirty: false,
            kind: 'empty',
            workspaceAttached: true,
            hasPdf: false,
            isDjvu: false,
            isOpeningDocument: false,
            hasOpenError: false,
            currentPage: null,
            totalPages: null,
            readiness: {
                status: 'empty',
                reasons: ['No document is open in this tab.'],
                recommendations: [],
            },
        },
    ],
    recentFiles: [
        {
            fileName: 'Recent Grammar.pdf',
            originalPath: requireDocumentRef('/tmp/Recent Grammar.pdf'),
            kind: 'pdf',
            openedAt: requireIsoTimestamp('2026-05-31T00:00:00.000Z'),
        },
    ],
    layout: {
        type: 'leaf',
        paneId: requirePaneId('pane-1'),
    },
};

let restoreFixtureMcpPort = () => {};

function useEphemeralLocalMcpPort() {
    // These lifecycle cases do not test a configured port. Bind directly to an
    // OS-assigned loopback port instead of releasing a socket before startup.
    const port = vi.spyOn(runtimeConfig, 'mcpPort').mockReturnValue(0);
    restoreFixtureMcpPort = () => port.mockRestore();
}

function createOptions() {
    return {
        identity: {
            name: 'evb_viewer_dev',
            title: 'EVB Viewer Dev',
            appName: 'EVB Viewer Dev',
            version: '1.2.3',
            isPackaged: false,
            userDataPath,
            host: '127.0.0.1',
            port: 38672,
        },
        getWorkspaceSnapshot: vi.fn(async (_windowId?: number) => workspaceSnapshot),
        runCommand: vi.fn(async (_command: TAgentCommand, _windowId?: number): Promise<Record<string, unknown>> => ({ ok: true })),
        inspectDocumentText: vi.fn(async ({ tab }: IAgentDocumentTextOperationInput<Record<never, never>>) => ({
            tabId: tab.tabId,
            textStatus: {
                status: 'complete',
                pageCount: 25,
                textPageCount: 25,
                missingTextPages: [],
                missingTextPageSample: [],
                coverage: 1,
            },
            recommendations: [],
        })),
        searchDocument: vi.fn(async ({ tab, options }: IAgentDocumentTextOperationInput<IAgentDocumentSearchOptions>) => ({
            tabId: tab.tabId,
            query: options.query,
            results: [
                {
                    pageNumber: 12,
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 10,
                    endOffset: 16,
                    excerpt: {
                        prefix: false,
                        suffix: false,
                        before: 'before ',
                        match: options.query,
                        after: ' after',
                    },
                },
            ],
            returnedResults: 1,
            totalAvailableResults: 1,
            truncated: false,
        })),
        readDocumentPages: vi.fn(
            async ({
                tab,
                options,
            }: IAgentDocumentTextOperationInput<IAgentDocumentPageReadOptions>): Promise<Record<string, unknown>> => ({
                tabId: tab.tabId,
                pageCount: 25,
                pages: options.pages.map((page) => ({
                    page,
                    hasText: true,
                    textLength: 12,
                    truncated: false,
                    text: `Page ${page} text`,
                })),
            }),
        ),
    };
}

type TMcpOptions = Parameters<typeof processMcpRequest>[1];

function request(options: TMcpOptions, method: string, params?: Record<string, unknown>, id: string | number = method) {
    return processMcpRequest(
        {
            jsonrpc: '2.0',
            id,
            method,
            ...(params === undefined ? {} : { params }),
        },
        options,
    );
}

function callTool(options: TMcpOptions, name: string, args: Record<string, unknown> = {}, id: string | number = name) {
    return request(
        options,
        'tools/call',
        {
            name,
            arguments: args,
        },
        id,
    );
}

function runAction(options: TMcpOptions, id: string, input?: Record<string, unknown>, extras: Record<string, unknown> = {}) {
    return callTool(
        options,
        'evb_run_action',
        {
            id,
            ...(input === undefined ? {} : { input }),
            ...extras,
        },
        id,
    );
}

function expectStructuredCloneable(value: unknown) {
    expect(() => structuredClone(value)).not.toThrow();
}

describe('processMcpRequest', () => {
    it.each([
        {
            id: 'annotation.create_text_markup',
            alias: { query: 'Heading' },
            primary: { text: 'Heading' },
            missing: { page: 1 },
        },
        {
            id: 'annotation.create_shape',
            alias: {
                tool: 'rectangle',
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.4,
            },
            primary: {
                shape: 'rectangle',
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.4,
            },
            missing: {
                x: 0.1,
                y: 0.2,
            },
        },
    ])('accepts alias-only $id inputs while refusing missing selectors and unknown fields', async ({ id, alias, primary, missing }) => {
        const options = createOptions();
        options.runCommand.mockImplementation(async (command) => {
            if (command.name !== 'run_action') {
                throw new Error('Expected an action command');
            }
            return {
                ok: true,
                dryRun: command.arguments.dryRun,
                input: command.arguments.input,
            };
        });
        for (const input of [alias, primary]) {
            const response = await runAction(options, id, input, { dryRun: true });
            expect(response?.error).toBeUndefined();
            expect(response?.result).toMatchObject({
                structuredContent: {
                    ok: true,
                    dryRun: true,
                    input,
                },
            });
            expect(response?.result).not.toHaveProperty('isError', true);
        }
        for (const input of [
            missing,
            {
                ...alias,
                unexpected: true,
            },
        ]) {
            const response = await runAction(options, id, input, { dryRun: true });
            expect(response?.result).toMatchObject({
                isError: true,
                structuredContent: { message: expect.stringContaining('did not match its advertised schema') },
            });
        }
    });

    it.each(['direct', 'wrapped'])('refuses insertion placement fields in %s bookmark updates while preserving additions', async (form) => {
        const options = createOptions();
        for (const placement of [{ parentPath: [0] }, { index: 0 }]) {
            const entry = {
                title: 'Renamed',
                ...placement,
            };
            const input =
                form === 'direct'
                    ? {
                          path: [1],
                          ...entry,
                      }
                    : {
                          path: [1],
                          bookmark: entry,
                      };
            const response = await runAction(options, 'bookmarks.update', input);
            expect(response?.result).toMatchObject({
                isError: true,
                structuredContent: { message: expect.stringContaining('did not match its advertised schema') },
            });
        }
        const update =
            form === 'direct'
                ? {
                      path: [1],
                      title: 'Renamed',
                  }
                : {
                      path: [1],
                      bookmark: { title: 'Renamed' },
                  };
        for (const [id, input] of [
            ['bookmarks.update', update],
            [
                'bookmarks.add',
                {
                    title: 'Inserted',
                    parentPath: [0],
                    index: 0,
                },
            ],
            [
                'bookmarks.add_batch',
                {
                    parentPath: [0],
                    bookmarks: [
                        {
                            title: 'Inserted',
                            index: 0,
                        },
                    ],
                },
            ],
        ] as const) {
            const response = await runAction(options, id, input);
            expect(response?.result).toMatchObject({ structuredContent: { ok: true } });
            expect(response?.result).not.toHaveProperty('isError', true);
        }
    });

    afterEach(async () => {
        await shutdownEmbeddedMcpServer();
        clearAssistantMcpSessionScope();
        setAssistantTurnSuccessorListener(null);
        vi.clearAllMocks();
        await shutdownLocalMcpServer();
        restoreFixtureMcpPort();
        restoreFixtureMcpPort = () => {};
        await rm(join(userDataPath, 'agent-mcp'), {
            recursive: true,
            force: true,
        }).catch(() => {});
        vi.unstubAllEnvs();
    });

    it('publishes generated local MCP tokens through the configured Codex env var', async () => {
        useEphemeralLocalMcpPort();
        vi.stubEnv(ASSISTANT_MCP_TOKEN_ENV, '');

        await startLocalMcpServer();

        expect(process.env[ASSISTANT_MCP_TOKEN_ENV]).toMatch(/^[\da-f]{64}$/u);
    });

    it('reuses the persisted local MCP token across server restarts', async () => {
        useEphemeralLocalMcpPort();
        vi.stubEnv(ASSISTANT_MCP_TOKEN_ENV, '');

        await startLocalMcpServer();
        const firstToken = process.env[ASSISTANT_MCP_TOKEN_ENV];

        await shutdownLocalMcpServer();
        expect(process.env[ASSISTANT_MCP_TOKEN_ENV]).toBeUndefined();

        await startLocalMcpServer();

        expect(process.env[ASSISTANT_MCP_TOKEN_ENV]).toBe(firstToken);
    });

    it('does not resurrect a canceled startup across start, stop, then start', async () => {
        useEphemeralLocalMcpPort();
        vi.stubEnv(ASSISTANT_MCP_TOKEN_ENV, '');

        const canceledStart = startLocalMcpServer();
        const stopping = shutdownLocalMcpServer();
        const restarted = startLocalMcpServer();

        await expect(canceledStart).rejects.toThrow('canceled by shutdown');
        await stopping;
        await restarted;
        expect(isLocalMcpServerRunning()).toBe(true);
    });

    it('keeps an unbound partial HTTP request unbound when a turn starts', async () => {
        const { descriptor, token } = await startEmbeddedMcpServer();
        const body = JSON.stringify({
            jsonrpc: '2.0',
            id: 1,
            method: 'tools/call',
            params: {
                name: 'evb_workspace_snapshot',
                arguments: {},
            },
        });
        const response = Promise.withResolvers<string>();
        const started = Promise.withResolvers<undefined>();
        const req = createHttpRequest(
            descriptor.url,
            {
                method: 'POST',
                headers: {
                    Authorization: `Bearer ${token}`,
                    'Content-Length': Buffer.byteLength(body),
                    Expect: '100-continue',
                },
            },
            (res) => {
                let data = '';
                res.on('data', (chunk) => {
                    data += String(chunk);
                });
                res.on('end', () => response.resolve(data));
            },
        );
        req.on('error', response.reject);
        req.on('continue', () => {
            req.write(body.slice(0, 1));
            started.resolve(undefined);
        });
        req.flushHeaders();
        await started.promise;
        setActiveAssistantMcpSessionScope({
            sessionKey: 's',
            scopeKey: 's',
            provider: 'codex',
            turnGeneration: 1,
            windowId: 42,
            tabId: requireTabId('tab-1'),
            documentRef: requireDocumentRef('/tmp/Grammar.pdf'),
            documentIdentity: null,
        });
        vi.mocked(getWindowByIdFromRegistry).mockReturnValue({ id: 42 } as never);
        vi.mocked(requestAgentWorkspaceSnapshot).mockResolvedValue(workspaceSnapshot);
        req.end(body.slice(1));
        expect(await response.promise).toContain('No active assistant turn');
        expect(requestAgentWorkspaceSnapshot).not.toHaveBeenCalled();
    });

    it.each([true, false])('only reads a saved revision in the same HTTP batch when its turn accepts it: %s', async (accepted) => {
        const target = {
            kind: 'revision' as const,
            tabId: requireTabId('tab-1'),
            sessionId: requireSessionId('session-1'),
            documentRef: requireDocumentRef('/tmp/Grammar.pdf'),
            sessionRevision: 1,
            documentRevisionToken: requireDocumentRevisionToken('rev-1'),
            documentInstanceId: requireDocumentInstanceId('document-1'),
        };
        const next = {
            ...target,
            sessionRevision: 2,
            documentRevisionToken: requireDocumentRevisionToken('rev-2'),
        };
        const binding = {
            sessionKey: 's',
            scopeKey: 's',
            provider: 'codex' as const,
            turnGeneration: 1,
            windowId: 42,
            tabId: target.tabId,
            documentRef: target.documentRef,
            documentIdentity: null,
            commandTarget: target,
        };
        setActiveAssistantMcpSessionScope(binding);
        setAssistantTurnSuccessorListener((current, successor) => {
            if (!accepted || current.turnGeneration !== 1) {
                return false;
            }
            setActiveAssistantMcpSessionScope({
                ...binding,
                commandTarget: successor.commandTarget,
            });
            return true;
        });
        vi.mocked(getWindowByIdFromRegistry).mockReturnValue({ id: 42 } as never);
        let saved = false;
        vi.mocked(requestAgentWorkspaceSnapshot).mockImplementation(async () => ({
            ...workspaceSnapshot,
            tabs: workspaceSnapshot.tabs.map((tab) =>
                tab.tabId === target.tabId
                    ? {
                          ...tab,
                          commandTarget: saved ? next : target,
                      }
                    : tab,
            ),
        }));
        vi.mocked(requestAgentCommand).mockImplementation(async (_window, _command, _timeout, _scope, _signal, onSuccessor) => {
            saved = true;
            onSuccessor?.({
                commandTarget: next,
                documentIdentity: null,
            });
            return { ok: true };
        });
        const { descriptor, token } = await startEmbeddedMcpServer();
        const response = await fetch(descriptor.url, {
            method: 'POST',
            headers: {
                Authorization: `Bearer ${token}`,
                'Content-Type': 'application/json',
            },
            body: JSON.stringify([
                {
                    jsonrpc: '2.0',
                    id: 1,
                    method: 'tools/call',
                    params: {
                        name: 'evb_run_action',
                        arguments: { id: 'file.save' },
                    },
                },
                {
                    jsonrpc: '2.0',
                    id: 2,
                    method: 'tools/call',
                    params: {
                        name: 'evb_workspace_snapshot',
                        arguments: {},
                    },
                },
            ]),
        });
        const result = await response.json();
        expect(saved).toBe(true);
        if (accepted) {
            expect(result[1].result.isError).not.toBe(true);
            expect(JSON.stringify(result[1])).toContain('rev-2');
        } else {
            expect(result[1].result.isError).toBe(true);
        }
    });

    it('projects each concurrent embedded MCP token to only its own bound tab even after the user switches tabs', async () => {
        const tabA = workspaceSnapshot.tabs[0]!;
        const tabB = {
            ...tabA,
            tabId: requireTabId('tab-2'),
            fileName: 'Aramaic.pdf',
            originalPath: requireDocumentRef('/tmp/Aramaic.pdf'),
        };
        const twoTabSnapshot: IAgentWorkspaceSnapshot = {
            ...workspaceSnapshot,
            // User switched focus to tab-2 while tab-1's assistant turn is running.
            activeTabId: tabB.tabId,
            summary: {
                ...workspaceSnapshot.summary,
                activeDocument: {
                    tabId: tabB.tabId,
                    paneId: tabB.paneId,
                    fileName: tabB.fileName,
                    originalPath: tabB.originalPath,
                    kind: tabB.kind,
                },
                documentCount: 2,
            },
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    activeTabId: tabB.tabId,
                    tabIds: [tabA.tabId, tabB.tabId],
                },
            ],
            tabs: [tabA, tabB],
        };
        const bindingA = {
            sessionKey: 'codex:document:/tmp/Grammar.pdf',
            scopeKey: 'document:/tmp/Grammar.pdf',
            provider: 'codex' as const,
            turnGeneration: allocateAssistantTurnGeneration(),
            windowId: 42,
            tabId: tabA.tabId,
            documentRef: tabA.originalPath,
            documentIdentity: null,
        };
        const bindingB = {
            sessionKey: 'codex:document:/tmp/Aramaic.pdf',
            scopeKey: 'document:/tmp/Aramaic.pdf',
            provider: 'codex' as const,
            turnGeneration: allocateAssistantTurnGeneration(),
            windowId: 42,
            tabId: tabB.tabId,
            documentRef: tabB.originalPath,
            documentIdentity: null,
        };
        const tokenA = issueAssistantMcpToken(bindingA.sessionKey);
        const tokenB = issueAssistantMcpToken(bindingB.sessionKey);
        setActiveAssistantMcpSessionScope(bindingA);
        setActiveAssistantMcpSessionScope(bindingB);
        vi.mocked(getWindowByIdFromRegistry).mockReturnValue({ id: 42 } as never);
        vi.mocked(requestAgentWorkspaceSnapshot).mockResolvedValue(twoTabSnapshot);
        vi.mocked(requestAgentCommand).mockResolvedValue({
            activeTabId: tabB.tabId,
            targetTabId: tabA.tabId,
            ranges: [],
        });

        const { descriptor } = await startEmbeddedMcpServer();
        const post = async (token: string, body: unknown) => {
            const response = await fetch(descriptor.url, {
                method: 'POST',
                headers: {
                    Authorization: `Bearer ${token}`,
                    'Content-Type': 'application/json',
                },
                body: JSON.stringify(body),
            });
            return response.json();
        };

        // Tab A's token sees ONLY tab-1 in snapshot and resources/list, never tab-2.
        const snapshotA = await post(tokenA, {
            jsonrpc: '2.0',
            id: 1,
            method: 'tools/call',
            params: { name: 'evb_workspace_snapshot', arguments: {} },
        });
        expect(snapshotA.result.structuredContent.activeTabId).toBe('tab-1');
        expect(snapshotA.result.structuredContent.tabs.map((t: { tabId: string }) => t.tabId)).toEqual(['tab-1']);

        const resourcesA = await post(tokenA, { jsonrpc: '2.0', id: 2, method: 'resources/list' });
        expect(JSON.stringify(resourcesA.result.resources)).toContain('tab-1');
        expect(JSON.stringify(resourcesA.result.resources)).not.toContain('tab-2');

        // Reading tab-1's page-labels succeeds and normalizes activeTabId to tab-1.
        const labelsA = await post(tokenA, {
            jsonrpc: '2.0',
            id: 3,
            method: 'tools/call',
            params: { name: 'evb_read_resource', arguments: { uri: 'evb://document/tab-1/page-labels' } },
        });
        expect(labelsA.result.isError).not.toBe(true);
        expect(labelsA.result.structuredContent.contents[0].text).not.toContain('tab-2');

        // Explicitly addressing tab-2 from tab-1's token fails at MCP ingress without dispatching a command.
        vi.mocked(requestAgentCommand).mockClear();
        const foreignRead = await post(tokenA, {
            jsonrpc: '2.0',
            id: 4,
            method: 'tools/call',
            params: { name: 'evb_read_resource', arguments: { uri: 'evb://document/tab-2/page-labels' } },
        });
        expect(foreignRead.result.isError).toBe(true);
        expect(requestAgentCommand).not.toHaveBeenCalled();

        // Concurrently, Tab B's token sees ONLY tab-2.
        const snapshotB = await post(tokenB, {
            jsonrpc: '2.0',
            id: 5,
            method: 'tools/call',
            params: { name: 'evb_workspace_snapshot', arguments: {} },
        });
        expect(snapshotB.result.structuredContent.activeTabId).toBe('tab-2');
        expect(snapshotB.result.structuredContent.tabs.map((t: { tabId: string }) => t.tabId)).toEqual(['tab-2']);
    });

    it('builds authenticated external MCP setup snippets through the stdio proxy transport', async () => {
        vi.stubEnv(ASSISTANT_MCP_TOKEN_ENV, '');

        const { descriptor, launchConfig, token } = await getLocalMcpCodexRegistrationTransport();
        const snippets = await getLocalMcpSetupSnippets();
        const cursorConfig = JSON.parse(snippets.cursor) as {
            mcpServers: Record<
                string,
                {
                    command: string;
                    args: string[];
                    env: Record<string, string>;
                }
            >;
        };

        expect(launchConfig.command).toBe(process.execPath);
        expect(launchConfig.args).toEqual([join('/tmp/app-root', 'scripts', 'evb-mcp-proxy.mjs')]);
        expect(launchConfig.env).toMatchObject({
            ELECTRON_RUN_AS_NODE: '1',
            EVB_MCP_URL: descriptor.url,
            EVB_MCP_TOKEN: token,
        });
        expect(snippets.codex).toContain('codex mcp add');
        expect(snippets.codex).toContain('EVB_MCP_TOKEN=');
        expect(snippets.claude).toContain('claude mcp add');
        expect(cursorConfig.mcpServers[descriptor.name]).toEqual({
            command: process.execPath,
            args: [join('/tmp/app-root', 'scripts', 'evb-mcp-proxy.mjs')],
            env: {
                ELECTRON_RUN_AS_NODE: '1',
                EVB_MCP_URL: descriptor.url,
                EVB_MCP_TOKEN: token,
            },
        });
    });

    it('keeps external action metadata destructive while allowing direct execution', async () => {
        const options = {
            ...createOptions(),
            callerKind: 'external' as const,
        };

        const initialized = await request(options, 'initialize', { protocolVersion: '2025-11-25' }, 1);
        const tools = await request(options, 'tools/list', undefined, 2);

        expect(JSON.stringify(initialized?.result)).toContain(
            'Capabilities with allow policy can be applied directly through evb_run_action',
        );
        const runActionTool = (tools?.result as IListToolsResult).tools?.find((tool) => tool.name === 'evb_run_action');
        expect(runActionTool?.annotations).toMatchObject({
            readOnlyHint: false,
            destructiveHint: true,
            idempotentHint: false,
            openWorldHint: false,
        });
    });

    it('lists capabilities compactly by default and keeps schemas behind full detail or describe', async () => {
        const options = createOptions();

        const compactResponse = await callTool(options, 'evb_list_capabilities', { domain: 'file' });
        const fullResponse = await callTool(options, 'evb_list_capabilities', {
            domain: 'file',
            detail: 'full',
        });
        const describeResponse = await callTool(options, 'evb_describe_capability', { id: 'file.repair_save' });

        expect(compactResponse?.result).toMatchObject({
            structuredContent: {
                detail: 'compact',
                capabilities: expect.arrayContaining([
                    expect.objectContaining({
                        id: 'file.repair_save',
                        risk: 'longRunning',
                        hasInputSchema: true,
                        hasOutputSchema: true,
                    }),
                    expect.objectContaining({
                        id: 'file.optimize_for_interaction',
                        risk: 'longRunning',
                    }),
                ]),
            },
        });
        expect(JSON.stringify(compactResponse?.result)).not.toContain('inputSchema');
        expect(fullResponse?.result).toMatchObject({
            structuredContent: {
                detail: 'full',
                capabilities: expect.arrayContaining([
                    expect.objectContaining({
                        id: 'file.repair_save',
                        inputSchema: expect.objectContaining({ additionalProperties: false }),
                    }),
                ]),
            },
        });
        expect(describeResponse?.result).toMatchObject({
            structuredContent: {
                capability: expect.objectContaining({
                    id: 'file.repair_save',
                    inputSchema: expect.objectContaining({ additionalProperties: false }),
                }),
            },
        });
    });

    it('normalizes compatibility aliases without advertising them as public capabilities', async () => {
        const options = createOptions();

        const compactResponse = await callTool(options, 'evb_list_capabilities');
        const describeAliasResponse = await callTool(options, 'evb_describe_capability', { id: 'page_numbering.preview' });
        await runAction(options, 'annotation.set_tool', { tool: 'highlight' });

        expect(JSON.stringify(compactResponse?.result)).not.toContain('page_numbering.preview');
        expect(JSON.stringify(compactResponse?.result)).not.toContain('annotation.set_tool');
        expect(describeAliasResponse?.result).toMatchObject({
            structuredContent: {
                requestedId: 'page_numbering.preview',
                capability: expect.objectContaining({ id: 'page_labels.preview' }),
            },
        });
        expect(options.runCommand).toHaveBeenCalledWith(
            {
                name: 'run_action',
                arguments: {
                    id: 'annotation.select_tool',
                    input: { tool: 'highlight' },
                },
            },
            undefined,
        );
    });

    it('allows external write run action calls directly in YOLO mode', async () => {
        const options = {
            ...createOptions(),
            callerKind: 'external' as const,
        };

        const response = await runAction(
            options,
            'annotation.create_text_markup',
            {
                page: 12,
                text: 'broken plural',
                markup: 'underline',
            },
            { tabId: 'tab-1' },
        );

        expect(response?.error).toBeUndefined();
        expect(response?.result).not.toHaveProperty('isError', true);
        expect(options.runCommand).toHaveBeenCalledWith(
            {
                name: 'run_action',
                arguments: {
                    tabId: 'tab-1',
                    id: 'annotation.create_text_markup',
                    input: {
                        page: 12,
                        text: 'broken plural',
                        markup: 'underline',
                    },
                },
            },
            undefined,
        );
    });

    it.each([
        ['view.activate_tab', false],
        ['view.activate_tab', true],
        ['view.go_to_page', false],
        ['view.go_to_page', true],
    ] as const)('keeps navigation passive for dry-run %s with nested target %s', async (id, nested) => {
        const options = createOptions();
        let snapshot = structuredClone(workspaceSnapshot);
        const other = {
            ...snapshot.tabs[0]!,
            tabId: requireTabId('tab-2'),
        };
        snapshot = {
            ...snapshot,
            tabs: [...snapshot.tabs, other],
            panes: snapshot.panes.map((pane) => ({
                ...pane,
                tabIds: [...pane.tabIds, other.tabId],
            })),
        };
        options.getWorkspaceSnapshot.mockImplementation(async (windowId) => {
            expect(windowId).toBe(42);
            return snapshot;
        });
        options.runCommand.mockImplementation(async (command) => {
            if (command.name === 'activate_tab' || command.name === 'go_to_page') {
                snapshot = {
                    ...snapshot,
                    activeTabId: other.tabId,
                };
                if (command.name === 'go_to_page') {
                    other.currentPage = command.arguments.page;
                }
            }
            return { ok: true };
        });
        const target = {
            tabId: 'tab-2',
            ...(id === 'view.go_to_page' ? { page: 9 } : {}),
        };
        const response = await runAction(
            options,
            id,
            {
                ...(id === 'view.go_to_page' ? { page: 9 } : {}),
                ...(nested ? { tabId: 'tab-2' } : {}),
            },
            {
                windowId: 42,
                dryRun: true,
                ...(nested ? {} : { tabId: 'tab-2' }),
            },
        );
        expect(response?.result).toMatchObject({
            structuredContent: {
                actionId: id,
                dryRun: true,
                wouldRun: true,
                targetTabId: 'tab-2',
                ...(id === 'view.go_to_page' ? { page: 9 } : {}),
            },
        });
        expect(snapshot.activeTabId).toBe('tab-1');
        expect(other.currentPage).toBe(5);
        expect(options.runCommand).not.toHaveBeenCalled();

        const actual = await runAction(options, id, target, { windowId: 42 });
        expect(actual?.result).not.toHaveProperty('isError', true);
        expect(snapshot.activeTabId).toBe('tab-2');
        expect(other.currentPage).toBe(id === 'view.go_to_page' ? 9 : 5);
        expect(options.runCommand).toHaveBeenCalledOnce();
    });

    it.each([
        {
            id: 'view.activate_tab',
            tabId: 'missing',
        },
        {
            id: 'view.go_to_page',
            tabId: 'tab-1',
            page: 0,
        },
    ])('rejects invalid passive navigation intent $id', async (args) => {
        const options = createOptions();
        const response = await callTool(options, 'evb_run_action', {
            ...args,
            dryRun: true,
        });
        expect(response?.result).toMatchObject({ isError: true });
        expect(options.runCommand).not.toHaveBeenCalled();
    });

    it('rejects non-read capabilities on the read-only action tool', async () => {
        const options = createOptions();

        const writeResponse = await callTool(options, 'evb_read_action', {
            tabId: 'tab-1',
            id: 'bookmarks.apply_plan',
            input: { entries: [] },
        });
        const destructiveResponse = await callTool(options, 'evb_read_action', {
            tabId: 'tab-1',
            id: 'bookmarks.delete',
            input: {
                path: [0],
                revision: 0,
            },
        });

        expect(writeResponse?.result).toMatchObject({
            isError: true,
            structuredContent: { message: 'Capability bookmarks.apply_plan is write; use evb_run_action for non-read capabilities.' },
        });
        expect(destructiveResponse?.result).toMatchObject({
            isError: true,
            structuredContent: { message: 'Capability bookmarks.delete is destructive; use evb_run_action for non-read capabilities.' },
        });
        expect(options.runCommand).not.toHaveBeenCalled();
    });

    it('returns MCP image content for rendered page capture results', async () => {
        const options = createOptions();
        options.runCommand.mockResolvedValueOnce({
            ok: true,
            actionId: 'document.capture_page_image',
            pageNumber: 4,
            image: {
                mimeType: 'image/png',
                sizeBytes: 3,
                data: 'aW1n',
            },
        });

        const response = await runAction(
            options,
            'document.capture_page_image',
            {
                page: 4,
                region: 'top',
            },
            { tabId: 'tab-1' },
        );

        expectStructuredCloneable(response);
        expect(options.runCommand).toHaveBeenCalledWith(
            {
                name: 'run_action',
                arguments: {
                    tabId: 'tab-1',
                    id: 'document.capture_page_image',
                    input: {
                        page: 4,
                        region: 'top',
                    },
                },
            },
            undefined,
        );
        expect(response?.result).toMatchObject({
            structuredContent: {
                image: {
                    mimeType: 'image/png',
                    sizeBytes: 3,
                },
            },
            content: expect.arrayContaining([
                expect.objectContaining({
                    type: 'image',
                    mimeType: 'image/png',
                    data: 'aW1n',
                }),
            ]),
        });
        const result = response?.result as {
            content?: Array<{
                type: string;
                text?: string;
            }>;
            structuredContent?: unknown;
        };
        expect(JSON.stringify(result.structuredContent)).not.toContain('"data":"aW1n"');
        expect(result.content?.find((item) => item.type === 'text')?.text).not.toContain('"data"');
    });

    it('agent Cancel releases a wait for a lazily backed copy before it materializes', async () => {
        const { searchAgentDocument } = await import('@electron/features/agent/documentText');
        const entered = Promise.withResolvers<undefined>();
        lazyCopy.entered = () => entered.resolve(undefined);
        const controller = new AbortController();
        const window = { webContents: { id: 7 } } as never;
        const input = {
            tab: {
                kind: 'pdf',
                tabId: 'tab-1',
                fileName: 'lazy.pdf',
                originalPath: '/tmp/lazy.pdf',
                totalPages: 1,
            },
            options: { query: 'needle' },
        } as never;
        let settled = false;
        let rejected = false;
        const search = searchAgentDocument(window, input, controller.signal).then(
            () => {
                settled = true;
            },
            () => {
                settled = true;
                rejected = true;
            },
        );

        await entered.promise;
        controller.abort(new DOMException('Cancel', 'AbortError'));
        await new Promise<void>((resolve) => setImmediate(resolve));
        expect(settled).toBe(true);
        expect(rejected).toBe(true);
        await search;
    });

    it('clamps document page reads to the target tab page count before expansion', async () => {
        const options = createOptions();

        await runAction(options, 'document.read_pages', {
            startPage: 1,
            endPage: 1000,
        });

        expect(options.readDocumentPages).toHaveBeenCalledWith(
            {
                tab: workspaceSnapshot.tabs[0],
                options: { pages: Array.from({ length: 25 }, (_value, index) => index + 1) },
            },
            undefined,
        );
    });

    it('batches document page range reads over 50 pages with range continuation instead of failing', async () => {
        const options = createOptions();
        options.getWorkspaceSnapshot.mockResolvedValue({
            ...workspaceSnapshot,
            tabs: [
                {
                    ...workspaceSnapshot.tabs[0]!,
                    totalPages: 1000,
                },
            ],
        });

        const response = await runAction(options, 'document.read_pages', {
            startPage: 1,
            endPage: 1000,
        });

        expect(response?.result).not.toHaveProperty('isError', true);
        expect(options.readDocumentPages).toHaveBeenCalledWith(
            {
                tab: expect.objectContaining({ totalPages: 1000 }),
                options: { pages: Array.from({ length: 50 }, (_value, index) => index + 1) },
            },
            undefined,
        );
        expect(response?.result).toMatchObject({
            structuredContent: {
                requestedPageCount: 1000,
                returnedPageCount: 50,
                remainingPageCount: 950,
                maxPagesPerRequest: 50,
                truncated: true,
                nextStartPage: 51,
                nextEndPage: 1000,
            },
        });
        expect((response?.result as { structuredContent?: Record<string, unknown> }).structuredContent).not.toHaveProperty('nextPages');
    });

    it('batches sparse document.read_pages and evb_read_document_pages requests over 50 pages and supports follow-up continuation', async () => {
        const options = createOptions();
        options.getWorkspaceSnapshot.mockResolvedValue({
            ...workspaceSnapshot,
            tabs: [
                {
                    ...workspaceSnapshot.tabs[0]!,
                    totalPages: 380,
                },
            ],
        });
        const firstFifty = Array.from({ length: 50 }, (_value, index) => index + 1);
        const tailPages = [370, 371, 372, 373, 374, 378, 379, 380];

        const firstBatch = await callTool(options, 'evb_read_action', {
            id: 'document.read_pages',
            input: {
                pages: [...firstFifty, ...tailPages],
                maxCharsPerPage: 6000,
            },
        });

        expect(firstBatch?.result).not.toHaveProperty('isError', true);
        expect(options.readDocumentPages).toHaveBeenNthCalledWith(
            1,
            {
                tab: expect.objectContaining({ totalPages: 380 }),
                options: {
                    pages: firstFifty,
                    maxCharsPerPage: 6000,
                },
            },
            undefined,
        );
        expect(firstBatch?.result).toMatchObject({
            structuredContent: {
                requestedPageCount: 58,
                returnedPageCount: 50,
                remainingPageCount: 8,
                maxPagesPerRequest: 50,
                truncated: true,
                nextPages: tailPages,
            },
        });

        const nextPages = (firstBatch?.result as { structuredContent?: { nextPages?: number[] } }).structuredContent?.nextPages;
        const secondBatch = await callTool(options, 'evb_read_document_pages', {
            pages: nextPages,
            maxCharsPerPage: 6000,
        });

        expect(secondBatch?.result).not.toHaveProperty('isError', true);
        expect(options.readDocumentPages).toHaveBeenNthCalledWith(
            2,
            {
                tab: expect.objectContaining({ totalPages: 380 }),
                options: {
                    pages: tailPages,
                    maxCharsPerPage: 6000,
                },
            },
            undefined,
        );
        expect(secondBatch?.result).toMatchObject({
            structuredContent: {
                requestedPageCount: 8,
                returnedPageCount: 8,
                remainingPageCount: 0,
                maxPagesPerRequest: 50,
                truncated: false,
            },
        });
    });

    it('preserves all remaining pages across multi-batch sparse and mixed range+pages continuations', async () => {
        const options = createOptions();
        options.getWorkspaceSnapshot.mockResolvedValue({
            ...workspaceSnapshot,
            tabs: [
                {
                    ...workspaceSnapshot.tabs[0]!,
                    totalPages: 400,
                },
            ],
        });

        const sparsePages = Array.from({ length: 120 }, (_value, index) => index * 2 + 1);
        const collectedSparse: number[] = [];
        let sparseArgs: Record<string, unknown> = { pages: sparsePages };
        for (let batch = 0; batch < 3; batch += 1) {
            const response = await callTool(options, 'evb_read_document_pages', sparseArgs);
            expect(response?.result).not.toHaveProperty('isError', true);
            const structured = (
                response?.result as {
                    structuredContent: {
                        pages: Array<{ page: number }>;
                        truncated: boolean;
                        remainingPageCount: number;
                        nextPages?: number[];
                        nextStartPage?: number;
                        nextEndPage?: number;
                    };
                }
            ).structuredContent;
            collectedSparse.push(...structured.pages.map((entry) => entry.page));
            if (batch < 2) {
                expect(structured.truncated).toBe(true);
                expect(structured.nextPages).toHaveLength(120 - (batch + 1) * 50);
                sparseArgs = { pages: structured.nextPages };
            } else {
                expect(structured.truncated).toBe(false);
                expect(structured.remainingPageCount).toBe(0);
            }
        }
        expect(collectedSparse).toEqual(sparsePages);

        const collectedMixed: number[] = [];
        let mixedArgs: Record<string, unknown> = {
            startPage: 1,
            endPage: 120,
            pages: [300],
        };
        for (let batch = 0; batch < 3; batch += 1) {
            const response = await callTool(options, 'evb_read_action', {
                id: 'document.read_pages',
                input: mixedArgs,
            });
            expect(response?.result).not.toHaveProperty('isError', true);
            const structured = (
                response?.result as {
                    structuredContent: {
                        pages: Array<{ page: number }>;
                        truncated: boolean;
                        remainingPageCount: number;
                        nextPages?: number[];
                        nextStartPage?: number;
                        nextEndPage?: number;
                    };
                }
            ).structuredContent;
            collectedMixed.push(...structured.pages.map((entry) => entry.page));
            if (batch < 2) {
                expect(structured.truncated).toBe(true);
                expect(structured.nextStartPage).toBe((batch + 1) * 50 + 1);
                expect(structured.nextEndPage).toBe(120);
                expect(structured.nextPages).toEqual([300]);
                mixedArgs = {
                    startPage: structured.nextStartPage,
                    endPage: structured.nextEndPage,
                    pages: structured.nextPages,
                };
            } else {
                expect(structured.truncated).toBe(false);
                expect(structured.remainingPageCount).toBe(0);
            }
        }
        expect(collectedMixed).toEqual([...Array.from({ length: 120 }, (_value, index) => index + 1), 300]);
    });

    it('uses range continuation for large contiguous page lists and falls back to page 1 when currentPage is null', async () => {
        const options = createOptions();
        options.getWorkspaceSnapshot.mockResolvedValue({
            ...workspaceSnapshot,
            tabs: [
                {
                    ...workspaceSnapshot.tabs[0]!,
                    currentPage: null,
                    totalPages: 200,
                },
            ],
        });

        const largeList = await callTool(options, 'evb_read_action', {
            id: 'document.read_pages',
            input: { pages: Array.from({ length: 120 }, (_value, index) => index + 1) },
        });
        expect(largeList?.result).toMatchObject({
            structuredContent: {
                requestedPageCount: 120,
                returnedPageCount: 50,
                remainingPageCount: 70,
                truncated: true,
                nextStartPage: 51,
                nextEndPage: 120,
            },
        });

        const fallbackRead = await callTool(options, 'evb_read_action', {
            id: 'document.read_pages',
            input: {},
        });
        expect(fallbackRead?.result).not.toHaveProperty('isError', true);
        expect(options.readDocumentPages).toHaveBeenLastCalledWith(
            {
                tab: expect.objectContaining({ currentPage: null, totalPages: 200 }),
                options: { pages: [1] },
            },
            undefined,
        );
    });

    it('allows scoped document searches over 50 pages, elides whole-document page filters, and caps oversized subsets', async () => {
        const options = createOptions();
        options.getWorkspaceSnapshot.mockResolvedValue({
            ...workspaceSnapshot,
            tabs: [
                {
                    ...workspaceSnapshot.tabs[0]!,
                    totalPages: 380,
                },
            ],
        });

        const scoped = await callTool(options, 'evb_read_action', {
            id: 'document.search',
            input: {
                query: 'Grammar',
                startPage: 1,
                endPage: 100,
            },
        });
        expect(scoped?.result).not.toHaveProperty('isError', true);
        expect(options.searchDocument).toHaveBeenNthCalledWith(
            1,
            {
                tab: expect.objectContaining({ totalPages: 380 }),
                options: {
                    query: 'Grammar',
                    pages: Array.from({ length: 100 }, (_value, index) => index + 1),
                },
            },
            undefined,
        );

        const wholeDoc = await callTool(options, 'evb_search_document', {
            query: 'Grammar',
            startPage: 1,
            endPage: 380,
        });
        expect(wholeDoc?.result).not.toHaveProperty('isError', true);
        expect(options.searchDocument).toHaveBeenNthCalledWith(
            2,
            {
                tab: expect.objectContaining({ totalPages: 380 }),
                options: { query: 'Grammar' },
            },
            undefined,
        );

        options.getWorkspaceSnapshot.mockResolvedValueOnce({
            ...workspaceSnapshot,
            tabs: [
                {
                    ...workspaceSnapshot.tabs[0]!,
                    totalPages: 2400,
                },
            ],
        });
        const largeScoped = await callTool(options, 'evb_viewer_search_open_document', {
            query: 'Grammar',
            startPage: 1,
            endPage: 2001,
        });
        expect(largeScoped?.result).not.toHaveProperty('isError', true);
        expect(options.searchDocument).toHaveBeenNthCalledWith(
            3,
            {
                tab: expect.objectContaining({ totalPages: 2400 }),
                options: {
                    query: 'Grammar',
                    pages: Array.from({ length: 2001 }, (_value, index) => index + 1),
                },
            },
            undefined,
        );

        options.getWorkspaceSnapshot.mockResolvedValueOnce({
            ...workspaceSnapshot,
            tabs: [
                {
                    ...workspaceSnapshot.tabs[0]!,
                    totalPages: 60_000,
                },
            ],
        });
        const oversizedSubset = await callTool(options, 'evb_read_action', {
            id: 'document.search',
            input: {
                query: 'Grammar',
                startPage: 1,
                endPage: 55_000,
            },
        });
        expect(oversizedSubset?.result).toMatchObject({
            isError: true,
            structuredContent: { message: expect.stringContaining('maximum is 50000 pages') },
        });
    });

    it('advertises only read-only capabilities in evb_read_action inputSchema', async () => {
        const options = createOptions();
        const tools = await request(options, 'tools/list', undefined, 99);
        const readActionTool = (
            tools?.result as {
                tools?: Array<{ name: string; inputSchema?: { oneOf?: Array<{ properties?: { id?: { const?: string } } }> } }>;
            }
        ).tools?.find((tool) => tool.name === 'evb_read_action');
        const advertisedIds = (readActionTool?.inputSchema?.oneOf ?? [])
            .map((branch) => branch.properties?.id?.const)
            .filter((id): id is string => typeof id === 'string');

        expect(advertisedIds).toContain('document.read_pages');
        expect(advertisedIds).toContain('document.search');
        expect(advertisedIds).toContain('page_labels.preview');
        expect(advertisedIds).not.toContain('bookmarks.apply_plan');
        expect(advertisedIds).not.toContain('document.capture_page_image');
        expect(advertisedIds).not.toContain('view.go_to_page');
    });

    it.each(['document.inspect_text', 'document.search', 'document.read_pages'])(
        'resolves the %s tab in the window the request names',
        async (id) => {
            const options = createOptions();
            const response = await callTool(options, 'evb_read_action', {
                id,
                windowId: 42,
                input: id === 'document.search' ? { query: 'Grammar' } : {},
            });

            expect(response?.error).toBeUndefined();
            expect(response?.result).toMatchObject({ structuredContent: { tabId: 'tab-1' } });
            expect(response?.result).not.toHaveProperty('isError', true);
            expect(options.getWorkspaceSnapshot).toHaveBeenCalledWith(42);
            expect(options.getWorkspaceSnapshot).not.toHaveBeenCalledWith(undefined);
        },
    );

    it.each([
        ['toc.read', 'toc'],
        ['annotation.list', 'annotations'],
    ])('returns the same metadata through %s and its resource', async (id, kind) => {
        const options = createOptions();
        const metadata = {
            entries: [
                {
                    title: '한글 “Chapter”',
                    page: 7,
                },
            ],
            issues: [],
        };
        options.runCommand.mockResolvedValue(metadata);
        const uri = `evb://document/tab-1/${kind}`;
        const action = await callTool(options, 'evb_read_action', {
            id,
            windowId: 42,
        });
        const resource = await request(options, 'resources/read', {
            uri,
            windowId: 42,
        });
        expect(action?.result).toMatchObject({ structuredContent: metadata });
        expect(action?.result).toMatchObject({
            content: [
                {
                    type: 'text',
                    text: JSON.stringify(metadata),
                },
            ],
        });
        expect(resource?.result).toMatchObject({
            contents: [
                {
                    uri,
                    mimeType: 'application/json',
                    text: JSON.stringify(metadata, null, 2),
                },
            ],
        });
        expect(options.runCommand).toHaveBeenCalledWith(
            {
                name: 'read_resource',
                arguments: {
                    tabId: 'tab-1',
                    uri,
                },
            },
            42,
        );
    });

    it('keeps a metadata command scope rejection in the tool error result', async () => {
        const options = createOptions();
        options.runCommand.mockRejectedValue(new Error('Document revision changed before execution.'));
        const response = await callTool(options, 'evb_read_action', { id: 'bookmarks.read' });
        expect(response?.result).toMatchObject({
            isError: true,
            structuredContent: {
                code: 'tool_execution_failed',
                message: 'Document revision changed before execution.',
                capabilityId: 'bookmarks.read',
            },
        });
    });

    it('dispatches go-to-page commands with normalized page numbers', async () => {
        const options = createOptions();

        await callTool(options, 'evb_go_to_page', {
            tabId: 'tab-1',
            page: 8.9,
        });

        expect(options.runCommand).toHaveBeenCalledWith(
            {
                name: 'go_to_page',
                arguments: {
                    tabId: 'tab-1',
                    page: 8,
                },
            },
            undefined,
        );
    });

    it('routes implicit reads to getDefaultTabId even when the user activates another tab', async () => {
        const options = createOptions();
        const switchedSnapshot: IAgentWorkspaceSnapshot = {
            ...workspaceSnapshot,
            activeTabId: requireTabId('tab-2'),
            summary: {
                ...workspaceSnapshot.summary,
                activeDocument: {
                    tabId: requireTabId('tab-2'),
                    paneId: requirePaneId('pane-1'),
                    fileName: 'Other.pdf',
                    originalPath: requireDocumentRef('/tmp/Other.pdf'),
                    kind: 'pdf',
                },
                documentCount: 2,
            },
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-1'), requireTabId('tab-2'), requireTabId('tab-empty')],
                    activeTabId: requireTabId('tab-2'),
                },
            ],
            tabs: [
                ...workspaceSnapshot.tabs,
                {
                    ...workspaceSnapshot.tabs[0]!,
                    tabId: requireTabId('tab-2'),
                    fileName: 'Other.pdf',
                    originalPath: requireDocumentRef('/tmp/Other.pdf'),
                },
            ],
        };
        options.getWorkspaceSnapshot.mockResolvedValue(switchedSnapshot);

        const response = await callTool(
            {
                ...options,
                getDefaultTabId: () => requireTabId('tab-1'),
            },
            'evb_search_document',
            { query: 'Heading' },
        );

        expect(response?.result).not.toHaveProperty('isError', true);
        expect(options.searchDocument).toHaveBeenCalledWith(
            expect.objectContaining({
                tab: expect.objectContaining({ tabId: 'tab-1' }),
            }),
            undefined,
        );

        const bookmarksRead = await runAction(
            {
                ...options,
                getDefaultTabId: () => requireTabId('tab-1'),
            },
            'bookmarks.read',
        );
        expect(bookmarksRead?.result).not.toHaveProperty('isError', true);
        expect(options.runCommand).toHaveBeenCalledWith(
            expect.objectContaining({
                name: 'read_resource',
                arguments: {
                    tabId: 'tab-1',
                    uri: 'evb://document/tab-1/bookmarks',
                },
            }),
            undefined,
        );
    });

    it('rejects empty page lists, invalid or over-cap OCR language requests, and nested bookmark placement fields', async () => {
        const options = createOptions();
        for (const [id, input] of [
            ['document.search', { query: 'Heading', pages: [] }],
            ['document.read_pages', { pages: [] }],
            ['ocr.start', { languages: [] }],
            ['ocr.start', { languages: ['hebx'] }],
            ['ocr.start', { languages: ['hebx', 'eng'] }],
            ['ocr.start', { languages: ['eng', 'eng'] }],
            ['ocr.start', { languages: ['eng', 'rus', 'ell', 'heb', 'deu'] }],
            ['bookmarks.add', { bookmark: { title: 'Ch 1', index: 0 } }],
            ['bookmarks.add', { bookmark: { title: 'Ch 1', parentPath: [0] } }],
        ] as const) {
            const response = await runAction(options, id, input as Record<string, unknown>);
            expect(response?.result).toMatchObject({
                isError: true,
                structuredContent: { message: expect.stringContaining('did not match its advertised schema') },
            });
        }

        const multilingualResponse = await runAction(options, 'ocr.start', { languages: ['heb', 'eng', 'ell', 'rus'] });
        expect(multilingualResponse?.result).not.toHaveProperty('isError', true);
    });
});

describe('bookmark and destructive writes in YOLO mode', () => {
    it('executes bookmark tree replacements, child updates, and deletes directly for internal and external callers', async () => {
        const bookmark = (title: string, items: IPdfBookmarkEntry[] = []): IPdfBookmarkEntry => ({
            title,
            items,
            pageIndex: requirePageIndex(0),
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
        });
        const before = [bookmark('Parent', [bookmark('Child')])];
        const bookmarkItems = ref<IPdfBookmarkEntry[]>(before);
        let bookmarksRevision = 0;
        const owner = createDocumentAgentBookmarks({
            bookmarkItems,
            bookmarksDirty: ref(false),
            getBookmarksRevision: () => bookmarksRevision,
            totalPages: ref(3),
            t: (key) => key,
            handleBookmarksChange: ({ bookmarks }) => {
                bookmarkItems.value = [...bookmarks];
                bookmarksRevision += 1;
            },
        });
        const options = createOptions();
        options.runCommand.mockImplementation(async (command) => {
            if (command.name !== 'run_action') {
                throw new Error('Unexpected command');
            }
            const { id, input = {}, dryRun } = command.arguments;
            if (dryRun) {
                return {
                    id,
                    dryRun: true,
                };
            }
            if (id === 'bookmarks.set_tree') {
                return { ...owner.setAgentBookmarkTree(input, id) };
            }
            if (id === 'bookmarks.apply_plan') {
                return { ...owner.applyAgentBookmarkPlan(input, id) };
            }
            if (id === 'bookmarks.update') {
                return { ...owner.updateAgentBookmark(input, id) };
            }
            if (id === 'bookmarks.preview_tree') {
                return { ...owner.previewAgentBookmarkPlan(input, id) };
            }
            if (id === 'bookmarks.delete') {
                return { ...owner.deleteAgentBookmark(input, id) };
            }
            throw new Error(`Unexpected action ${id}`);
        });

        const preview = await runAction(options, 'bookmarks.preview_tree', { bookmarks: [] });
        expect(preview?.result).toMatchObject({ structuredContent: { diff: { removedCount: 2 } } });
        expect(bookmarkItems.value).toEqual(before);

        for (const [id, input] of [
            ['bookmarks.set_tree', { bookmarks: [] }],
            ['bookmarks.apply_plan', { entries: [] }],
            [
                'bookmarks.update',
                {
                    path: [0],
                    children: [],
                },
            ],
        ] as const) {
            const dryRun = await runAction(options, id, input, {
                tabId: 'tab-1',
                dryRun: true,
            });
            expect(dryRun?.result).toMatchObject({ structuredContent: { dryRun: true } });
            expect(bookmarkItems.value).toEqual(before);
        }

        const planApplied = await runAction(options, 'bookmarks.apply_plan', {
            entries: [
                {
                    level: 1,
                    title: 'Volume 1',
                    page: 1,
                },
                {
                    level: 2,
                    title: 'Chapter 1',
                    page: 2,
                },
            ],
        });
        expect(planApplied?.result).not.toHaveProperty('isError', true);
        expect(bookmarkItems.value.map((entry) => entry.title)).toEqual(['Volume 1']);
        expect(bookmarkItems.value[0]?.items.map((entry) => entry.title)).toEqual(['Chapter 1']);

        const childrenUpdated = await runAction(options, 'bookmarks.update', {
            path: [0],
            children: [
                {
                    title: 'Updated Child',
                    page: 3,
                },
            ],
        });
        expect(childrenUpdated?.result).not.toHaveProperty('isError', true);
        expect(bookmarkItems.value[0]?.items.map((entry) => entry.title)).toEqual(['Updated Child']);

        const deleted = await runAction(options, 'bookmarks.delete', {
            path: [0, 0],
            revision: bookmarksRevision,
        });
        expect(deleted?.result).not.toHaveProperty('isError', true);
        expect(bookmarkItems.value[0]?.items).toEqual([]);

        const externalUpdate = await runAction(
            {
                ...options,
                callerKind: 'external',
            },
            'bookmarks.update',
            {
                path: [0],
                title: 'External Rename',
            },
        );
        expect(externalUpdate?.result).not.toHaveProperty('isError', true);
        expect(bookmarkItems.value[0]?.title).toBe('External Rename');
    });

    it('exposes opening-page MCP resource, capabilities, aliases, and workflow guidance', async () => {
        const options = createOptions();
        options.runCommand.mockImplementation(async (command: TAgentCommand) => {
            if (command.name === 'read_resource' && command.arguments.uri.endsWith('/opening-page')) {
                return {
                    uri: command.arguments.uri,
                    tabId: command.arguments.tabId,
                    status: 'ready',
                    schemaVersion: 1,
                    totalPages: 25,
                    openingPage: 2,
                    effectiveOpeningPage: 2,
                    isDefault: false,
                    openingPageLabel: 'Cover',
                    dirty: false,
                    resolved: true,
                };
            }
            if (command.name === 'run_action' && command.arguments.id === 'document.set_opening_page') {
                return {
                    ok: true,
                    actionId: 'document.set_opening_page',
                    changed: true,
                    openingPage: command.arguments.input?.page ?? null,
                };
            }
            return { ok: true };
        });

        const resourcesResponse = await processMcpRequest(
            {
                jsonrpc: '2.0',
                id: 'res-list',
                method: 'resources/list',
            },
            options,
        );
        const resources = (resourcesResponse?.result as { resources: Array<{ uri: string }> }).resources;
        expect(resources.some((resource) => resource.uri === 'evb://document/tab-1/opening-page')).toBe(true);

        const readResponse = await processMcpRequest(
            {
                jsonrpc: '2.0',
                id: 'read-opening',
                method: 'tools/call',
                params: {
                    name: 'evb_read_action',
                    arguments: { id: 'opening_page.read' },
                },
            },
            options,
        );
        expect(readResponse?.result).toMatchObject({
            structuredContent: {
                openingPage: 2,
                effectiveOpeningPage: 2,
                openingPageLabel: 'Cover',
            },
        });

        const setResponse = await processMcpRequest(
            {
                jsonrpc: '2.0',
                id: 'set-opening',
                method: 'tools/call',
                params: {
                    name: 'evb_run_action',
                    arguments: {
                        id: 'document.set_opening_page',
                        input: { page: 2 },
                    },
                },
            },
            options,
        );
        expect(setResponse?.result).not.toHaveProperty('isError', true);
        expect(options.runCommand).toHaveBeenCalledWith(
            expect.objectContaining({
                name: 'run_action',
                arguments: expect.objectContaining({
                    id: 'document.set_opening_page',
                    input: { page: 2 },
                }),
            }),
            undefined,
        );

        for (const promptName of ['evb_number_pages_from_printed_pages', 'evb_rebuild_verified_bookmarks']) {
            const promptResponse = await processMcpRequest(
                {
                    jsonrpc: '2.0',
                    id: `prompt-${promptName}`,
                    method: 'prompts/get',
                    params: { name: promptName },
                },
                options,
            );
            const text = (promptResponse?.result as { messages: Array<{ content: { text: string } }> }).messages[0]?.content.text ?? '';
            expect(text).toContain('document.read_opening_page');
            expect(text).toContain('document.set_opening_page');
        }
    });

    it('rejects page resource reads when page text is unavailable while allowing genuinely blank pages', async () => {
        const options = createOptions();
        options.readDocumentPages.mockResolvedValueOnce({
            tabId: 'tab-1',
            pageCount: 25,
            pages: [
                {
                    page: 1,
                    hasText: false,
                    textUnavailable: true,
                    textLength: 0,
                    truncated: false,
                    text: '',
                },
            ],
        });

        const unavailable = await request(options, 'resources/read', {
            uri: 'evb://document/tab-1/page/1',
        });
        expect(unavailable).toMatchObject({
            error: {
                code: -32603,
                message: 'Page 1 text could not be read.',
            },
        });

        options.readDocumentPages.mockResolvedValueOnce({
            tabId: 'tab-1',
            pageCount: 25,
            pages: [
                {
                    page: 2,
                    hasText: false,
                    textLength: 0,
                    truncated: false,
                    text: '',
                },
            ],
        });

        const blank = await request(options, 'resources/read', {
            uri: 'evb://document/tab-1/page/2',
        });
        expect(blank?.result).toMatchObject({
            contents: [
                {
                    uri: 'evb://document/tab-1/page/2',
                    mimeType: 'text/plain',
                    text: '',
                },
            ],
        });
    });
});
