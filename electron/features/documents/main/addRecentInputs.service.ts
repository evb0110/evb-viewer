import type { WebContents } from 'electron';
import { uniq } from 'es-toolkit/array';
import { addRecentFile } from '@electron/recentFiles';
import { updateRecentFilesMenu } from '@electron/menu';
import { allowOpenPaths } from '@electron/file-access/openPathCapabilities';

export async function addRecentInputs(paths: string[], owner: WebContents) {
    const uniquePaths = uniq(paths);
    allowOpenPaths(uniquePaths, owner);
    const senderWebContentsId = owner.id;
    for (const path of uniquePaths) {
        await addRecentFile(path, senderWebContentsId);
    }
    updateRecentFilesMenu();
}
