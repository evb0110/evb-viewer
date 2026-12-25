import { writeFileSync, mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import { chromium } from 'playwright';
import { describe, expect, it } from 'vitest';
import { openBrowserViewer } from './browserViewer';
import {
    lifecycle,
    waitForOpenFileReady,
    keepFileChooserInterceptionEnabled,
    clickCenter,
    paneSelector,
    readPanePageWidth,
    zoomActivePane,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it('finds PDF saving preferences by label and restores the other sections on Escape', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1180, height: 780 } });
        try {
            await openBrowserViewer(page, lifecycle.origin);
            await page.locator('.start-shell').getByRole('button', { name: 'Settings', exact: true }).click();
            const filter = page.getByRole('searchbox', { name: 'Search settings' });
            const theme = page.getByRole('radiogroup', { name: 'Theme', exact: true });
            const password = page.getByRole('switch', { name: 'Do not warn before removing PDF password protection' });
            await theme.waitFor();
            await filter.fill('password');
            await password.waitFor();
            expect(await theme.isVisible()).toBe(false);
            expect(await page.getByRole('switch', { name: 'Make files smaller on Save As' }).isVisible()).toBe(true);
            expect(await password.isChecked()).toBe(false);
            await filter.fill('PDF optimize');
            await password.waitFor();
            expect(await theme.isVisible()).toBe(false);
            await filter.fill('unknown preference xyz');
            await page.getByRole('status').filter({ hasText: 'No results' }).waitFor();
            await filter.press('Escape');
            await theme.waitFor();
            expect(await filter.inputValue()).toBe('');
            expect(await password.isChecked()).toBe(false);
        } finally {
            await page.close();
        }
    });

    it('shows the switch thumb moving in forced colors after focus leaves settings controls', async () => {
        const page = await lifecycle.browser.newPage({ forcedColors: 'active', viewport: { width: 1440, height: 900 } });
        try {
            await openBrowserViewer(page, lifecycle.origin);
            await page.locator('.start-shell').getByRole('button', { name: 'Settings', exact: true }).click();
            const toggle = page.getByRole('switch', { name: 'Reopen documents where I left off' });
            // Sample inside the track. A focus border can change even if the thumb is invisible.
            const sample = async () => {
                const { data, width, height, channels } = decode(await toggle.screenshot({ scale: 'css', animations: 'disabled' }));
                const pixel = (fraction: number) => {
                    const start = (Math.floor(height / 2) * width + Math.floor(width * fraction)) * channels;
                    return Array.from(data.slice(start, start + channels));
                };
                return [pixel(0.25), pixel(0.75)];
            };
            const [left, right] = await sample();
            await toggle.click();
            await page.mouse.move(0, 0);
            await page.keyboard.press('Tab');
            expect(await toggle.isChecked()).toBe(true);
            expect(left).not.toEqual(right);
            expect(await sample()).toEqual([right, left]);
        } finally {
            await page.close();
        }
    });

    it.each(['corrupt', 'clean', 'future-storage', 'future-cookie', 'future-between-pages'] as const)(
        'recovers browser settings without overwriting another version (%s)',
        async (scenario) => {
            // The full headless browser supports history-cache restores; the
            // default headless shell always reports every tab as visible.
            const historyBrowser =
                scenario === 'future-between-pages'
                    ? await chromium.launch({
                          headless: true,
                          channel: 'chromium',
                          ignoreDefaultArgs: ['--disable-back-forward-cache'],
                      })
                    : null;
            const context = await (historyBrowser ?? lifecycle.browser).newContext({
                viewport: {
                    width: 1280,
                    height: 1000,
                },
            });
            const page = await context.newPage();
            const prefetch = Promise.withResolvers<void>();
            const awayLoaded = Promise.withResolvers<void>();
            if (historyBrowser) {
                // Finish the real engine response after pagehide. A frozen page
                // cannot consume it and would be evicted from the history cache.
                await context.route('**/evb-engine.wasm', async (route) => {
                    const response = await route.fetch();
                    prefetch.resolve();
                    await awayLoaded.promise;
                    await route.fulfill({ response });
                });
            }
            const settingsKey = 'evb-viewer:browser:settings';
            const cookieKey = 'evb_viewer_settings';
            const supported = JSON.stringify(
                {
                    ...DEFAULT_SETTINGS,
                    authorName: 'Compatible author',
                },
                null,
                2,
            );
            const future = JSON.stringify(
                {
                    ...DEFAULT_SETTINGS,
                    version: 99,
                    authorName: 'Future author must not be adopted',
                    clientDiagnosticsPreference: 'granted',
                },
                null,
                2,
            );
            const requests: string[] = [];
            const problems: string[] = [];
            const historyMisses: unknown[] = [];
            context.on('request', (request) => requests.push(request.url()));
            page.on('pageerror', (error) => problems.push(error.message));
            await context.route('**/api/1/envelope/**', (route) =>
                route.fulfill({
                    status: 200,
                    body: '{}',
                }),
            );
            const evidenceDirectory = process.env.EVB_SETTINGS_EVIDENCE_DIR;
            if (evidenceDirectory) {
                mkdirSync(evidenceDirectory, { recursive: true });
            }
            async function capture(phase: string) {
                const evidence = {
                    scenario,
                    phase,
                    browser: lifecycle.browser.version(),
                    ready: await page.evaluate(() => Reflect.get(window, '__appReady') === true),
                    stored: await page.evaluate((key) => localStorage.getItem(key), settingsKey),
                    cookie: (await context.cookies()).find((cookie) => cookie.name === cookieKey)?.value ?? null,
                    diagnosticsRequests: requests.filter((url) => /@sentry|sentry[_/.]|\/api\/1\/envelope/iu.test(url)),
                    problems,
                    resumeEvents: await page.evaluate(() => Reflect.get(window, '__settingsResumeEvents') as string[] | undefined),
                    historyMisses,
                };
                console.info('Browser settings evidence', JSON.stringify(evidence));
                if (evidenceDirectory) {
                    writeFileSync(resolve(evidenceDirectory, `${scenario}-${phase}.json`), JSON.stringify(evidence, null, 2));
                    await page.screenshot({ path: resolve(evidenceDirectory, `${scenario}-${phase}.png`) });
                }
                return evidence;
            }
            try {
                const notice = page.getByText('Saved settings could not be used, so defaults were restored.', { exact: false });
                const newerNotice = page.getByText(
                    'These settings were saved by a newer version of EVB Viewer. They are kept unchanged, and this version uses its defaults and cannot save settings. Open the newer version to change them.',
                    { exact: false },
                );
                const loadApp = async (load: () => Promise<unknown>) => {
                    await load();
                    // Bootstrap adds the notice before it reports the app ready.
                    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true, undefined, { timeout: 60_000 });
                };
                if (scenario.startsWith('future-')) {
                    // Seed a fresh origin before any app script runs. Whitespace in
                    // these raw values makes a parse-and-rewrite lose byte parity.
                    await context.addInitScript(
                        ({ key, value }) => {
                            if (localStorage.getItem(key) === null) {
                                localStorage.setItem(key, value);
                            }
                        },
                        {
                            key: settingsKey,
                            value: scenario === 'future-storage' ? future : supported,
                        },
                    );
                    await context.addCookies([
                        {
                            name: cookieKey,
                            value: encodeURIComponent(scenario === 'future-cookie' ? future : supported),
                            url: lifecycle.origin,
                        },
                    ]);
                }
                await loadApp(() => page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' }));
                if (scenario === 'corrupt') {
                    await expect(notice.count()).resolves.toBe(0);

                    // Setup: storage corrupted outside the app, as by a crash mid-write or an extension.
                    await page.evaluate(() => window.localStorage.setItem('evb-viewer:browser:settings', '{"version": 2, "authorName": '));
                    await loadApp(() => page.reload({ waitUntil: 'domcontentloaded' }));
                    await notice.first().waitFor({ timeout: 10_000 });
                    const stored = await page.evaluate(() => window.localStorage.getItem('evb-viewer:browser:settings'));
                    expect(JSON.parse(stored ?? 'null')).toMatchObject({ version: 2 });

                    await loadApp(() => page.reload({ waitUntil: 'domcontentloaded' }));
                    await expect(notice.count()).resolves.toBe(0);
                    return;
                }
                if (scenario === 'future-storage' || scenario === 'future-cookie') {
                    await newerNotice.first().waitFor();
                    await capture('startup');
                } else {
                    expect(await newerNotice.count()).toBe(0);
                    expect(await notice.count()).toBe(0);
                }
                await page
                    .getByRole('button', {
                        name: 'Settings',
                        exact: true,
                    })
                    .filter({ visible: true })
                    .first()
                    .click();
                const author = page.getByRole('textbox', {
                    name: 'Author Name',
                    exact: true,
                });
                const consent = page.getByRole('switch', {
                    name: 'Send privacy-sanitized error diagnostics',
                    exact: true,
                });
                expect(await consent.isChecked()).toBe(false);
                expect(await author.inputValue()).toBe(scenario === 'future-between-pages' ? 'Compatible author' : '');
                if (scenario === 'future-between-pages') {
                    await page.evaluate(() => {
                        const events: string[] = [];
                        Reflect.set(window, '__settingsResumeEvents', events);
                        document.addEventListener('visibilitychange', () => events.push(document.visibilityState));
                        window.addEventListener('pageshow', (event) => events.push(`pageshow:${String(event.persisted)}`));
                    });
                    // The peer supplies a newer version's bytes. Loading another
                    // copy of this old app would contend with its cached document
                    // lease and make Chromium evict A before pageshow can run.
                    const away = `${lifecycle.origin}/__settings-history-away`;
                    // It is isolated as every page of the app is; a page of
                    // another isolation state would move history to another
                    // browsing context group and keep A out of the history cache.
                    await context.route(away, (route) =>
                        route.fulfill({
                            contentType: 'text/html',
                            headers: {
                                'Cross-Origin-Opener-Policy': 'same-origin',
                                'Cross-Origin-Embedder-Policy': 'require-corp',
                            },
                            body: '<p>Settings history navigation fixture</p>',
                        }),
                    );
                    const second = await context.newPage();
                    await second.goto(away);
                    const session = await context.newCDPSession(page);
                    await session.send('Page.enable');
                    session.on('Page.backForwardCacheNotUsed', (event) => historyMisses.push(event));
                    // Resume the original page from the history cache after another
                    // page writes newer settings. A reload would lose this listener
                    // and cannot satisfy the persisted pageshow assertion.
                    await prefetch.promise;
                    await page.goto(away);
                    awayLoaded.resolve();
                    await second.evaluate(({ key, value }) => localStorage.setItem(key, value), {
                        key: settingsKey,
                        value: future,
                    });
                    await page.goBack({ waitUntil: 'commit' });
                    await page.waitForFunction(() => {
                        const events = Reflect.get(window, '__settingsResumeEvents') as string[] | undefined;
                        return events?.includes('pageshow:true');
                    });
                    await session.detach();
                    expect(await author.inputValue()).not.toBe('Future author must not be adopted');
                    expect(await consent.isChecked()).toBe(false);
                }
                if (scenario !== 'clean') {
                    // A real keyboard event also exercises error reporting. Future
                    // consent must neither load the SDK nor transmit an envelope.
                    await author.evaluate((element) =>
                        element.addEventListener(
                            'keydown',
                            () => {
                                throw new Error('Settings compatibility input failure');
                            },
                            { once: true },
                        ),
                    );
                    await author.press('ArrowRight');
                    await page.locator('.app-toast-error-id').first().waitFor();
                }
                await author.fill(`Saved by ${scenario}`);
                if (scenario === 'clean') {
                    await page.waitForFunction(({ key, name }) => JSON.parse(localStorage.getItem(key) ?? '{}').authorName === name, {
                        key: settingsKey,
                        name: `Saved by ${scenario}`,
                    });
                    expect(await newerNotice.count()).toBe(0);
                    expect(await page.getByText('Last save failed', { exact: true }).count()).toBe(0);
                } else {
                    await page.getByText('Last save failed', { exact: true }).first().waitFor();
                    const refused = await capture('save-refused');
                    expect(refused.stored).toBe(scenario === 'future-cookie' ? supported : future);
                    // A supported legacy cookie is migrated away on a normal start.
                    expect(refused.cookie).toBe(
                        scenario === 'future-between-pages' ? null : encodeURIComponent(scenario === 'future-cookie' ? future : supported),
                    );
                    expect(refused.diagnosticsRequests).toEqual([]);
                    if (scenario === 'future-between-pages') {
                        // The other version releases ownership. The same live page
                        // can save again without a reload or private settings API.
                        await context.addCookies([
                            {
                                name: cookieKey,
                                value: encodeURIComponent(supported),
                                url: lifecycle.origin,
                            },
                        ]);
                        await page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
                            key: settingsKey,
                            value: supported,
                        });
                        await author.fill('Saved after compatible settings returned');
                        await page.waitForFunction(
                            (key) =>
                                JSON.parse(localStorage.getItem(key) ?? '{}').authorName === 'Saved after compatible settings returned',
                            settingsKey,
                        );
                    }
                }
                expect((await capture('passed')).diagnosticsRequests).toEqual([]);
            } finally {
                awayLoaded.resolve();
                try {
                    await capture('final');
                } finally {
                    try {
                        await context.close();
                    } finally {
                        await historyBrowser?.close();
                    }
                }
            }
        },
    );

    // T2/T4: reading an information page keeps accepted work and both live views.
    it('preserves an unsaved note and linked view zoom through Privacy and About routes', async () => {
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_600,
                    height: 900,
                },
            });
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (await chooser).setFiles(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'));
            await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });
            await page
                .getByRole('button', {
                    name: 'Place a sticky note on the page.',
                    exact: true,
                })
                .click();
            const bounds = await page.locator('.page_container[data-page="1"]').first().boundingBox();
            if (!bounds) {
                throw new Error('The first PDF page is not visible');
            }
            await page.mouse.click(bounds.x + 200, bounds.y + 200);
            const text = 'Accepted note survives information routes';
            await page
                .getByRole('textbox', {
                    name: 'Write annotation note',
                    exact: true,
                })
                .fill(text);
            await page
                .getByRole('button', {
                    name: 'Minimize note',
                    exact: true,
                })
                .click();
            await page
                .getByRole('button', {
                    name: 'Open Note',
                    exact: true,
                })
                .click();
            expect(
                await page
                    .getByRole('textbox', {
                        name: 'Write annotation note',
                        exact: true,
                    })
                    .inputValue(),
            ).toBe(text);
            await page
                .getByRole('button', {
                    name: 'Minimize note',
                    exact: true,
                })
                .click();
            await clickCenter(page, '.editor-pane.is-active .tab.is-active[data-tab-id]', 'right');
            await page
                .getByRole('menuitem', {
                    name: 'Split Right',
                    exact: true,
                })
                .click();
            await expect.poll(() => page.locator('.editor-pane').count()).toBe(2);
            const panes = await page
                .locator('.editor-pane')
                .evaluateAll((elements) => elements.map((element) => (element as HTMLElement).dataset.editorPaneId!));
            const right = panes[1]!;
            await page
                .locator(`${paneSelector(right)} .page_container--rendered canvas`)
                .first()
                .waitFor({ timeout: 30_000 });
            await zoomActivePane(page, right, 'Zoom Out', 1);
            const widths = await Promise.all(panes.map((pane) => readPanePageWidth(page, pane)));
            expect(widths[0]).not.toBe(widths[1]);
            await page.screenshot({ path: resolve(process.cwd(), '.devkit/browser-information-before.png') });

            for (const informationPage of ['privacy', 'about']) {
                if (informationPage === 'privacy') {
                    await page
                        .locator(`${paneSelector(right)} .pdf-annotation-editor-note`)
                        .last()
                        .click();
                    await page
                        .getByRole('button', {
                            name: 'Minimize note',
                            exact: true,
                        })
                        .click();
                    expect(await page.locator(`${paneSelector(right)} .pdf-annotation-editor-note.is-selected`).count()).toBe(1);
                } else {
                    await page
                        .getByRole('button', {
                            name: 'Toggle Sidebar',
                            exact: true,
                        })
                        .click();
                    await page.locator(`${paneSelector(right)} [data-thumbnail-page="1"] .pdf-thumbnail-selection-toggle`).click();
                    expect(
                        await page
                            .locator(`${paneSelector(right)} [data-thumbnail-page="1"] .pdf-thumbnail-selection-toggle`)
                            .getAttribute('aria-pressed'),
                    ).toBe('true');
                    await page
                        .getByRole('button', {
                            name: 'Toggle Sidebar',
                            exact: true,
                        })
                        .click();
                }
                const currentPage = await page.locator('.page-controls-current-primary:visible').textContent();
                const activeTabs = await page
                    .locator('.tab.is-active[data-tab-id]')
                    .evaluateAll((elements) => elements.map((element) => element.getAttribute('data-tab-id')));
                let unexpectedChoosers = 0;
                let unexpectedDownloads = 0;
                const onChooser = () => {
                    unexpectedChoosers += 1;
                };
                const onDownload = () => {
                    unexpectedDownloads += 1;
                };
                page.on('filechooser', onChooser);
                page.on('download', onDownload);
                // Both panes keep their own tab strip. The window menu moves
                // into the shared toolbar so it cannot cover either strip.
                await page.getByRole('button', { name: 'Menu', exact: true }).click();
                await page.getByRole('menuitem', { name: 'Settings', exact: true }).click();
                const tabCount = await page.locator('.tab[data-tab-id]').count();
                await page
                    .getByRole('link', {
                        name: informationPage === 'privacy' ? 'Read the complete privacy notice' : 'Open About and Acknowledgements',
                        exact: true,
                    })
                    .filter({ visible: true })
                    .click();
                await expect.poll(() => new URL(page.url()).pathname).toBe(`/${informationPage}`);
                await page.locator(`.${informationPage}-document h1`).waitFor();
                await page.screenshot({ path: resolve(process.cwd(), `.devkit/browser-information-${informationPage}.png`) });
                const documentKeys = ['Backspace', 'Delete', 'Control+s', 'PageDown', 'Control+=', 'Control+b'];
                for (const key of documentKeys) {
                    await page.keyboard.press(key);
                }
                // Window-level tab and file accelerators must also belong to
                // the visible shell, rather than its retained document owner.
                await page.keyboard.press('Control+Shift+Tab');
                for (const key of [...documentKeys, 'Control+o']) {
                    await page.keyboard.press(key);
                }
                if (informationPage === 'about') {
                    await page
                        .getByRole('link', {
                            name: 'Back to viewer',
                            exact: true,
                        })
                        .click();
                } else {
                    await page.goBack();
                }
                await expect.poll(() => new URL(page.url()).pathname).toBe('/');
                await page.locator('.editor-pane .tab[data-tab-id]').first().waitFor();
                page.off('filechooser', onChooser);
                page.off('download', onDownload);
                expect(unexpectedChoosers).toBe(0);
                expect(unexpectedDownloads).toBe(0);
                expect(await page.locator('.tab[data-tab-id]').count()).toBe(tabCount);
                // Settings itself is a new empty tab; the document tab in
                // each pane remains selected when returning to it below.
                expect(await page.locator(`${paneSelector(panes[0]!)} .tab.is-active[data-tab-id]`).getAttribute('data-tab-id')).toBe(
                    activeTabs[0],
                );
                await page.screenshot({
                    path: resolve(process.cwd(), `.devkit/browser-information-${informationPage}-returned-shell.png`),
                });
                await page
                    .locator(`${paneSelector(right)} .tab`)
                    .filter({ hasText: 'generated-text.pdf' })
                    .click();
                await page.locator('.page-controls-current-primary:visible').waitFor();
                expect(await page.locator('.page-controls-current-primary:visible').textContent()).toBe(currentPage);
                await page
                    .getByRole('button', {
                        name: 'Open Note',
                        exact: true,
                    })
                    .filter({ visible: true })
                    .last()
                    .click();
                expect(
                    await page
                        .getByRole('textbox', {
                            name: 'Write annotation note',
                            exact: true,
                        })
                        .inputValue(),
                ).toBe(text);
                await page
                    .getByRole('button', {
                        name: 'Minimize note',
                        exact: true,
                    })
                    .click();
                expect(
                    await page
                        .getByRole('button', {
                            name: 'Save',
                            exact: true,
                        })
                        .isEnabled(),
                ).toBe(true);
                if (informationPage === 'about') {
                    await page
                        .getByRole('button', {
                            name: 'Toggle Sidebar',
                            exact: true,
                        })
                        .click();
                    expect(
                        await page
                            .locator(`${paneSelector(right)} [data-thumbnail-page="1"] .pdf-thumbnail-selection-toggle`)
                            .getAttribute('aria-pressed'),
                    ).toBe('true');
                    await page
                        .getByRole('button', {
                            name: 'Toggle Sidebar',
                            exact: true,
                        })
                        .click();
                }
                expect(await Promise.all(panes.map((pane) => readPanePageWidth(page, pane)))).toEqual(widths);
                await page.screenshot({ path: resolve(process.cwd(), `.devkit/browser-information-${informationPage}-return.png`) });
            }
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });
});
