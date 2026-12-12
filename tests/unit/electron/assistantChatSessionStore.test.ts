import { mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { basename, join } from 'path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { IAgentAssistantChatScope } from '@contracts/agent';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireIsoTimestamp } from '@contracts/timestamps';
import { requireTabId } from '@contracts/windowTabs';
import {
    AssistantChatPersistence,
    AssistantChatPersistenceError,
    type IPersistedAssistantChatSession,
} from '@electron/features/agent/assistantChatPersistence';
import * as chatFiles from 'fs/promises';
import { AssistantChatSnapshotStorage } from '@electron/features/agent/assistantChatSnapshotStorage';

vi.mock('fs/promises', { spy: true });

const tempRoots: string[] = [];
const persistences: AssistantChatPersistence[] = [];

/** Persistence debounces its writes; each one is flushed before its root is removed. */
class FlushedAssistantChatPersistence extends AssistantChatPersistence {
    constructor(...args: ConstructorParameters<typeof AssistantChatPersistence>) {
        super(...args);
        persistences.push(this);
    }
}

const scope = {
    kind: 'document',
    key: 'document:/tmp/a.pdf',
    title: 'a.pdf',
    tabId: requireTabId('tab-a'),
    documentRef: requireDocumentRef('/tmp/a.pdf'),
} satisfies IAgentAssistantChatScope;

const selection = {
    provider: 'codex',
    model: 'gpt-5',
    effort: 'medium',
    speedMode: 'standard',
} as const;

function createTempRoot() {
    const root = mkdtempSync(join(tmpdir(), 'evb-assistant-chat-'));
    tempRoots.push(root);
    return root;
}

function createPersistence(rootDir = createTempRoot(), options: Partial<ConstructorParameters<typeof AssistantChatPersistence>[0]> = {}) {
    return new FlushedAssistantChatPersistence({
        rootDir,
        maxSessionBytes: 64 * 1024,
        maxSessions: 16,
        ...options,
    });
}

function mutateLastPersistedSnapshot(transcriptPath: string, mutate: (session: Record<string, unknown>) => void) {
    const records = readFileSync(transcriptPath, 'utf8')
        .split(/\r?\n/u)
        .filter(Boolean)
        .map((line) => JSON.parse(line) as Record<string, unknown>);
    const snapshot = [...records].reverse().find((record) => record.type === 'session-snapshot');
    if (!snapshot || typeof snapshot.session !== 'object' || snapshot.session === null) {
        throw new Error('Expected persisted session snapshot');
    }
    mutate(snapshot.session as Record<string, unknown>);
    writeFileSync(transcriptPath, `${records.map((record) => JSON.stringify(record)).join('\n')}\n`);
}

function persistedRecordCount(transcriptPath: string) {
    return readFileSync(transcriptPath, 'utf8').split(/\r?\n/u).filter(Boolean).length;
}

function directoryFileBytes(directory: string) {
    return readdirSync(directory, { withFileTypes: true })
        .filter((entry) => entry.isFile())
        .reduce((total, entry) => total + statSync(join(directory, entry.name)).size, 0);
}

afterEach(async () => {
    try {
        await Promise.all(persistences.splice(0).map((persistence) => persistence.flush()));
    } finally {
        for (const root of tempRoots.splice(0)) {
            rmSync(root, {
                recursive: true,
                force: true,
                maxRetries: 5,
                retryDelay: 20,
            });
        }
    }
});

describe('pre-file-key chat upgrade compatibility', () => {
    const currentScope = {
        ...scope,
        key: `document:electron:${scope.documentRef}`,
        documentBackend: 'electron' as const,
        documentSessionKey: 'reopened',
    };
    const currentKey = `codex:${currentScope.key}`;

    function seed(
        persistence: AssistantChatPersistence,
        key: string,
        text: string | null,
        time: number,
        options: {
            base64?: boolean;
            threadOnly?: boolean;
            session?: Partial<IPersistedAssistantChatSession>;
        } = {},
    ) {
        const session: IPersistedAssistantChatSession = {
            ...selection,
            scope: {
                ...scope,
                key: key.slice('codex:'.length),
                documentBackend: 'electron',
                documentSessionKey: 'old-opening',
            },
            providerThreadId: text === null && !options.threadOnly ? null : `thread-${text ?? 'empty'}`,
            turnOwner: {
                phase: 'idle',
                generation: 0,
                turnId: null,
                localTurnId: null,
            },
            messages:
                text === null
                    ? []
                    : [
                          {
                              id: text.slice(0, 40),
                              role: 'user',
                              text,
                              createdAt: requireIsoTimestamp('2026-01-01T00:00:00.000Z'),
                          },
                      ],
            lastAccessedAtMs: time,
            ...options.session,
        };
        const bytes = `${JSON.stringify({
            schemaVersion: 1,
            type: 'session-snapshot',
            key,
            writtenAt: '2026-01-01T00:00:00.000Z',
            session,
        })}\n`;
        const path = options.base64
            ? join(persistence.sessionsDir, `${Buffer.from(key).toString('base64url')}.jsonl`)
            : persistence.sessionPath(key);
        writeFileSync(path, bytes);
        return {
            key,
            path,
            bytes,
            session,
        };
    }

    function preserved(persistence: AssistantChatPersistence, bytes: string) {
        return readdirSync(persistence.archiveDir).some((name) => readFileSync(join(persistence.archiveDir, name), 'utf8') === bytes);
    }

    it.each([
        {
            mode: 'startup',
            restart: false,
        },
        {
            mode: 'startup',
            restart: true,
        },
        {
            mode: 'direct',
            restart: false,
        },
        {
            mode: 'direct',
            restart: true,
        },
    ] as const)('preserves own $mode failure and repairs the index with restart=$restart', async ({ mode, restart }) => {
        const persistence = createPersistence();
        const original = seed(persistence, 'codex:document-session:a', 'durable winner', 20);
        mkdirSync(persistence.indexPath);
        const first = mode === 'startup' ? persistence.recoverSessions() : persistence.recoverSession(currentKey);
        await expect(first).rejects.toMatchObject({
            name: 'AssistantChatPersistenceError',
            code: 'write-failed',
            sessionKey: mode === 'startup' ? 'scope-migration' : currentKey,
            retryable: true,
        });
        expect(readFileSync(persistence.sessionPath(currentKey), 'utf8')).toContain('durable winner');
        expect(preserved(persistence, original.bytes)).toBe(true);
        rmSync(persistence.indexPath, { recursive: true });

        const retry = restart ? createPersistence(persistence.rootDir) : persistence;
        const recovered =
            mode === 'startup'
                ? (await retry.recoverSessions()).find((entry) => entry.key === currentKey)
                : await retry.recoverSession(currentKey);
        expect(recovered?.session.messages).toEqual(original.session.messages);
        expect(recovered?.session.providerThreadId).toBe(original.session.providerThreadId);
        expect(JSON.parse(readFileSync(retry.indexPath, 'utf8'))).toMatchObject({
            schemaVersion: 1,
            sessions: [
                {
                    key: currentKey,
                    file: basename(retry.sessionPath(currentKey)),
                },
            ],
        });
        expect(preserved(retry, original.bytes)).toBe(true);
    });

    it('direct recovery rejects a failed pending write and explicit flush retries it', async () => {
        const persistence = createPersistence();
        const original = seed(persistence, currentKey, 'older durable bytes', 10);
        const latest = {
            ...original.session,
            messages: [
                {
                    ...original.session.messages[0]!,
                    text: 'latest pending bytes',
                },
            ],
            lastAccessedAtMs: 20,
        };
        const append = vi.spyOn(chatFiles, 'appendFile').mockRejectedValueOnce(new Error('snapshot append refused'));
        try {
            persistence.recordSessionSnapshot(currentKey, latest);
            await expect(persistence.recoverSession(currentKey)).rejects.toBeInstanceOf(AssistantChatPersistenceError);
            expect(readFileSync(original.path, 'utf8')).toBe(original.bytes);
        } finally {
            append.mockRestore();
        }
        await persistence.flush();
        expect((await persistence.recoverSession(currentKey))?.session.messages).toEqual(latest.messages);
        expect((await createPersistence(persistence.rootDir).recoverSession(currentKey))?.session.messages).toEqual(latest.messages);
    });

    it.each(['codex', 'claude'] as const)(
        'adopts %s schema-1 history using the current UI key and preserves its original bytes',
        async (provider) => {
            const rootDir = createTempRoot();
            const persistence = createPersistence(rootDir, { maxArchives: 0 });
            const legacyScope = {
                ...scope,
                key: 'document-session:old-opening',
                documentSessionKey: 'old-opening',
                documentBackend: 'electron' as const,
            };
            const currentScope = {
                ...scope,
                key: `document:electron:${scope.documentRef}`,
                documentSessionKey: 'reopened',
                documentBackend: 'electron' as const,
            };
            const key = `${provider}:${legacyScope.key}`;
            const session: IPersistedAssistantChatSession = {
                provider,
                scope: legacyScope,
                model: selection.model,
                effort: selection.effort,
                speedMode: selection.speedMode,
                providerThreadId: 'pre-upgrade-thread',
                turnOwner: {
                    phase: 'idle',
                    generation: 0,
                    turnId: null,
                    localTurnId: null,
                },
                messages: [
                    {
                        id: 'old-message',
                        role: 'user',
                        text: 'Saved before the key change',
                        createdAt: requireIsoTimestamp('2026-01-01T00:00:00.000Z'),
                    },
                ],
                lastAccessedAtMs: 10,
            };
            // Literal historical schema-1 writer shape, including old live-only fields.
            const bytes = `${JSON.stringify({
                schemaVersion: 1,
                type: 'session-snapshot',
                key,
                writtenAt: '2026-01-01T00:00:00.000Z',
                session: {
                    ...session,
                    lastSenderWindowId: 99,
                    scopeBinding: null,
                },
            })}\n`;
            writeFileSync(persistence.sessionPath(key), bytes);
            const canonicalKey = `${provider}:${currentScope.key}`;
            const loaded = (await persistence.recoverSession(canonicalKey))!.session;
            expect(loaded.messages).toEqual(session.messages);
            expect(loaded.providerThreadId).toBe('pre-upgrade-thread');
            expect(loaded.lastSenderWindowId).toBeNull();
            expect(loaded.scopeBinding).toBeNull();
            expect(loaded.scope.key).toBe(currentScope.key);
            await persistence.flush();
            expect(
                readdirSync(persistence.archiveDir).some((name) => readFileSync(join(persistence.archiveDir, name), 'utf8') === bytes),
            ).toBe(true);
            const restarted = createPersistence(rootDir, { maxArchives: 0 });
            const afterRestart = (await restarted.recoverSession(canonicalKey))!.session;
            expect(afterRestart.messages).toEqual(session.messages);
            expect(afterRestart.providerThreadId).toBe('pre-upgrade-thread');
            expect(afterRestart.scopeBinding).toBeNull();
        },
    );

    it.each([false, true])(
        'selects the same old conversation with reversed directory insertion %s and retains every log',
        async (reverse) => {
            const persistence = createPersistence(createTempRoot(), { maxArchives: 0 });
            const placeholder = seed(persistence, currentKey, null, 99, { base64: true });
            const aliases = [
                ['codex:document-session:a', 'winner', 20],
                ['codex:document-session:b', 'other conversation', 20],
                ['codex:document-session:empty', null, 100],
            ] as const;
            const old = (reverse ? [...aliases].reverse() : aliases).map(([key, text, time], index) =>
                seed(persistence, key, text, time, { base64: index === 1 }),
            );
            const loaded = (await persistence.recoverSession(currentKey))!.session;
            expect(loaded.messages.map((message) => message.text)).toEqual(['winner']);
            expect(loaded.providerThreadId).toBe('thread-winner');
            await persistence.flush();
            for (const original of [placeholder, ...old]) {
                expect(preserved(persistence, original.bytes)).toBe(true);
            }
            expect(readdirSync(persistence.sessionsDir)).toEqual([basename(persistence.sessionPath(currentKey))]);
            const restarted = createPersistence(persistence.rootDir, { maxArchives: 0 });
            expect((await restarted.recoverSession(currentKey))?.session.messages).toEqual(loaded.messages);
            expect((await restarted.recoverSession(currentKey))?.session.providerThreadId).toBe('thread-winner');
        },
    );

    it.each([false, true])(
        'preserves an authoritative canonical conversation including a thread without messages %s',
        async (threadOnly) => {
            const persistence = createPersistence();
            const canonical = seed(persistence, currentKey, threadOnly ? null : 'canonical', 1, { threadOnly });
            const legacy = seed(persistence, 'codex:document-session:a', 'newer legacy', 20);
            const recovered = await persistence.recoverSession(currentKey);
            expect(recovered?.session.messages).toEqual(canonical.session.messages);
            expect(recovered?.session.providerThreadId).toBe(canonical.session.providerThreadId);
            expect(preserved(persistence, legacy.bytes)).toBe(true);
            const restarted = createPersistence(persistence.rootDir);
            expect((await restarted.recoverSession(currentKey))?.session.messages).toEqual(canonical.session.messages);
        },
    );

    it.each(['live', 'archive', 'corrupt'] as const)(
        'does not revive history behind a canonical %s reset/corruption barrier',
        async (barrier) => {
            const persistence = createPersistence();
            const canonical = seed(persistence, currentKey, null, 99);
            if (barrier === 'live') {
                writeFileSync(canonical.path, '');
            }
            if (barrier === 'corrupt') {
                writeFileSync(canonical.path, 'not a chat record\n');
            }
            if (barrier === 'archive') {
                renameSync(canonical.path, join(persistence.archiveDir, `${basename(canonical.path, '.jsonl')}.reset.1.abcd.jsonl`));
            }
            const legacy = seed(persistence, 'codex:document-session:a', 'before reset', 20);
            const recovered = await persistence.recoverSession(currentKey);
            expect(recovered?.session.messages ?? []).toEqual([]);
            expect(recovered?.session.providerThreadId ?? null).toBeNull();
            expect(preserved(persistence, legacy.bytes)).toBe(true);
            const restarted = createPersistence(persistence.rootDir);
            expect((await restarted.recoverSession(currentKey))?.session.messages ?? []).toEqual([]);
        },
    );

    it('keeps the old live bytes when canonical publication fails and permits recovery on the same owner', async () => {
        const persistence = createPersistence();
        const original = seed(persistence, 'codex:document-session:a', 'publish safely', 20);
        const write = vi
            .spyOn(AssistantChatSnapshotStorage.prototype, 'writeBoundedSnapshot')
            .mockRejectedValueOnce(new Error('publication refused'));
        try {
            await expect(persistence.recoverSession(currentKey)).rejects.toBeInstanceOf(AssistantChatPersistenceError);
            expect(readFileSync(original.path, 'utf8')).toBe(original.bytes);
        } finally {
            write.mockRestore();
        }
        expect((await persistence.recoverSession(currentKey))?.session.messages).toEqual(original.session.messages);
        expect(preserved(persistence, original.bytes)).toBe(true);
    });

    it.each(['custom', 'missing-ref', 'provider-mismatch', 'backend-conflict'] as const)(
        'leaves %s records untouched while adopting an eligible sibling',
        async (kind) => {
            const persistence = createPersistence();
            const key = kind === 'custom' ? 'custom:document-session:a' : 'codex:document-session:a';
            const invalidScope = {
                ...scope,
                key: key.slice('codex:'.length),
                ...(kind === 'missing-ref' ? { documentRef: undefined } : {}),
                ...(kind === 'backend-conflict' ? { documentBackend: 'browser' as const } : {}),
            };
            const invalid = seed(persistence, key, 'leave me alone', 30, {
                session: {
                    scope: invalidScope,
                    ...(kind === 'provider-mismatch' ? { provider: 'claude' as const } : {}),
                },
            });
            const eligible = seed(persistence, 'codex:document-session:valid', 'adopt me', 20);
            expect((await persistence.recoverSession(currentKey))?.session.messages).toEqual(eligible.session.messages);
            expect(readFileSync(invalid.path, 'utf8')).toBe(invalid.bytes);
            expect((await persistence.recoverSession(key))?.session.messages).toEqual(invalid.session.messages);
        },
    );
});

describe('AssistantChatPersistence snapshots', () => {
    const key = `codex:${scope.key}`;
    function session(overrides: Partial<IPersistedAssistantChatSession> = {}): IPersistedAssistantChatSession {
        return {
            ...selection,
            scope,
            providerThreadId: 'thread-original',
            turnOwner: {
                phase: 'idle',
                generation: 0,
                turnId: null,
                localTurnId: null,
            },
            messages: [
                {
                    id: 'user-1',
                    role: 'user',
                    text: 'question',
                    createdAt: requireIsoTimestamp('2026-10-10T00:00:00.000Z'),
                },
            ],
            lastAccessedAtMs: 10,
            ...overrides,
        };
    }
    it('round-trips instance ids and ordered reasoning/tool timeline items', async () => {
        const persistence = createPersistence();
        const original = session({
            instanceId: 'codex_proxy',
            messages: [
                {
                    id: 'reason',
                    role: 'reasoning',
                    text: 'Inspect pages',
                    turnId: 'turn-1',
                    status: 'completed',
                    createdAt: requireIsoTimestamp('2026-10-10T00:00:00.000Z'),
                },
                {
                    id: 'tool',
                    role: 'tool',
                    text: '',
                    turnId: 'turn-1',
                    status: 'completed',
                    toolName: 'evb_read_resource',
                    toolDetail: 'page 1: text',
                    createdAt: requireIsoTimestamp('2026-10-10T00:00:01.000Z'),
                    completedAt: requireIsoTimestamp('2026-10-10T00:00:02.000Z'),
                },
            ],
        });
        const instanceKey = `codex_proxy:${scope.key}`;
        persistence.recordSessionSnapshot(instanceKey, original);
        await persistence.flush();
        expect(await createPersistence(persistence.rootDir).recoverSession(instanceKey)).toMatchObject({
            key: instanceKey,
            session: original,
        });
    });
    it.each(['assistant', 'reasoning', 'tool'] as const)(
        'recovers a streaming %s item as interrupted even with an idle stored turn',
        async (role) => {
            const persistence = createPersistence();
            persistence.recordSessionSnapshot(
                key,
                session({
                    messages: [
                        {
                            id: 'partial',
                            role,
                            text: 'partial',
                            status: 'streaming',
                            turnId: 'turn-1',
                            createdAt: requireIsoTimestamp('2026-10-10T00:00:00.000Z'),
                        },
                    ],
                }),
            );
            await persistence.flush();
            expect((await persistence.recoverSession(key))?.session.messages).toEqual([
                expect.objectContaining({
                    id: 'partial',
                    status: 'interrupted',
                    text: 'partial',
                }),
            ]);
        },
    );
    it('quarantines corrupt complete records instead of partially recovering history', async () => {
        const persistence = createPersistence();
        persistence.recordSessionSnapshot(key, session());
        await persistence.flush();
        writeFileSync(persistence.sessionPath(key), 'not json\n', { flag: 'a' });
        expect(await persistence.recoverSession(key)).toBeNull();
        expect(readdirSync(persistence.sessionsDir)).toEqual([]);
        const files = readdirSync(persistence.archiveDir);
        expect(files).toHaveLength(1);
        expect(files[0]).toContain('.corrupt.');
        expect(readFileSync(join(persistence.archiveDir, files[0]!), 'utf8')).toContain('not json');
    });

    it('flushes the newest queued snapshot without waiting for debounce', async () => {
        const persistence = createPersistence();
        persistence.recordSessionSnapshot(key, session());
        const newest = session({ model: 'gpt-5.4' });
        persistence.recordSessionSnapshot(key, newest);
        await persistence.flush();
        expect(persistedRecordCount(persistence.sessionPath(key))).toBe(1);
        expect((await persistence.recoverSession(key))?.session.model).toBe('gpt-5.4');
    });

    it('quarantines malformed nested message metadata', async () => {
        const persistence = createPersistence();
        persistence.recordSessionSnapshot(key, session());
        await persistence.flush();
        mutateLastPersistedSnapshot(persistence.sessionPath(key), (snapshot) => {
            snapshot.messages = [
                {
                    id: 'bad',
                    role: 'tool',
                    text: '',
                    status: 'invalid',
                    createdAt: '2026-10-10T00:00:00.000Z',
                },
            ];
        });
        expect(await persistence.recoverSessions()).toEqual([]);
        expect(readdirSync(persistence.archiveDir)[0]).toContain('.corrupt.');
    });
    it('archives reset bytes and prevents their resurrection after restart', async () => {
        const persistence = createPersistence();
        persistence.recordSessionSnapshot(key, session());
        await persistence.flush();
        const bytes = readFileSync(persistence.sessionPath(key), 'utf8');
        persistence.archiveSession(key, 'reset');
        await persistence.flush();
        expect(await createPersistence(persistence.rootDir).recoverSession(key)).toBeNull();
        const archive = readdirSync(persistence.archiveDir).find((name) => name.includes('.reset.'))!;
        expect(readFileSync(join(persistence.archiveDir, archive), 'utf8')).toBe(bytes);
    });

    it('prunes least recently accessed sessions while keeping their recoverable eviction bytes', async () => {
        const persistence = createPersistence(undefined, { maxSessions: 2 });
        for (let index = 0; index < 3; index += 1) {
            persistence.recordSessionSnapshot(`codex:document:${index}`, session({ lastAccessedAtMs: index }));
            await persistence.flush();
        }
        expect((await persistence.recoverSessions()).map((entry) => entry.key).sort()).toEqual(['codex:document:1', 'codex:document:2']);
        expect((await persistence.recoverSession('codex:document:0'))?.session.messages[0]?.text).toBe('question');
    });
    it('bounds transcript bytes with a blob while preserving the complete saved text', async () => {
        const persistence = createPersistence(undefined, { maxSessionBytes: 1_024 });
        const original = session();
        original.messages[0]!.text = 'Large saved transcript. '.repeat(1_000);
        persistence.recordSessionSnapshot(key, original);
        await persistence.flush();
        expect(statSync(persistence.sessionPath(key)).size).toBeLessThanOrEqual(1_024);
        expect(readFileSync(persistence.sessionPath(key), 'utf8')).toContain('session-snapshot-ref');
        expect((await createPersistence(persistence.rootDir).recoverSession(key))?.session.messages).toEqual(original.messages);
    });

    it('prunes obsolete blob generations and retains blobs still referenced by an archive', async () => {
        const persistence = createPersistence(undefined, { maxSessionBytes: 1_024 });
        const original = session();
        original.messages[0]!.text = 'first'.repeat(2_000);
        persistence.recordSessionSnapshot(key, original);
        await persistence.flush();
        persistence.archiveSession(key, 'evicted');
        await persistence.flush();
        const archived = readdirSync(persistence.blobsDir);
        for (let index = 0; index < 4; index += 1) {
            persistence.recordSessionSnapshot(
                key,
                session({
                    messages: [
                        {
                            ...original.messages[0]!,
                            text: String(index).repeat(10_000),
                        },
                    ],
                }),
            );
            await persistence.flush();
        }
        const blobs = readdirSync(persistence.blobsDir);
        expect(blobs).toEqual(expect.arrayContaining(archived));
        expect(blobs.length).toBeLessThanOrEqual(3);
        expect(directoryFileBytes(persistence.blobsDir)).toBeGreaterThan(0);
    });
    it('keeps hashed filenames bounded for deep document paths', async () => {
        const persistence = createPersistence();
        const longKey = `codex:document:/tmp/${'deep/'.repeat(200)}a.pdf`;
        persistence.recordSessionSnapshot(longKey, session());
        await persistence.flush();
        expect(basename(persistence.sessionPath(longKey))).toMatch(/^v2-[a-f0-9]{64}\.jsonl$/u);
        expect((await persistence.recoverSession(longKey))?.session.messages[0]?.text).toBe('question');
    });
    it('recovers the previous blob generation when the newest reference is corrupt', async () => {
        const persistence = createPersistence(undefined, { maxSessionBytes: 1_024 });
        const original = session();
        original.messages[0]!.text = 'prior generation '.repeat(1_000);
        persistence.recordSessionSnapshot(key, original);
        await persistence.flush();
        const previous = JSON.parse(readFileSync(persistence.sessionPath(key), 'utf8')) as Record<string, unknown>;
        const corrupt = {
            ...previous,
            blobFile: `${'f'.repeat(64)}.json`,
        };
        writeFileSync(join(persistence.blobsDir, String(corrupt.blobFile)), 'corrupt');
        writeFileSync(persistence.sessionPath(key), `${JSON.stringify(previous)}\n${JSON.stringify(corrupt)}\n`);
        expect((await createPersistence(persistence.rootDir).recoverSession(key))?.session.messages).toEqual(original.messages);
    });
    it('rejects a failed flush and retains its snapshot for an explicit retry', async () => {
        const persistence = createPersistence();
        persistence.recordSessionSnapshot(key, session());
        const path = persistence.sessionPath(key);
        mkdirSync(path);
        await expect(persistence.flush()).rejects.toMatchObject({
            code: 'write-failed',
            retryable: true,
            pendingKeys: [key],
        });
        rmSync(path, { recursive: true });
        await persistence.flush();
        expect((await persistence.recoverSession(key))?.session.messages[0]?.text).toBe('question');
    });
    it('recovers legacy eviction archives but preserves an unreadable live transcript', async () => {
        const persistence = createPersistence();
        persistence.recordSessionSnapshot(key, session());
        await persistence.flush();
        const path = persistence.sessionPath(key);
        const archive = join(persistence.archiveDir, `${Buffer.from(key).toString('base64url')}.evicted.1.abcd.jsonl`);
        renameSync(path, archive);
        expect((await persistence.recoverSession(key))?.session.providerThreadId).toBe('thread-original');
        mkdirSync(path);
        await expect(persistence.recoverSession(key)).rejects.toBeInstanceOf(AssistantChatPersistenceError);
        expect(statSync(path).isDirectory()).toBe(true);
        expect(readFileSync(archive, 'utf8')).toContain('question');
    });
    it('repairs a torn final record and permits later snapshots to recover', async () => {
        const persistence = createPersistence();
        persistence.recordSessionSnapshot(key, session());
        await persistence.flush();
        writeFileSync(persistence.sessionPath(key), '{"type":"session-snap', { flag: 'a' });
        expect((await persistence.recoverSession(key))?.session.messages[0]?.text).toBe('question');
        persistence.recordSessionSnapshot(key, session({ model: 'after-repair' }));
        await persistence.flush();
        expect((await createPersistence(persistence.rootDir).recoverSession(key))?.session.model).toBe('after-repair');
    });
});
