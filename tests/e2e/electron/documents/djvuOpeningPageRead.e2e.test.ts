import { copyFileSync, mkdtempSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { describe, expect, it, onTestFinished } from 'vitest';
import { electronFileLogDir } from '@scripts/electron-run/electronRunSessionPaths';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { openDjvuInApp, waitForDjvuLoaded } from '@tests/e2e/electron/helpers/viewerCore';
import { waitForViewportQuiet } from '@tests/e2e/electron/helpers/viewportPageObservation';

function readOpeningPageRejections(sessionName: string) {
    return readFileSync(resolve(electronFileLogDir(sessionName), 'app.ndjson'), 'utf8')
        .split(/\r?\n/u)
        .filter(Boolean)
        .map((line) => JSON.parse(line) as { msg?: string; data?: { channel?: string } })
        .filter((entry) => entry.msg === 'IPC handler rejected' && entry.data?.channel === 'pdf:openingPage:read');
}

describe('Electron E2E - DjVu opening page', () => {
    const sessions = createElectronE2ESessionFixture({ sessionName: () => `e2e-djvu-opening-page-${Date.now()}` });

    it('opens a DjVu without asking the PDF opening-page reader for it', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-e2e-djvu-opening-page-'));
        onTestFinished(() =>
            rm(directory, {
                recursive: true,
                force: true,
            }),
        );
        const djvuPath = join(directory, 'two-pages.djvu');
        copyFileSync(resolve('tests/fixtures/djvu/sources/mixed-dpi.djvu'), djvuPath);
        const session = sessions.getSession();
        await openDjvuInApp(session.page, djvuPath);
        await waitForDjvuLoaded(session.page);
        await waitForViewportQuiet(session.page);
        expect(readOpeningPageRejections(session.name)).toEqual([]);
    });
});
