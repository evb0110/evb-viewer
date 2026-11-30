import {createHash} from 'node:crypto';
import {electronUserDataPath} from '@scripts/electron-run/electronRunSessionPaths';
import {copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {afterAll, describe, expect, it} from 'vitest';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {activateMenuItemAsUser, clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {openDocumentSidebarTab, openPdfInApp, saveViaVisibleToolbar, waitForPdfLoaded} from '@tests/e2e/electron/helpers/viewerCore';
import {readWorkspaceStateValues} from '@tests/e2e/electron/helpers/workspaceExpose';
import {readPdfPageSnapshots, readPdfCatalogWithPdfjs, createScannedTextFixturePdf} from '@tests/e2e/electron/helpers/fixtures';
import type {IWorkspaceAutomationStateSnapshot} from '@app/types/workspaceExpose';
import type {IE2EWindow} from '@tests/e2e/electron/helpers/e2EWindow';

// AS-03: a new committed byte revision cancels old actions, not composed work.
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

    it('keeps composed text and a pasted image after numbering and saving the same PDF', async () => {
        const session = fixture.getSession();
        const {page} = session;
        const directory = join(tmpdir(), session.name);
        fixtureDirectory = directory;
        mkdirSync(directory, {recursive: true});
        const pdfPath = join(directory, 'assistant-draft.pdf');
        copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfPath);
        await page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
        });
        await page.reload();
        await openPdfInApp(page, pdfPath);
        await waitForPdfLoaded(page);
        const before = await readWorkspaceStateValues<Pick<IWorkspaceAutomationStateSnapshot, 'documentIdentity'>>(page, [
            'documentIdentity',
        ]);
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
        await clickAsUser(page, '.composer-input');
        await page.keyboard.type('Keep this composed prompt and image after Save.');
        // Seed the OS clipboard, then use the installed menu's Paste action.
        // CDP keyboard events do not reach the macOS application menu.
        await page.evaluate(async () => {
            const canvas = document.createElement('canvas');
            canvas.width = 48;
            canvas.height = 32;
            const context = canvas.getContext('2d')!;
            context.fillStyle = '#d32f2f';
            context.fillRect(0, 0, 24, 32);
            context.fillStyle = '#1976d2';
            context.fillRect(24, 0, 24, 32);
            const png = await new Promise<Blob>((resolve) => canvas.toBlob((blob) => resolve(blob!), 'image/png'));
            await navigator.clipboard.write([new ClipboardItem({'image/png': png})]);
        });
        await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+V'});
        await page.waitForFunction(() => (document.querySelector('.composer-image img') as HTMLImageElement | null)?.naturalWidth === 48);
        const imageBefore = await page.$eval('.composer-image img', (image) => (image as HTMLImageElement).src);
        await session.command('screenshot', ['as03-composed']);

        await openDocumentSidebarTab(page, 'Pages');
        const disclosure = '.workspace-host[data-workspace-active="true"] .pdf-sidebar-pages-disclosure';
        if ((await page.$eval(disclosure, (button) => button.getAttribute('aria-expanded'))) !== 'true') {
            await clickAsUser(page, disclosure);
        }
        await clickAsUser(page, '#page-label-prefix-input');
        await page.keyboard.type('AS03-');
        await clickAsUser(page, '.workspace-host[data-workspace-active="true"] .pdf-sidebar-pages-primary-button');
        expect(await page.$eval('.composer-input', (input) => (input as HTMLTextAreaElement).value)).toBe(
            'Keep this composed prompt and image after Save.',
        );
        await saveViaVisibleToolbar(page, 30_000, pdfPath);
        const after = await readWorkspaceStateValues<Pick<IWorkspaceAutomationStateSnapshot, 'documentIdentity'>>(page, [
            'documentIdentity',
        ]);
        expect(before.documentIdentity).toBeTruthy();
        expect(after.documentIdentity).toBeTruthy();
        expect(after.documentIdentity?.token).not.toBe(before.documentIdentity?.token);
        expect(after.documentIdentity?.documentRef).toBe(before.documentIdentity?.documentRef);
        expect((await readPdfCatalogWithPdfjs(pdfPath)).pageLabels?.[0]).toBe('AS03-1');
        await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
        await session.command('screenshot', ['as03-saved']);
        const composed = await page.evaluate(() => ({
            text: document.querySelector<HTMLTextAreaElement>('.composer-input')?.value,
            images: [...document.querySelectorAll<HTMLImageElement>('.composer-image img')].map((image) => ({
                src: image.src,
                width: image.naturalWidth,
            })),
        }));
        expect(composed).toEqual({
            text: 'Keep this composed prompt and image after Save.',
            images: [
                {
                    src: imageBefore,
                    width: 48,
                },
            ],
        });
    }, 60_000);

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

    // ADR 0004: schema-1 conversation history and provider continuation survive upgrades.
    it('shows the deterministically adopted legacy conversation after opening the panel and relaunching', async () => {
        let session = fixture.getSession();
        const directory = join(tmpdir(), session.name);
        fixtureDirectory = directory;
        mkdirSync(directory, {recursive: true});
        const pdfPath = join(directory, 'legacy-chat.pdf');
        copyFileSync(resolve('tests/fixtures/release/packaged-core-smoke.pdf'), pdfPath);
        const root = join(electronUserDataPath(session.name), 'assistant-chat');
        const sessions = join(root, 'sessions');
        mkdirSync(sessions, {recursive: true});
        const canonicalScopeKey = `document:electron:${pdfPath}`;
        const canonicalKey = `codex:${canonicalScopeKey}`;
        const fileName = (key: string) => `v2-${createHash('sha256').update(key).digest('hex')}.jsonl`;
        const seed = (scopeKey: string, text: string | null, lastAccessedAtMs: number) => {
            const key = `codex:${scopeKey}`;
            const bytes = `${JSON.stringify({
                schemaVersion: 1,
                type: 'session-snapshot',
                key,
                writtenAt: '2026-01-01T00:00:00.000Z',
                session: {
                    provider: 'codex',
                    scope: {
                        kind: 'document',
                        key: scopeKey,
                        title: 'legacy-chat.pdf',
                        tabId: 'old-tab',
                        documentRef: pdfPath,
                        documentBackend: 'electron',
                        documentSessionKey: 'old-opening',
                    },
                    model: 'gpt-5',
                    effort: 'medium',
                    speedMode: 'standard',
                    providerThreadId: text ? `thread-${text}` : null,
                    turnOwner: {
                        phase: 'idle',
                        generation: 0,
                        turnId: null,
                        localTurnId: null,
                    },
                    messages: text
                        ? [
                              {
                                  id: scopeKey,
                                  role: 'user',
                                  text,
                                  createdAt: '2026-01-01T00:00:00.000Z',
                              },
                          ]
                        : [],
                    lastAccessedAtMs,
                },
            })}\n`;
            writeFileSync(join(sessions, fileName(key)), bytes);
            return bytes;
        };
        const originals = [
            seed('document-session:b', 'Other saved conversation', 20),
            seed(canonicalScopeKey, null, 99),
            seed('document-session:a', 'Saved before the file-key upgrade', 20),
        ];
        await session.page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
        });
        session = await fixture.restart({
            clean: false,
            slowAssistantVersionProbe: true,
        });
        const openChat = async () => {
            await openPdfInApp(session.page, pdfPath);
            await waitForPdfLoaded(session.page);
            await clickAsUser(session.page, 'button[aria-label="Toggle EVB Assistant"]');
        };
        const readPanel = () =>
            session.page.evaluate(() => {
                const picker = document.querySelector('[data-model-picker-trigger]');
                return {
                    picker: picker?.checkVisibility() ? picker.getAttribute('aria-label') : null,
                    messages: [...document.querySelectorAll<HTMLElement>('.assistant-message.is-user .user-bubble')]
                        .filter((bubble) => bubble.checkVisibility())
                        .map((bubble) => bubble.innerText.trim()),
                };
            });
        await openChat();
        // AS1: allow 1 s for local history and rendering. The synthetic 2.7 s
        // launcher is still checking at that point if discovery starts on open.
        await expect
            .poll(readPanel, {
                timeout: 1_000,
                message: 'First open shows the selected Codex setup and saved conversation during discovery',
            })
            .toEqual({
                picker: expect.stringMatching(/^Codex(?:$| · (?!codex-slow\b))/u),
                messages: ['Saved before the file-key upgrade'],
            });
        await session.command('screenshot', ['a35-legacy-chat-recovered']);
        const canonicalPath = join(sessions, fileName(canonicalKey));
        const readCanonicalSnapshot = () =>
            readFileSync(canonicalPath, 'utf8')
                .trim()
                .split('\n')
                .map(
                    (line) =>
                        JSON.parse(line) as {
                            type: string;
                            session?: {providerThreadId: string};
                        },
                )
                .findLast((record) => record.type === 'session-snapshot');
        expect(readCanonicalSnapshot()?.session?.providerThreadId).toBe('thread-Saved before the file-key upgrade');
        const backups = readdirSync(join(root, 'archive')).map((name) => readFileSync(join(root, 'archive', name), 'utf8'));
        for (const bytes of originals) {
            expect(backups).toContain(bytes);
        }
        await clickAsUser(session.page, '.composer-input');
        await session.page.keyboard.type('Continue this saved conversation.');
        await session.page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await session.page.keyboard.press('Enter');
        await expect
            .poll(() =>
                session.page.$$eval('.assistant-message:not(.is-user) .assistant-markdown', (bubbles) =>
                    bubbles.map((bubble) => bubble.textContent?.trim()),
                ),
            )
            .toContain('Image received.');
        session = await fixture.restart({clean: false});
        await openChat();
        await expect
            .poll(async () => (await readPanel()).messages)
            .toEqual(['Saved before the file-key upgrade', 'Continue this saved conversation.']);
        expect(readCanonicalSnapshot()?.session?.providerThreadId).toBe('thread-Saved before the file-key upgrade');
        await session.command('screenshot', ['a35-legacy-chat-relaunched']);
    });
});
