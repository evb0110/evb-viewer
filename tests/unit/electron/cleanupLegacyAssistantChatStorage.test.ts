import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { cleanupLegacyAssistantChatStorage, LEGACY_ASSISTANT_CHAT_STORAGE_DIR } from '@electron/utils/cleanupLegacyAssistantChatStorage';

describe('cleanupLegacyAssistantChatStorage', () => {
    it('deletes a populated legacy assistant-chat directory including sessions, archives, and blobs', async () => {
        const userDataDir = await mkdtemp(join(tmpdir(), 'evb-legacy-assistant-chat-'));
        try {
            const legacyDir = join(userDataDir, LEGACY_ASSISTANT_CHAT_STORAGE_DIR);
            await mkdir(join(legacyDir, 'sessions'), { recursive: true });
            await mkdir(join(legacyDir, 'archive'), { recursive: true });
            await mkdir(join(legacyDir, 'blobs'), { recursive: true });
            await writeFile(join(legacyDir, 'index.json'), '{"schemaVersion":1,"sessions":[]}\n', 'utf8');
            await writeFile(join(legacyDir, 'sessions', 'v2-stale.jsonl'), '{"type":"session-snapshot"}\n', 'utf8');
            await writeFile(join(legacyDir, 'archive', 'v2-stale.evicted.1.abcd.jsonl'), '{"type":"session-snapshot"}\n', 'utf8');
            await writeFile(join(legacyDir, 'blobs', 'deadbeef.json'), '{"type":"session-snapshot"}\n', 'utf8');

            const first = await cleanupLegacyAssistantChatStorage(userDataDir);
            expect(first).toEqual({ removed: true });
            expect(existsSync(legacyDir)).toBe(false);

            const second = await cleanupLegacyAssistantChatStorage(userDataDir);
            expect(second).toEqual({ removed: false });
        } finally {
            await rm(userDataDir, { recursive: true, force: true });
        }
    });

    it('leaves symlinks untouched instead of following them', async () => {
        const rootDir = await mkdtemp(join(tmpdir(), 'evb-legacy-assistant-symlink-'));
        try {
            const userDataDir = join(rootDir, 'userData');
            const externalTarget = join(rootDir, 'external-dir');
            await mkdir(userDataDir, { recursive: true });
            await mkdir(externalTarget, { recursive: true });
            await writeFile(join(externalTarget, 'keep.txt'), 'keep', 'utf8');
            const legacyLink = join(userDataDir, LEGACY_ASSISTANT_CHAT_STORAGE_DIR);
            await symlink(externalTarget, legacyLink, process.platform === 'win32' ? 'junction' : 'dir');

            const result = await cleanupLegacyAssistantChatStorage(userDataDir);
            expect(result).toEqual({ removed: false });
            expect(existsSync(join(externalTarget, 'keep.txt'))).toBe(true);
        } finally {
            await rm(rootDir, { recursive: true, force: true });
        }
    });
});
