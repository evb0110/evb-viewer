import {copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {afterAll, describe, expect, it} from 'vitest';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {openDocumentSidebarTab, openPdfInApp, waitForPdfLoaded} from '@tests/e2e/electron/helpers/viewerCore';
import {readPdfPageSnapshots, readPdfCatalogWithPdfjs, createScannedTextFixturePdf} from '@tests/e2e/electron/helpers/fixtures';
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

    // #1877: bookmark tree replacement and deletes run directly without dead-end confirmation blocks.
    it('1877 applies bookmark plan, deletes a child bookmark, and saves in YOLO mode', async () => {
        const session = fixture.getSession();
        const {page} = session;
        const directory = join(tmpdir(), `${session.name}-yolo-bookmarks`);
        mkdirSync(directory, {recursive: true});
        const pdfPath = join(directory, 'assistant-yolo-bookmarks.pdf');
        copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfPath);
        try {
            await page.evaluate(async () => {
                await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
            });
            await page.reload();
            await openPdfInApp(page, pdfPath);
            await waitForPdfLoaded(page);
            if ((await page.$('.composer-input')) === null) {
                await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
            }
            await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
            await clickAsUser(page, '.composer-input');
            await page.keyboard.type('1877 yolo bookmarks');
            await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
            await page.keyboard.press('Enter');

            const reply = '.assistant-message:not(.is-user):last-of-type';
            await page.waitForFunction((selector) => document.querySelector(selector)?.textContent?.includes('apply:'), {}, reply);
            expect(await page.$eval(reply, (element) => element.textContent?.trim())).toContain('apply:ok delete:ok save:ok');

            await openDocumentSidebarTab(page, 'Bookmarks');
            await page.waitForFunction(() =>
                [...document.querySelectorAll('.workspace-host[data-workspace-active="true"] .document-bookmark-item__title')].some(
                    (el) => el.textContent?.trim() === 'Volume 1',
                ),
            );
            const sidebarTitles = await page.$$eval(
                '.workspace-host[data-workspace-active="true"] .document-bookmark-item__title',
                (elements) => elements.map((el) => el.textContent?.trim()),
            );
            expect(sidebarTitles).toEqual(['Volume 1']);

            const savedCatalog = await readPdfCatalogWithPdfjs(pdfPath);
            expect(savedCatalog.bookmarks.map((item) => ({title: item.title, items: item.items.length}))).toEqual([
                {title: 'Volume 1', items: 0},
            ]);
        } finally {
            rmSync(directory, {recursive: true, force: true});
        }
    });

    it('preserves explicit agent preprocessing when OCR changes the quality profile', async () => {
        const session = fixture.getSession();
        const {page} = session;
        const pdfPath = await createScannedTextFixturePdf('p3-agent-preprocessing.pdf', 'Harbor lantern signal');
        await page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
        });
        await page.reload();
        await openPdfInApp(page, pdfPath);
        await waitForPdfLoaded(page);
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
        await clickAsUser(page, '.composer-input');
        await page.keyboard.type('P3 agent OCR preprocessing');
        await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await page.keyboard.press('Enter');
        const reply = '.assistant-message:not(.is-user):last-of-type';
        await page.waitForFunction(
            (selector) => document.querySelector(selector)?.textContent?.includes('ocr:'),
            {timeout: 180_000},
            reply,
        );
        expect(await page.$eval(reply, (element) => element.textContent?.trim())).toContain('ocr:ok');
        await page.waitForFunction(() =>
            document
                .querySelector('.workspace-host[data-workspace-active="true"] .text-layer[data-pdf-text-layer-ready="true"]')
                ?.textContent?.toLowerCase()
                .includes('lantern'),
        );
        const openOcr = async () => {
            await clickAsUser(page, '.editor-global-toolbar-shell button[aria-label="More tools"]');
            await clickFoundAsUser(
                page,
                () =>
                    [...document.querySelectorAll('button, [role="menuitem"]')].find(
                        (element) => element.checkVisibility() && element.textContent?.trim() === 'OCR',
                    ),
                undefined,
                {description: 'OCR'},
            );
            await page.waitForSelector('[role="dialog"]', {visible: true});
        };
        await openOcr();
        await clickFoundAsUser(
            page,
            () =>
                [...document.querySelectorAll('[role="dialog"] button')].find(
                    (element) => element.checkVisibility() && element.textContent?.trim() === 'Close',
                ),
            undefined,
            {description: 'Close OCR results'},
        );
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await openOcr();
        await page.waitForSelector('[role="dialog"] [role="radio"][value="off"]', {visible: true});
        await session.command('screenshot', ['p3-agent-preprocessing']);
        expect(
            await page.$eval('[role="dialog"] [role="radio"][value="poor-scan"]', (element) => element.getAttribute('aria-checked')),
        ).toBe('true');
        expect(await page.$eval('[role="dialog"] [role="radio"][value="off"]', (element) => element.getAttribute('aria-checked'))).toBe(
            'true',
        );
    }, 180_000);

    // The turn follows its own native page edit before issuing its next command.
    it('1544 lets one assistant turn rotate, read and save its selected page', async () => {
        const session = fixture.getSession();
        const {page} = session;
        const directory = resolve('.devkit/test/assistant-own-rotation', session.name);
        mkdirSync(directory, {recursive: true});
        const pdfPath = join(directory, 'assistant-own-rotation.pdf');
        copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfPath);
        const before = await readPdfPageSnapshots(pdfPath);
        await page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
        });
        await page.reload();
        await openPdfInApp(page, pdfPath);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Pages');
        const selection = '[data-thumbnail-page="1"] .pdf-thumbnail-selection-toggle';
        if ((await page.$eval(selection, (button) => button.getAttribute('aria-pressed'))) !== 'true') {
            await clickAsUser(page, selection);
        }
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
        await clickAsUser(page, '.composer-input');
        const tracePath = resolve('.devkit/test/assistant-own-rotation-mcp.json');
        rmSync(tracePath, {force: true});
        await page.keyboard.type('1544 own rotation');
        await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await page.keyboard.press('Enter');
        const reply = '.assistant-message:not(.is-user):last-of-type';
        await expect.poll(() => existsSync(tracePath), {timeout: 15_000}).toBe(true);
        const trace = JSON.parse(readFileSync(tracePath, 'utf8')) as {
            turnId: string;
            rotate: string;
            read: string;
            save: string;
        };
        if (trace.read === 'ok' && trace.save === 'ok') {
            await page.waitForFunction((selector) => document.querySelector(selector)?.textContent?.includes('rotate:'), {}, reply);
        }
        const text = await page.evaluate((selector) => document.querySelector(selector)?.textContent?.trim() ?? '', reply);
        const rendered = await page.$eval('.page_container[data-page="1"]', (element) => {
            const rect = element.getBoundingClientRect();
            return {
                width: rect.width,
                height: rect.height,
            };
        });
        const after = await readPdfPageSnapshots(pdfPath);
        await page.screenshot({path: join(directory, 'rotation-turn.png')});
        writeFileSync(
            join(directory, 'result.json'),
            JSON.stringify(
                {
                    session: session.name,
                    text,
                    trace,
                    rendered,
                    before,
                    after,
                },
                null,
                2,
            ),
        );
        console.log(
            `1544_ASSISTANT ${JSON.stringify({
                session: session.name,
                text,
                trace,
                rendered,
                before,
                after,
            })}`,
        );
        expect.soft(trace.rotate).toBe('ok');
        expect.soft(trace.read).toBe('ok');
        expect.soft(trace.save).toBe('ok');
        expect.soft(rendered.width).toBeGreaterThan(rendered.height);
        expect.soft(text).toContain('rotate:ok read:ok save:ok');
        expect.soft(after[0]?.rotation).toBe(((before[0]?.rotation ?? 0) + 90) % 360);
        expect.soft(after.map((item) => item.textSnippet)).toEqual(before.map((item) => item.textSnippet));
        expect.soft(after.slice(1)).toEqual(before.slice(1));
    });
});
