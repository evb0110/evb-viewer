import { lstat, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { app } from 'electron';
import { isErrnoException } from '@contracts/runtimeGuards';

export const LEGACY_ASSISTANT_CHAT_STORAGE_DIR = 'assistant-chat';

/**
 * Removes the legacy persisted `assistant-chat` directory from `userData`.
 * Assistant conversations are now tab-owned and ephemeral, so stale saved
 * transcripts and archives on disk are deleted outright on startup.
 */
export async function cleanupLegacyAssistantChatStorage(userDataPath?: string): Promise<{ removed: boolean }> {
    const legacyDir = join(userDataPath ?? app.getPath('userData'), LEGACY_ASSISTANT_CHAT_STORAGE_DIR);
    let entryStat;
    try {
        entryStat = await lstat(legacyDir);
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return { removed: false };
        }
        throw error;
    }
    if (!entryStat.isDirectory() || entryStat.isSymbolicLink()) {
        return { removed: false };
    }
    await rm(legacyDir, {
        recursive: true,
        force: true,
    });
    return { removed: true };
}
