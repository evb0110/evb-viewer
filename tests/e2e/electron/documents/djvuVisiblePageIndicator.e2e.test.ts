import { copyFileSync, mkdtempSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { describe, expect, it, onTestFinished } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { openDjvuInApp, waitForDjvuLoaded } from '@tests/e2e/electron/helpers/viewerCore';
import { readToolbarPageIndicator } from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import { readWorkspaceStateValues } from '@tests/e2e/electron/helpers/workspaceExpose';
import { waitForViewportQuiet } from '@tests/e2e/electron/helpers/viewportPageObservation';

describe('Electron E2E - DjVu visible page indicator', () => {
    const sessions = createElectronE2ESessionFixture({ sessionName: () => `e2e-djvu-visible-indicator-${Date.now()}` });

    it('renders the requested two-page DjVu with trailing no-break space beside its one-page sibling', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-e2e-djvu-identity-'));
        onTestFinished(() =>
            rm(directory, {
                recursive: true,
                force: true,
            }),
        );
        const sibling = join(directory, 'edge.djvu');
        const requested = `${sibling}\u00a0`;
        copyFileSync(resolve('tests/fixtures/djvu/sources/layered.djvu'), sibling);
        copyFileSync(resolve('tests/fixtures/djvu/sources/mixed-dpi.djvu'), requested);
        const session = await sessions.restart({
            hard: true,
            extraEnv: { EVB_ALLOW_MULTI_AUTOMATION_SESSIONS: '0' },
        });
        const { page } = session;
        await openDjvuInApp(page, sibling);
        expect((await readToolbarPageIndicator(page)).totalPagesText).toBe('1');

        await openDjvuInApp(page, requested);
        await expect
            .poll(async () => (await readWorkspaceStateValues(page, ['originalPath'])).originalPath, { timeout: 30_000 })
            .toBe(requested);
        await waitForDjvuLoaded(page);
        await waitForViewportQuiet(page);
        expect((await readToolbarPageIndicator(page)).totalPagesText, 'requested 2 pages, not its 1-page sibling').toBe('2');
    });
});
