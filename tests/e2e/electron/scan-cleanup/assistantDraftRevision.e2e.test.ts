import {copyFileSync, mkdirSync, rmSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {afterAll, describe, expect, it} from 'vitest';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {clickAsUser} from '@tests/e2e/electron/helpers/userInput';
import {openDocumentSidebarTab, openPdfInApp, waitForPdfLoaded} from '@tests/e2e/electron/helpers/viewerCore';
import {readPdfCatalogWithPdfjs} from '@tests/e2e/electron/helpers/fixtures';
import type {IE2EWindow} from '@tests/e2e/electron/helpers/e2EWindow';

describe('Electron E2E - assistant draft revision', () => {
    const fixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-assistant-draft-revision-${Date.now()}`,
        timeoutMs: 60_000,
        isolateAssistantTools: true,
        extraEnv: {CODEX_CLI_PATH: resolve(`tests/fixtures/electron/codex-model-picker.${process.platform === 'win32' ? 'cmd' : 'mjs'}`)},
    });

    let fixtureDirectory = '';
    afterAll(() => {
        if (fixtureDirectory) {
            rmSync(fixtureDirectory, {
                recursive: true,
                force: true,
            });
        }
    });

    // A10-4: the assistant's own save commits a revision its turn must keep.
    it('lets an assistant turn read its document after the turn saves it', async () => {
        const session = fixture.getSession();
        const {page} = session;
        const directory = join(tmpdir(), session.name);
        fixtureDirectory = directory;
        mkdirSync(directory, {recursive: true});
        const pdfPath = join(directory, 'assistant-own-save.pdf');
        copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfPath);
        await page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
        });
        await page.reload();
        await openPdfInApp(page, pdfPath);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Pages');
        const disclosure = '.workspace-host[data-workspace-active="true"] .pdf-sidebar-pages-disclosure';
        if ((await page.$eval(disclosure, (button) => button.getAttribute('aria-expanded'))) !== 'true') {
            await clickAsUser(page, disclosure);
        }
        await clickAsUser(page, '#page-label-prefix-input');
        await page.keyboard.type('A104-');
        await clickAsUser(page, '.workspace-host[data-workspace-active="true"] .pdf-sidebar-pages-primary-button');
        if ((await page.$('.composer-input')) === null) {
            await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        }
        await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
        await clickAsUser(page, '.composer-input');
        await page.keyboard.type('A10-4 own save');
        await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await page.keyboard.press('Enter');

        const reply = '.assistant-message:not(.is-user):last-of-type';
        await page.waitForFunction((selector) => document.querySelector(selector)?.textContent?.includes('save:'), {}, reply);
        await session.command('screenshot', ['a10-4-own-save']);
        expect(await page.$eval(reply, (element) => element.textContent?.trim())).toContain('save:ok read:ok');
        expect((await readPdfCatalogWithPdfjs(pdfPath)).pageLabels?.[0]).toBe('A104-1');
    });
});
