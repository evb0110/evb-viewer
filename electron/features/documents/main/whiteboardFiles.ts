import { randomUUID } from 'node:crypto';
import { mkdir, rename, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { app, type WebContents } from 'electron';
import { buildBlankPdf } from '@pdf-core/blankPdf';
import { WHITEBOARD_DIRECTORY_NAME, whiteboardBaseName } from '@pdf-core/whiteboard';
import { allowOpenPath } from '@electron/file-access/openPathCapabilities';

const MAX_NAME_ATTEMPTS = 100;

function isExistingFileError(error: unknown) {
    return error instanceof Error && 'code' in error && error.code === 'EEXIST';
}

/**
 * Writes a one-page blank PDF under the app's data folder and lets `owner`
 * open it. The file is the whiteboard's own copy, kept until the user deletes
 * it; Save As exports it anywhere else.
 */
export async function createWhiteboardFile(owner: WebContents, now = new Date()) {
    const directory = join(app.getPath('userData'), WHITEBOARD_DIRECTORY_NAME);
    await mkdir(directory, { recursive: true });
    const baseName = whiteboardBaseName(now);
    const bytes = buildBlankPdf(1);
    for (let attempt = 1; attempt <= MAX_NAME_ATTEMPTS; attempt++) {
        const path = join(directory, attempt === 1 ? `${baseName}.pdf` : `${baseName} (${attempt}).pdf`);
        try {
            await writeFile(path, bytes, { flag: 'wx' });
        } catch (error) {
            if (isExistingFileError(error)) {
                continue;
            }
            throw error;
        }
        const granted = allowOpenPath(path, owner);
        if (granted === null) {
            throw new Error('The new whiteboard could not be opened');
        }
        return granted;
    }
    throw new Error('No free whiteboard file name');
}

/**
 * The blank page Add Page inserts into a whiteboard. One file serves every
 * insert; each call replaces it by rename, so an insert that is reading it
 * keeps whole bytes.
 */
export async function createWhiteboardPageFile(owner: WebContents) {
    const directory = app.getPath('userData');
    const path = join(directory, 'whiteboard-page.pdf');
    const staged = join(directory, `.whiteboard-page-${randomUUID()}.tmp`);
    try {
        await writeFile(staged, buildBlankPdf(1));
        await rename(staged, path);
    } finally {
        await rm(staged, { force: true });
    }
    const granted = allowOpenPath(path, owner);
    if (granted === null) {
        throw new Error('The whiteboard page could not be opened');
    }
    return granted;
}
