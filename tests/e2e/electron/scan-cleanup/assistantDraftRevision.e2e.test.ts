import { copyFileSync, mkdirSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { afterAll, describe, expect, it } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { openDocumentSidebarTab, openPdfInApp, waitForPdfLoaded } from '@tests/e2e/electron/helpers/viewerCore';
import { readPdfCatalogWithPdfjs } from '@tests/e2e/electron/helpers/fixtures';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';

describe('Electron E2E - assistant draft revision', () => {
    const fixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-assistant-draft-revision-${Date.now()}`,
        timeoutMs: 60_000,
        isolateAssistantTools: true,
        extraEnv: { CODEX_CLI_PATH: resolve(`tests/fixtures/electron/codex-model-picker.${process.platform === 'win32' ? 'cmd' : 'mjs'}`) },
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
        const { page } = session;
        const directory = join(tmpdir(), session.name);
        fixtureDirectory = directory;
        mkdirSync(directory, { recursive: true });
        const pdfPath = join(directory, 'assistant-own-save.pdf');
        copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfPath);
        await page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({ assistantPanelEnabled: true });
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
        await page.waitForSelector('.composer-input:not(:disabled)', { visible: true });
        await clickAsUser(page, '.composer-input');
        await page.keyboard.type('A10-4 own save');
        await page.waitForSelector('.composer-send:not(:disabled)', { visible: true });
        await page.keyboard.press('Enter');

        const reply = '.assistant-message:not(.is-user):last-of-type';
        await page.waitForFunction((selector) => document.querySelector(selector)?.textContent?.includes('save:'), {}, reply);
        await session.command('screenshot', ['a10-4-own-save']);
        expect(await page.$eval(reply, (element) => element.textContent?.trim())).toContain('save:ok read:ok');
        expect((await readPdfCatalogWithPdfjs(pdfPath)).pageLabels?.[0]).toBe('A104-1');
    });

    it('keeps assistant panels independent per tab and completes background resource reads after switching tabs', async () => {
        const session = fixture.getSession();
        const { page } = session;
        const directory = join(tmpdir(), `${session.name}-multi-tab`);
        mkdirSync(directory, { recursive: true });
        try {
            const pdfA = join(directory, 'tab-a-doc.pdf');
            const pdfB = join(directory, 'tab-b-doc.pdf');
            copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfA);
            copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfB);
            await page.evaluate(async () => {
                await (window as IE2EWindow).electronAPI?.settings.save({ assistantPanelEnabled: true });
            });
            await page.reload();

            // Open PDF A in Tab 1 and PDF B in Tab 2.
            await openPdfInApp(page, pdfA);
            await waitForPdfLoaded(page);
            await clickAsUser(page, 'button[aria-label="New Tab"]');
            await openPdfInApp(page, pdfB);
            await waitForPdfLoaded(page);

            const clickTabByTitle = async (name: string) => {
                await page.waitForFunction(
                    (label) => [...document.querySelectorAll('[role="tab"]')].some((tab) => tab.textContent?.includes(label)),
                    {},
                    name,
                );
                const index = await page.evaluate(
                    (label) => [...document.querySelectorAll('[role="tab"]')].findIndex((tab) => tab.textContent?.includes(label)),
                    name,
                );
                expect(index).toBeGreaterThanOrEqual(0);
                await clickAsUser(page, `[role="tab"]:nth-of-type(${index + 1})`);
            };

            // Switch to Tab A, open its assistant panel, and enter a draft.
            await clickTabByTitle('tab-a-doc.pdf');
            if ((await page.$('.composer-input')) === null) {
                await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
            }
            await page.waitForSelector('.composer-input:not(:disabled)', { visible: true });
            expect(await page.$eval('.agent-assistant-title', (el) => el.textContent?.trim())).toBe('tab-a-doc.pdf');
            await clickAsUser(page, '.composer-input');
            await page.keyboard.type('Draft on A');

            // Switch to Tab B: panel must be closed independently for Tab B.
            await clickTabByTitle('tab-b-doc.pdf');
            await page.waitForFunction(() => document.querySelector('.agent-assistant-panel') === null);

            // Open Tab B's assistant panel: header shows Tab B and draft is empty.
            await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
            await page.waitForSelector('.composer-input:not(:disabled)', { visible: true });
            expect(await page.$eval('.agent-assistant-title', (el) => el.textContent?.trim())).toBe('tab-b-doc.pdf');
            expect(await page.$eval('.composer-input', (el) => (el as HTMLTextAreaElement).value)).toBe('');
            await clickAsUser(page, '.composer-input');
            await page.keyboard.type('Draft on B');

            // Switch back to Tab A: panel is still open with Tab A's draft intact.
            await clickTabByTitle('tab-a-doc.pdf');
            await page.waitForFunction(() => document.querySelector('.agent-assistant-title')?.textContent?.trim() === 'tab-a-doc.pdf');
            expect(await page.$eval('.composer-input', (el) => (el as HTMLTextAreaElement).value)).toBe('Draft on A');

            // Start a background-read turn on Tab A and immediately switch to Tab B mid-turn.
            await page.$eval('.composer-input', (el) => {
                const area = el as HTMLTextAreaElement;
                area.value = '';
                area.dispatchEvent(new Event('input', { bubbles: true }));
            });
            await clickAsUser(page, '.composer-input');
            await page.keyboard.type('PER-TAB-BG-READ');
            await page.waitForSelector('.composer-send:not(:disabled)', { visible: true });
            await page.keyboard.press('Enter');
            await page.waitForFunction(() =>
                [...document.querySelectorAll('[role="tab"]')].some(
                    (tab) => tab.textContent?.includes('tab-a-doc.pdf') && tab.classList.contains('is-busy'),
                ),
            );

            // Switch to Tab B while Tab A's turn is running.
            await clickTabByTitle('tab-b-doc.pdf');
            await page.waitForFunction(() => document.querySelector('.agent-assistant-title')?.textContent?.trim() === 'tab-b-doc.pdf');
            expect(await page.$eval('.composer-input', (el) => (el as HTMLTextAreaElement).value)).toBe('Draft on B');

            // Wait for Tab A's background turn to finish (its tab busy indicator clears) while Tab B stays focused.
            await page.waitForFunction(() =>
                [...document.querySelectorAll('[role="tab"]')].some(
                    (tab) => tab.textContent?.includes('tab-a-doc.pdf') && !tab.classList.contains('is-busy'),
                ),
            );
            expect(await page.$eval('.agent-assistant-title', (el) => el.textContent?.trim())).toBe('tab-b-doc.pdf');
            expect(await page.$eval('.composer-input', (el) => (el as HTMLTextAreaElement).value)).toBe('Draft on B');

            // Switch back to Tab A and verify Tab A saw only itself and read its own page-labels cleanly.
            await clickTabByTitle('tab-a-doc.pdf');
            const reply = '.assistant-message:not(.is-user):last-of-type';
            await page.waitForFunction((selector) => document.querySelector(selector)?.textContent?.includes('bg-done'), {}, reply);
            expect(await page.$eval(reply, (el) => el.textContent?.trim())).toContain('bg-done count:1 file:tab-a-doc.pdf labels:ok');

            // Close Tab A and reopen the same PDF in a new tab: the thread is ephemeral and starts fresh.
            await clickAsUser(page, '.editor-pane.is-active .tab.is-active .tab-close');
            await page.waitForFunction(() => document.querySelector('.agent-assistant-title')?.textContent?.trim() === 'tab-b-doc.pdf');
            await clickAsUser(page, 'button[aria-label="New Tab"]');
            await openPdfInApp(page, pdfA);
            await waitForPdfLoaded(page);
            await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
            await page.waitForSelector('.composer-input:not(:disabled)', { visible: true });
            expect(await page.$eval('.agent-assistant-title', (el) => el.textContent?.trim())).toBe('tab-a-doc.pdf');
            expect(await page.$$eval('.assistant-message', (elements) => elements.length)).toBe(0);
        } finally {
            rmSync(directory, {
                recursive: true,
                force: true,
            });
        }
    });
});
