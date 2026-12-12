import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { expect, it, vi } from 'vitest';
import { AssistantChatPersistence } from '@electron/features/agent/assistantChatPersistence';
import { CodexInstanceRuntime } from '@electron/features/agent/codexInstanceRuntime';

vi.mock('electron', () => ({
    app: { getVersion: () => 'unit-test' },
    shell: { openExternal: vi.fn() },
}));

vi.mock('@electron/features/agent/codexProcessLaunch', () => ({
    resolveCodexProcessLaunch: (path: string, args: string[]) => ({
        command: process.execPath,
        args: [path, ...args],
        shell: false,
    }),
}));

it('continues the adopted legacy conversation on its saved Codex thread after reopening', async () => {
    const root = await mkdtemp(join(tmpdir(), 'assistant-continuation-'));
    const rootDir = join(root, 'assistant-chat');
    const documentRef = '/tmp/legacy-chat.pdf';
    const scopeKey = 'document-session:old-opening';
    const oldKey = `codex:${scopeKey}`;
    const canonicalKey = `codex:document:electron:${documentRef}`;
    const threadId = 'pre-upgrade-thread';
    const createdAt = '2026-01-01T00:00:00.000Z';
    const runtime = new CodexInstanceRuntime({
        resolveContext: async () => ({
            instance: {
                id: 'codex',
                driver: 'codex',
                displayName: 'Codex',
                enabled: true,
            },
            binaryPath: resolve('tests/fixtures/electron/codex-model-picker.mjs'),
            env: {},
            launchArgs: [],
            homePath: root,
            claudeExtraArgs: {},
        }),
        cwd: async () => root,
        embeddedMcp: async () => ({
            url: 'http://127.0.0.1:1234/mcp',
            token: 'fixture-token',
        }),
    });
    try {
        const persistence = new AssistantChatPersistence({ rootDir });
        await mkdir(persistence.sessionsDir, { recursive: true });
        await writeFile(
            persistence.sessionPath(oldKey),
            `${JSON.stringify({
                schemaVersion: 1,
                type: 'session-snapshot',
                key: oldKey,
                writtenAt: createdAt,
                session: {
                    provider: 'codex',
                    scope: {
                        kind: 'document',
                        key: scopeKey,
                        title: 'legacy-chat.pdf',
                        tabId: 'old-tab',
                        documentRef,
                        documentBackend: 'electron',
                        documentSessionKey: 'old-opening',
                    },
                    model: 'gpt-5',
                    effort: 'medium',
                    speedMode: 'standard',
                    providerThreadId: threadId,
                    turnOwner: { phase: 'idle', generation: 0, turnId: null, localTurnId: null },
                    messages: [{ id: 'legacy-prompt', role: 'user', text: 'Saved before the upgrade', createdAt }],
                    lastAccessedAtMs: 20,
                },
            })}\n`,
        );
        await persistence.recoverSession(canonicalKey);
        await persistence.flush();
        const reopened = new AssistantChatPersistence({ rootDir });
        const recovered = await reopened.recoverSession(canonicalKey);
        expect(recovered?.session).toMatchObject({
            messages: [{ text: 'Saved before the upgrade' }],
            providerThreadId: threadId,
        });
        const { session } = recovered!;

        const reply = Promise.withResolvers<Record<string, unknown>>();
        const continued = await runtime.openThread(session.providerThreadId, session.model, {
            onNotification(method, params) {
                if (method === 'item/agentMessage/delta') {
                    reply.resolve(params);
                }
            },
            onExit: () => undefined,
        });
        expect(continued).toEqual({ resumed: true, threadId });
        const turnId = await runtime.startTurn({
            threadId: continued.threadId,
            text: 'Continue with the AP-B01 fenced table',
            attachments: [],
            model: session.model,
            effort: session.effort,
            serviceTier: null,
        });
        expect(await reply.promise).toMatchObject({
            threadId,
            turnId,
            delta: expect.stringContaining('| a | b |'),
        });
    } finally {
        await runtime.shutdown();
        await rm(root, { recursive: true, force: true });
    }
});
