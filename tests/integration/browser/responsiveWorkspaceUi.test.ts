import {mkdirSync, writeFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {PDFDocument, PDFHexString, PDFName, PDFString, StandardFonts} from 'pdf-lib';
import {expect, it} from 'vitest';
import {devices} from 'playwright';
import type {BrowserContext, CDPSession, Page} from 'playwright';
import {lifecycle, waitForOpenFileReady, collectConsoleProblems, keepFileChooserInterceptionEnabled} from './documentLifecycleTestHelpers';

async function readSettingsLayout(page: Page) {
    return page.evaluate(() => ({
        overflow: [
            ...document.querySelectorAll<HTMLElement>(
                '.tool-page-body, .settings-card, .settings-grid, .settings-card [role="radiogroup"]',
            ),
        ]
            .filter((element) => element.scrollWidth > element.clientWidth + 1)
            .map((element) => ({
                className: element.className,
                width: element.clientWidth,
                contentWidth: element.scrollWidth,
                text: element.innerText.slice(0, 200),
            })),
        truncatedNavigation: [...document.querySelectorAll<HTMLElement>('.rail-item > span:not(.iconify, .rail-count)')]
            .filter((element) => element.scrollWidth > element.clientWidth + 1)
            .map((element) => element.textContent),
        themeIconCounts: [...document.querySelectorAll<HTMLElement>('.settings-card label')]
            .filter((element) => element.querySelector('[role="radio"][value="light"], [role="radio"][value="dark"]'))
            .map(
                (element) =>
                    [...element.querySelectorAll<HTMLElement>('.iconify, svg')].filter((icon) => icon.getBoundingClientRect().width > 0)
                        .length,
            ),
    }));
}

async function readClippedToolbarControls(page: Page) {
    return page.evaluate(() => {
        const toolbar = document.querySelector<HTMLElement>('[role="toolbar"][aria-label="Document toolbar"]')!;
        const clippingOverflows = new Set(['hidden', 'clip', 'auto', 'scroll']);
        return [...toolbar.querySelectorAll<HTMLButtonElement>('button')].flatMap((button) => {
            const rect = button.getBoundingClientRect();
            if (!rect.width || !rect.height || getComputedStyle(button).visibility === 'hidden') {
                return [];
            }
            let ancestor = button.parentElement;
            const bounds = toolbar.getBoundingClientRect();
            let clipped =
                rect.left < bounds.left - 1 ||
                rect.right > bounds.right + 1 ||
                rect.top < bounds.top - 1 ||
                rect.bottom > bounds.bottom + 1;
            while (ancestor) {
                const style = getComputedStyle(ancestor);
                const clip = ancestor.getBoundingClientRect();
                if (clippingOverflows.has(style.overflowX)) {
                    clipped ||= rect.left < clip.left - 1 || rect.right > clip.right + 1;
                }
                if (clippingOverflows.has(style.overflowY)) {
                    clipped ||= rect.top < clip.top - 1 || rect.bottom > clip.bottom + 1;
                }
                ancestor = ancestor.parentElement;
            }
            return clipped
                ? [
                      {
                          label: button.getAttribute('aria-label') ?? button.textContent?.trim(),
                          left: rect.left,
                          right: rect.right,
                      },
                  ]
                : [];
        });
    });
}

// Owner-reported chrome reachability at phone widths, plus the existing desktop
// baseline: painted choices and actual toolbar controls must fit their surfaces.
it('keeps settings and document controls readable and reachable from phone to desktop', async () => {
    const evidenceDir = resolve('.devkit', `responsive-workspace-${process.pid}`);
    mkdirSync(evidenceDir, {recursive: true});
    const page = await lifecycle.browser.newPage({
        viewport: {
            width: 390,
            height: 844,
        },
        recordVideo: {
            dir: evidenceDir,
            size: {
                width: 1280,
                height: 900,
            },
        },
    });
    const problems = collectConsoleProblems(page);
    const observations: unknown[] = [];
    try {
        await page.addInitScript(() => {
            Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
            sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
        });
        await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
        await waitForOpenFileReady(page);
        await page
            .locator('.start-rail')
            .getByRole('button', {
                name: 'Settings',
                exact: true,
            })
            .click();
        await page
            .getByRole('textbox', {
                name: 'Author Name',
                exact: true,
            })
            .waitFor();
        await page.evaluate(() => document.fonts.ready);
        for (const width of [290, 320, 390, 768, 900, 1280]) {
            await page.setViewportSize({
                width,
                height: 900,
            });
            const layout = await readSettingsLayout(page);
            observations.push({
                surface: 'settings',
                width,
                ...layout,
            });
            await page.screenshot({path: resolve(evidenceDir, `settings-${width}.png`)});
            expect.soft(layout.themeIconCounts, `one theme icon per choice at ${width}px`).toEqual([1, 1]);
            expect.soft(layout.overflow, `settings controls fit at ${width}px`).toEqual([]);
            expect.soft(layout.truncatedNavigation, `start navigation is readable at ${width}px`).toEqual([]);
        }
        await page.setViewportSize({
            width: 390,
            height: 844,
        });
        await page.getByText('Dark', {exact: true}).click();
        await expect.poll(() => page.locator('html').getAttribute('class')).toContain('dark');
        await page.getByText('Light', {exact: true}).click();
        await expect.poll(() => page.locator('html').getAttribute('class')).not.toContain('dark');
        await page.getByText('Large', {exact: true}).click();
        await expect
            .poll(() =>
                page
                    .getByRole('radio', {
                        name: 'Large',
                        exact: true,
                    })
                    .getAttribute('aria-checked'),
            )
            .toBe('true');
        const largeLayout = await readSettingsLayout(page);
        observations.push({
            surface: 'settings-large',
            width: 390,
            ...largeLayout,
        });
        expect.soft(largeLayout.overflow).toEqual([]);
        expect.soft(largeLayout.truncatedNavigation).toEqual([]);
        await page.screenshot({path: resolve(evidenceDir, 'settings-large-390.png')});
        await page.getByText('Auto', {exact: true}).click();
        await page
            .locator('.start-rail')
            .getByRole('button', {
                name: 'Recent Files',
                exact: true,
            })
            .click();
        keepFileChooserInterceptionEnabled(page);
        const pdf = await PDFDocument.create();
        for (let index = 1; index <= 60; index += 1) {
            pdf.addPage([420, 600]).drawText(`Mobile reading page ${index}`, {
                x: 24,
                y: 560,
                size: 18,
            });
        }
        const chooser = page.waitForEvent('filechooser');
        await page
            .getByRole('button', {
                name: 'Open File',
                exact: true,
            })
            .first()
            .click();
        await (
            await chooser
        ).setFiles({
            name: 'Mobile reading document.pdf',
            mimeType: 'application/pdf',
            buffer: Buffer.from(await pdf.save()),
        });
        await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 60_000});
        for (const width of [290, 320, 390, 768, 900, 1280]) {
            await page.setViewportSize({
                width,
                height: 900,
            });
            await expect
                .poll(
                    () =>
                        page.evaluate(() => {
                            const viewport = document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport]')!;
                            return viewport.scrollWidth - viewport.clientWidth;
                        }),
                    {timeout: 10_000},
                )
                .toBeLessThanOrEqual(1);
            if (width >= 900) {
                await page.getByRole('button', {name: /^Last Page\b/iu}).click();
                await expect.poll(() => page.locator('.page-controls-current-primary').innerText()).toBe('60');
                await page.getByRole('button', {name: /^First Page\b/iu}).click();
                await expect.poll(() => page.locator('.page-controls-current-primary').innerText()).toBe('1');
            }
            observations.push({
                surface: 'document',
                width,
                clipped: await readClippedToolbarControls(page),
            });
            await page.screenshot({path: resolve(evidenceDir, `document-${width}.png`)});
            await expect.poll(() => readClippedToolbarControls(page)).toEqual([]);
        }
        await page.setViewportSize({
            width: 320,
            height: 844,
        });
        await page.locator('.page-controls-display').click();
        await page.locator('.page-controls-inline-input').fill('3');
        await page.locator('.page-controls-inline-input').press('Enter');
        await expect.poll(() => page.locator('.page-controls-current-primary').innerText()).toBe('3');
        await page.getByRole('button', {name: /^Next page$/iu}).click();
        await expect.poll(() => page.locator('.page-controls-current-primary').innerText()).toBe('4');
        await page.locator('.zoom-controls-display').click();
        await page
            .getByRole('button', {
                name: '100%',
                exact: true,
            })
            .click();
        await expect.poll(() => page.locator('.zoom-controls-display-value').innerText()).toBe('100%');
        expect(problems).toEqual([]);
    } finally {
        writeFileSync(resolve(evidenceDir, 'observations.json'), JSON.stringify(observations, null, 2));
        writeFileSync(resolve(evidenceDir, 'console.json'), JSON.stringify(problems, null, 2));
        await page.context().close();
    }
}, 90_000);

async function openStartPage(page: Page) {
    await page.addInitScript(() => {
        Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
        sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
    });
    await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
    await waitForOpenFileReady(page);
    await page.evaluate(() => document.fonts.ready);
}

function readStartReach(page: Page) {
    return page.evaluate(() => {
        const pane = document.querySelector<HTMLElement>('.empty-state')!.getBoundingClientRect();
        const rail = document.querySelector<HTMLElement>('.start-rail')!.getBoundingClientRect();
        const recent = document.querySelector<HTMLElement>('.start-recent')!.getBoundingClientRect();
        return {
            railTopInset: Math.round(rail.top - pane.top),
            recentHeight: Math.round(recent.height),
            recentBottomOverflow: Math.round(recent.bottom - pane.bottom),
        };
    });
}

// Phone browsers: a touch screen, a page narrower than the sidebar plus a
// readable document, and (in landscape) less height than Start needs.
it('fits Start, menus and the sidebar to a touch phone', async () => {
    const evidenceDir = resolve('.devkit', `responsive-phone-${process.pid}`);
    mkdirSync(evidenceDir, {recursive: true});
    const landscape = await lifecycle.browser.newContext({...devices['iPhone 14 landscape']});
    try {
        const page = await landscape.newPage();
        const problems = collectConsoleProblems(page);
        await openStartPage(page);
        const before = await readStartReach(page);
        await page.screenshot({path: resolve(evidenceDir, 'landscape-start.png')});
        expect.soft(before.railTopInset, 'the Start navigation begins inside its pane').toBeGreaterThanOrEqual(0);
        const pane = (await page.locator('.empty-state').boundingBox())!;
        // Finger swipes up the pane. CDP's synthesized scroll gesture does not
        // scroll a headless touch page, so the touch points are sent directly.
        const cdp = await landscape.newCDPSession(page);
        const x = Math.round(pane.x + pane.width / 2);
        const startY = Math.round(pane.y + pane.height - 8);
        const travel = Math.round(pane.height - 16);
        for (let swipe = 0; swipe < 3; swipe += 1) {
            await cdp.send('Input.dispatchTouchEvent', {
                type: 'touchStart',
                touchPoints: [
                    {
                        x,
                        y: startY,
                    },
                ],
            });
            for (let step = 1; step <= 10; step += 1) {
                await cdp.send('Input.dispatchTouchEvent', {
                    type: 'touchMove',
                    touchPoints: [
                        {
                            x,
                            y: startY - Math.round((travel * step) / 10),
                        },
                    ],
                });
            }
            await cdp.send('Input.dispatchTouchEvent', {
                type: 'touchEnd',
                touchPoints: [],
            });
        }
        await expect
            .poll(async () => (await readStartReach(page)).recentBottomOverflow, {
                message: 'scrolling Start reaches the end of the recent list',
            })
            .toBeLessThanOrEqual(1);
        const after = await readStartReach(page);
        await page.screenshot({path: resolve(evidenceDir, 'landscape-start-scrolled.png')});
        expect.soft(after.recentHeight, 'the recent list keeps a usable height').toBeGreaterThanOrEqual(200);
        expect(problems).toEqual([]);
    } finally {
        await landscape.close();
    }

    const portrait = await lifecycle.browser.newContext({...devices['iPhone 14']});
    try {
        const page = await portrait.newPage();
        const problems = collectConsoleProblems(page);
        await openStartPage(page);
        const touchSizes = await page.evaluate(() => ({
            tabClose: document.querySelector<HTMLElement>('[aria-label="Close Tab"]')!.getBoundingClientRect().height,
            searchFont: Number.parseFloat(getComputedStyle(document.querySelector<HTMLElement>('input[type="search"]')!).fontSize),
        }));
        // iOS Safari zooms the page into a focused field with text under 16px.
        expect.soft(touchSizes.searchFont, 'fields keep iOS from zooming on focus').toBeGreaterThanOrEqual(16);
        expect.soft(touchSizes.tabClose, 'the tab close button is finger sized').toBeGreaterThanOrEqual(32);
        const readPhoneChrome = () =>
            page.evaluate(() => ({
                pageFieldsVisible: getComputedStyle(document.querySelector<HTMLElement>('.toolbar-center')!).visibility === 'visible',
                statusRepeats: [...document.querySelectorAll<HTMLElement>('.status-bar-file, .status-bar-item')]
                    .filter((element) => element.getBoundingClientRect().width > 0)
                    .map((element) => element.innerText),
                saveStateShown: (document.querySelector<HTMLElement>('.status-save-dot')?.getBoundingClientRect().width ?? 0) > 0,
                railLabelPx: Number.parseFloat(getComputedStyle(document.querySelector<HTMLElement>('.rail-item span')!).fontSize),
            }));
        const startChrome = await readPhoneChrome();
        expect.soft(startChrome.pageFieldsVisible, 'Start shows no empty page and zoom fields').toBe(false);
        expect.soft(startChrome.statusRepeats, 'the status row does not repeat the tab and toolbar').toEqual([]);
        expect.soft(startChrome.railLabelPx, 'small text grows on a touch screen').toBeGreaterThanOrEqual(13);
        keepFileChooserInterceptionEnabled(page);
        const pdf = await PDFDocument.create();
        for (let index = 1; index <= 8; index += 1) {
            pdf.addPage([420, 600]).drawText(`Phone page ${index}`, {
                x: 24,
                y: 560,
                size: 18,
            });
        }
        const chooser = page.waitForEvent('filechooser');
        await page
            .getByRole('button', {
                name: 'Open File',
                exact: true,
            })
            .first()
            .click();
        await (
            await chooser
        ).setFiles({
            name: 'Phone document.pdf',
            mimeType: 'application/pdf',
            buffer: Buffer.from(await pdf.save()),
        });
        await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 60_000});
        await page
            .getByRole('button', {
                name: 'Menu',
                exact: true,
            })
            .tap();
        const menuText = await page.getByRole('menu').first().innerText();
        expect.soft(menuText, 'a touch screen has no keyboard for shortcut hints').not.toMatch(/⌘|Ctrl\+/u);
        await page.keyboard.press('Escape');
        const documentChrome = await readPhoneChrome();
        expect.soft(documentChrome.pageFieldsVisible, 'a document shows its page and zoom fields').toBe(true);
        expect.soft(documentChrome.statusRepeats, 'the status row does not repeat the file name and zoom').toEqual([]);
        expect.soft(documentChrome.saveStateShown, 'the status row keeps the save state').toBe(true);
        await page.getByRole('button', {name: 'More tools'}).tap();
        const moreToolsText = await page.getByRole('menu').first().innerText();
        expect.soft(moreToolsText, "More tools does not repeat the app menu's File and Edit commands").not.toMatch(/Open File|Save|Undo/u);
        await page.keyboard.press('Escape');
        const readViewer = () =>
            page.evaluate(() => ({
                width: Math.round(
                    document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport]')!.getBoundingClientRect().width,
                ),
                pageBox: (({left, top, width, height}) => [left, top, width, height].map(Math.round))(
                    document.querySelector<HTMLElement>('.page_container')!.getBoundingClientRect(),
                ),
                zoom: document.querySelector<HTMLElement>('.zoom-controls-display-value')!.innerText,
                sidebarOpen: !document.querySelector<HTMLElement>('.sidebar-wrapper')!.classList.contains('is-closed'),
                sidebarWidth: Math.round(document.querySelector<HTMLElement>('.sidebar-wrapper')!.getBoundingClientRect().width),
            }));
        const closed = await readViewer();
        await page.getByRole('button', {name: 'More tools'}).tap();
        await page.getByRole('menuitem', {name: /Toggle Sidebar/iu}).tap();
        await expect.poll(async () => (await readViewer()).sidebarWidth).toBeGreaterThan(200);
        await page.screenshot({path: resolve(evidenceDir, 'portrait-sidebar.png')});
        const open = await readViewer();
        expect.soft(open.width, 'the open sidebar covers the page instead of narrowing it').toBe(closed.width);
        expect.soft(open.zoom, 'opening the sidebar does not refit the page').toBe(closed.zoom);
        expect.soft(open.pageBox, 'the rendered page keeps its size and position').toEqual(closed.pageBox);
        const viewport = page.viewportSize()!;
        await page.touchscreen.tap(viewport.width - 16, viewport.height / 2);
        await expect.poll(async () => (await readViewer()).sidebarOpen, {message: 'a tap beside the sidebar closes it'}).toBe(false);
        await page.screenshot({path: resolve(evidenceDir, 'portrait-sidebar-closed.png')});
        // Crop mode paints its overlay above ordinary viewer layers; the open
        // sidebar and the tap target beside it must still be on top of it.
        await page.getByRole('button', {name: 'More tools'}).tap();
        await page.getByRole('menuitem', {name: 'Crop Pages'}).tap();
        await page.locator('.crop-overlay.is-active').waitFor();
        await page.getByRole('button', {name: 'More tools'}).tap();
        await page.getByRole('menuitem', {name: /Toggle Sidebar/iu}).tap();
        await expect.poll(async () => (await readViewer()).sidebarWidth).toBeGreaterThan(200);
        expect
            .soft(
                await page.evaluate(() => {
                    const sidebar = document.querySelector<HTMLElement>('.sidebar-wrapper')!.getBoundingClientRect();
                    const center = document.elementFromPoint(sidebar.left + sidebar.width / 2, sidebar.top + sidebar.height / 2);
                    const beside = document.elementFromPoint(window.innerWidth - 16, window.innerHeight / 2);
                    return {
                        sidebar: Boolean(center?.closest('.sidebar-wrapper')),
                        beside: beside?.classList.contains('sidebar-scrim') ?? false,
                    };
                }),
                'the sidebar stays above the crop overlay',
            )
            .toEqual({
                sidebar: true,
                beside: true,
            });
        await page.touchscreen.tap(viewport.width - 16, viewport.height / 2);
        await expect.poll(async () => (await readViewer()).sidebarOpen).toBe(false);
        await page.keyboard.press('Escape');
        // 360 px is the most common Android width: page and zoom controls
        // share one toolbar row there instead of stacking.
        await page.setViewportSize({
            width: 360,
            height: 740,
        });
        await expect
            .poll(
                () =>
                    page.evaluate(() => {
                        const pageTop = document.querySelector<HTMLElement>('.page-controls')!.getBoundingClientRect().top;
                        const zoomTop = document.querySelector<HTMLElement>('.zoom-controls')!.getBoundingClientRect().top;
                        return Math.abs(pageTop - zoomTop);
                    }),
                {message: 'page and zoom controls share a toolbar row at 360 px'},
            )
            .toBeLessThanOrEqual(1);
        await page.screenshot({path: resolve(evidenceDir, 'portrait-360.png')});
        expect(problems).toEqual([]);
    } finally {
        await portrait.close();
    }
}, 120_000);

// Owner-reported on Android Chrome at 412x776 with the system font size raised
// (page text about 14% larger): Start scrolled inside its pane and the recent
// list scrolled again inside Start, a one-row sliver with its own scrollbar.
it('scrolls phone Start as one page through every recent file', async () => {
    const evidenceDir = resolve('.devkit', `responsive-phone-start-${process.pid}`);
    mkdirSync(evidenceDir, {recursive: true});
    const phone = await lifecycle.browser.newContext({
        ...devices['Pixel 7'],
        viewport: {
            width: 412,
            height: 776,
        },
    });
    try {
        const page = await phone.newPage();
        const problems = collectConsoleProblems(page);
        await openStartPage(page);
        await page.addStyleTag({content: 'html { font-size: 18.24px !important; }'});
        keepFileChooserInterceptionEnabled(page);
        const pdf = await PDFDocument.create();
        pdf.addPage([420, 600]);
        // Six recent files at the larger text overflow the phone's height.
        for (let index = 1; index <= 6; index += 1) {
            const nextChooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .tap();
            await (
                await nextChooser
            ).setFiles({
                name: `Phone recent ${index}.pdf`,
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 60_000});
            await page
                .getByRole('button', {
                    name: 'Close Tab',
                    exact: true,
                })
                .first()
                .tap();
            await expect.poll(() => page.locator('.recent-row--data:not(.recent-row--skeleton)').count()).toBe(index);
        }
        await page.locator('.empty-state').waitFor({state: 'visible'});
        const startPane = (await page.locator('.empty-state').boundingBox())!;
        const startCdp = await phone.newCDPSession(page);
        const swipeX = Math.round(startPane.x + startPane.width / 2);
        const swipeStartY = Math.round(startPane.y + startPane.height - 8);
        for (let swipe = 0; swipe < 4; swipe += 1) {
            await startCdp.send('Input.dispatchTouchEvent', {
                type: 'touchStart',
                touchPoints: [
                    {
                        x: swipeX,
                        y: swipeStartY,
                    },
                ],
            });
            for (let step = 1; step <= 10; step += 1) {
                await startCdp.send('Input.dispatchTouchEvent', {
                    type: 'touchMove',
                    touchPoints: [
                        {
                            x: swipeX,
                            y: swipeStartY - Math.round(((startPane.height - 16) * step) / 10),
                        },
                    ],
                });
            }
            await startCdp.send('Input.dispatchTouchEvent', {
                type: 'touchEnd',
                touchPoints: [],
            });
        }
        const readLastRecent = () =>
            page.evaluate(() => {
                const pane = document.querySelector<HTMLElement>('.empty-state')!.getBoundingClientRect();
                const rows = document.querySelectorAll<HTMLElement>('.recent-row--data');
                const last = rows[rows.length - 1]!.querySelector<HTMLElement>('.recent-open')!.getBoundingClientRect();
                return {
                    visible: last.top >= pane.top - 1 && last.bottom <= pane.bottom + 1,
                    tableScrollRange: (({scrollHeight, clientHeight}) => scrollHeight - clientHeight)(
                        document.querySelector<HTMLElement>('.recent-table')!,
                    ),
                };
            });
        await expect.poll(async () => (await readLastRecent()).visible, {message: 'swiping Start reaches the last recent file'}).toBe(true);
        const start = await page.evaluate(() => ({
            tableHeaderWidth: document.querySelector<HTMLElement>('.recent-row--head')!.getBoundingClientRect().width,
            rootOverscroll: getComputedStyle(document.documentElement).overscrollBehaviorY,
        }));
        await page.screenshot({path: resolve(evidenceDir, 'portrait-start-large-text.png')});
        expect.soft((await readLastRecent()).tableScrollRange, 'the recent list does not scroll inside Start').toBeLessThanOrEqual(1);
        expect.soft(start.tableHeaderWidth, 'a phone lists recent files without a visible table header').toBeLessThanOrEqual(1);
        // The app never scrolls at the page level, so a pull past a pane's top
        // must not reach the browser's pull-to-refresh.
        expect.soft(start.rootOverscroll, 'pulling down does not reload the app').toBe('none');
        expect(problems).toEqual([]);
    } finally {
        await phone.close();
    }
}, 120_000);

function readStartGeometry(page: Page) {
    return page.evaluate(() => {
        const rect = (element: Element | null) => {
            if (!element) {
                return null;
            }
            const box = element.getBoundingClientRect();
            return [box.left, box.top, box.width, box.height].map(Math.round);
        };
        const toolbar = document.querySelector('[role="toolbar"][aria-label="Document toolbar"]');
        return {
            toolbarButtons: toolbar
                ? [...toolbar.querySelectorAll('button')]
                      .filter((button) => button.getBoundingClientRect().width > 0)
                      .map((button) => `${button.getAttribute('aria-label') ?? button.textContent?.trim()} ${rect(button)?.join(',')}`)
                : [],
            tabBar: rect(document.querySelector('.tab-bar')),
            rail: rect(document.querySelector('.start-rail')),
            openPanel: rect(document.querySelector('.start-open-panel')),
            recentCard: rect(document.querySelector('.start-recent')),
            recentRows: [...document.querySelectorAll('.recent-row--data')]
                .filter((row) => row.getBoundingClientRect().height > 0)
                .map((row) => rect(row)),
        };
    });
}

// Owner-reported: first-paint layout jumped on phone (desktop toolbar before
// hydration) and on desktop (Scan Cleanup / OCR buttons popped in after mount,
// while Recent Files, install hint, and UI preferences waited for hydration
// instead of rendering directly from SSR cookies).
it('paints the settled phone and desktop layouts from SSR before scripts run', async () => {
    const phone = await lifecycle.browser.newContext({
        ...devices['Pixel 7'],
        viewport: {
            width: 412,
            height: 776,
        },
    });
    try {
        const page = await phone.newPage();
        const problems = collectConsoleProblems(page);
        await openStartPage(page);
        keepFileChooserInterceptionEnabled(page);
        const pdf = await PDFDocument.create();
        pdf.addPage([420, 600]);
        for (const name of ['First paint one.pdf', 'First paint two.pdf']) {
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .tap();
            await (
                await chooser
            ).setFiles({
                name,
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 60_000});
            await page
                .getByRole('button', {
                    name: 'Close Tab',
                    exact: true,
                })
                .first()
                .tap();
        }
        await expect.poll(() => page.locator('.recent-row--data:not(.recent-row--skeleton)').count()).toBe(2);
        await page.close();

        // The first paint: backend SSR HTML, its styles and inline head
        // scripts, before any app script runs.
        const firstPaintPage = await phone.newPage();
        await firstPaintPage.route('**/*', (route) => (route.request().resourceType() === 'script' ? route.abort() : route.continue()));
        await firstPaintPage.goto(lifecycle.origin, {waitUntil: 'load'});
        await firstPaintPage.evaluate(() => document.fonts.ready);
        const firstPaint = await readStartGeometry(firstPaintPage);
        await firstPaintPage.close();

        const settledPage = await phone.newPage();
        const settledProblems = collectConsoleProblems(settledPage);
        await openStartPage(settledPage);
        await settledPage.locator('.recent-row--data:not(.recent-row--skeleton)').first().waitFor();
        const settled = await readStartGeometry(settledPage);

        expect(settled.recentRows).toHaveLength(2);
        expect(firstPaint, 'the first paint already has the settled toolbar, tabs and Start').toEqual(settled);
        expect([...problems, ...settledProblems]).toEqual([]);
    } finally {
        await phone.close();
    }

    await assertDesktopSsrFirstPaint();
}, 120_000);

async function assertDesktopSsrFirstPaint() {
    const desktop = await lifecycle.browser.newContext({
        viewport: {
            width: 1280,
            height: 900,
        },
    });
    try {
        const page = await desktop.newPage();
        const problems = collectConsoleProblems(page);
        await openStartPage(page);
        keepFileChooserInterceptionEnabled(page);

        // Dismiss the browser install hint if shown so the dismissal persists via cookie.
        const dismissHint = page.locator('.browser-install-hint button[aria-label]').first();
        if (await dismissHint.isVisible()) {
            await dismissHint.click();
            await expect.poll(() => page.locator('.browser-install-hint').count()).toBe(0);
        }

        // Open Settings and pick non-default theme and UI scale so SSR must render them from cookies.
        await page.getByRole('button', {name: 'Settings', exact: true}).filter({visible: true}).first().click();
        await page.getByText('Dark', {exact: true}).first().click();
        await page.getByText('Comfortable', {exact: true}).first().click();
        await expect
            .poll(() =>
                page.evaluate(() => ({
                    isDark: document.documentElement.classList.contains('dark'),
                    scale: document.documentElement.style.getPropertyValue('--app-ui-scale').trim(),
                    saved: (() => {
                        try {
                            const parsed = JSON.parse(localStorage.getItem('evb-viewer:browser:settings') ?? 'null') as {
                                theme?: string;
                                uiScale?: string;
                            } | null;
                            return parsed?.theme === 'dark' && parsed?.uiScale === 'comfortable';
                        } catch {
                            return false;
                        }
                    })(),
                })),
            )
            .toEqual({isDark: true, scale: '1.1', saved: true});
        await page.getByRole('button', {name: 'Recent Files', exact: true}).first().click();

        // Open two PDFs so Recent Files has two persisted entries mirrored in cookies.
        const pdf = await PDFDocument.create();
        pdf.addPage([420, 600]);
        for (const name of ['SSR Recent One.pdf', 'SSR Recent Two.pdf']) {
            const chooser = page.waitForEvent('filechooser');
            await page.getByRole('button', {name: 'Open File', exact: true}).first().click();
            await (
                await chooser
            ).setFiles({
                name,
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 60_000});
            await page.getByRole('button', {name: 'Close Tab', exact: true}).first().click();
        }
        await expect.poll(() => page.locator('.recent-row--data:not(.recent-row--skeleton)').count()).toBe(2);
        await page.close();

        // First paint with all scripts aborted: pure backend SSR HTML + CSS.
        const firstPaintPage = await desktop.newPage();
        await firstPaintPage.route('**/*', (route) => (route.request().resourceType() === 'script' ? route.abort() : route.continue()));
        await firstPaintPage.goto(lifecycle.origin, {waitUntil: 'load'});
        await firstPaintPage.evaluate(() => document.fonts.ready);
        const firstPaint = await readStartGeometry(firstPaintPage);
        const firstPaintSsrState = await firstPaintPage.evaluate(() => ({
            isDark: document.documentElement.classList.contains('dark'),
            scale: document.documentElement.style.getPropertyValue('--app-ui-scale').trim(),
            installHintVisible: document.querySelector('.browser-install-hint') !== null,
            recentSkeletons: document.querySelectorAll('.recent-row--skeleton').length,
            recentNames: [...document.querySelectorAll('.recent-row--data:not(.recent-row--skeleton) .recent-open')].map(
                (el) => el.getAttribute('title') ?? el.textContent?.trim(),
            ),
        }));
        await firstPaintPage.close();

        // Settled hydrated page on the exact same viewport and cookies.
        const settledPage = await desktop.newPage();
        const settledProblems = collectConsoleProblems(settledPage);
        await openStartPage(settledPage);
        await settledPage.locator('.recent-row--data:not(.recent-row--skeleton)').first().waitFor();
        const settled = await readStartGeometry(settledPage);
        const settledState = await settledPage.evaluate(() => ({
            isDark: document.documentElement.classList.contains('dark'),
            scale: document.documentElement.style.getPropertyValue('--app-ui-scale').trim(),
            installHintVisible: document.querySelector('.browser-install-hint') !== null,
            recentSkeletons: document.querySelectorAll('.recent-row--skeleton').length,
            recentNames: [...document.querySelectorAll('.recent-row--data:not(.recent-row--skeleton) .recent-open')].map(
                (el) => el.getAttribute('title') ?? el.textContent?.trim(),
            ),
        }));

        expect(firstPaintSsrState).toEqual({
            isDark: true,
            scale: '1.1',
            installHintVisible: false,
            recentSkeletons: 0,
            recentNames: ['SSR Recent Two.pdf', 'SSR Recent One.pdf'],
        });
        expect(firstPaintSsrState).toEqual(settledState);
        expect(firstPaint, 'first paint desktop toolbar and Start geometry must match settled with zero jump').toEqual(settled);
        expect([...problems, ...settledProblems]).toEqual([]);
    } finally {
        await desktop.close();
    }
}

interface ITouchPoint {
    x: number;
    y: number;
    id: number;
}

function sendTouch(cdp: CDPSession, type: 'touchStart' | 'touchMove' | 'touchEnd', touchPoints: ITouchPoint[] = []) {
    return cdp.send('Input.dispatchTouchEvent', {
        type,
        touchPoints,
    });
}

// A real finger pace: each move lands after the zoom has re-rendered the page
// under the fingers. The fingers in `lead` land and move first, one point per
// event, so a staggered start is `lead` followed by both fingers in `from`.
// The first finger listed is the primary pointer.
async function pinch(page: Page, cdp: CDPSession, from: ITouchPoint[], to: ITouchPoint[], lead: ITouchPoint[][] = []) {
    for (const [index, points] of lead.entries()) {
        await sendTouch(cdp, index === 0 ? 'touchStart' : 'touchMove', points);
        await page.waitForTimeout(16);
    }
    await sendTouch(cdp, 'touchStart', from);
    for (let step = 1; step <= 12; step += 1) {
        await sendTouch(
            cdp,
            'touchMove',
            from.map((point, index) => ({
                id: point.id,
                x: point.x + ((to[index]!.x - point.x) * step) / 12,
                y: point.y + ((to[index]!.y - point.y) * step) / 12,
            })),
        );
        await page.waitForTimeout(60);
    }
    await sendTouch(cdp, 'touchEnd');
}

function horizontalPair(x: number, y: number, halfSpan: number): ITouchPoint[] {
    return [
        {
            x: x - halfSpan,
            y,
            id: 1,
        },
        {
            x: x + halfSpan,
            y,
            id: 2,
        },
    ];
}

// Finger 1 lands below the pair's left point and scrolls up to it, one 20 px
// move at a time, before finger 2 lands.
function driftLead(x: number, y: number, halfSpan: number, moves: number) {
    return Array.from({length: moves + 1}, (_, index) => [
        {
            x: x - halfSpan,
            y: y + (moves - index) * 20,
            id: 1,
        },
    ]);
}

async function openPhoneDocument(phone: BrowserContext, pdf: PDFDocument) {
    const page = await phone.newPage();
    const problems = collectConsoleProblems(page);
    await openStartPage(page);
    keepFileChooserInterceptionEnabled(page);
    const chooser = page.waitForEvent('filechooser');
    await page
        .getByRole('button', {
            name: 'Open File',
            exact: true,
        })
        .first()
        .tap();
    await (
        await chooser
    ).setFiles({
        name: 'Pinch document.pdf',
        mimeType: 'application/pdf',
        buffer: Buffer.from(await pdf.save()),
    });
    await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 60_000});
    await expect.poll(async () => (await readTouchZoom(page)).documentZoom).toBeGreaterThan(0);
    const viewport = (await page.locator('[data-document-viewer-chassis-viewport]').boundingBox())!;
    return {
        page,
        problems,
        cdp: await phone.newCDPSession(page),
        centerX: Math.round(viewport.x + viewport.width / 2),
        centerY: Math.round(viewport.y + viewport.height / 2),
    };
}

function readTouchZoom(page: Page) {
    return page.evaluate(() => ({
        documentZoom: Number.parseInt(document.querySelector<HTMLElement>('.zoom-controls-display-value')!.innerText, 10),
        pageScale: window.visualViewport?.scale ?? 1,
        scrollTop: document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport]')!.scrollTop,
    }));
}

async function readSettledTouchZoom(page: Page) {
    await page.waitForTimeout(500);
    const {documentZoom, pageScale} = await readTouchZoom(page);
    return {
        documentZoom,
        pageScale,
    };
}

function newPhoneContext() {
    return lifecycle.browser.newContext({
        ...devices['Pixel 7'],
        viewport: {
            width: 412,
            height: 776,
        },
    });
}

async function createPinchPdf() {
    const pdf = await PDFDocument.create();
    pdf.addPage([420, 600]).drawText('Pinch me', {
        x: 24,
        y: 560,
        size: 18,
    });
    return pdf;
}

// Android's "Force enable zoom" lets the browser pinch the page whatever its
// touch-action says; unrestricted touch-action stands in for it.
async function assertPinchWhenBrowserMayZoomPage() {
    const phone = await newPhoneContext();
    try {
        const {page, problems, cdp, centerX, centerY} = await openPhoneDocument(phone, await createPinchPdf());
        await page.addStyleTag({content: 'html, body { touch-action: auto !important; }'});
        const before = await readSettledTouchZoom(page);
        await pinch(
            page,
            cdp,
            horizontalPair(centerX, centerY, 40),
            horizontalPair(centerX, centerY, 80),
            driftLead(centerX, centerY, 40, 1),
        );
        expect((await readSettledTouchZoom(page)).pageScale, 'a staggered pinch leaves the interface alone').toBe(1);
        await expect
            .poll(async () => (await readTouchZoom(page)).documentZoom, {message: 'a staggered pinch zooms the document by the span ratio'})
            .toBeGreaterThanOrEqual(Math.round(before.documentZoom * 1.7));

        const drifted = await readSettledTouchZoom(page);
        await pinch(
            page,
            cdp,
            horizontalPair(centerX, centerY - 50, 40),
            horizontalPair(centerX, centerY - 50, 80),
            driftLead(centerX, centerY - 50, 40, 5),
        );
        expect((await readSettledTouchZoom(page)).pageScale, 'a pinch after a long scroll leaves the interface alone').toBe(1);
        await expect
            .poll(async () => (await readTouchZoom(page)).documentZoom, {message: 'a pinch after a long scroll zooms the document'})
            .toBeGreaterThanOrEqual(Math.round(drifted.documentZoom * 1.7));

        // A pinch outside the document is the browser's, and so is the pinch
        // that brings its magnification back, wherever it lands.
        const toolbar = (await page.locator('[role="toolbar"][aria-label="Document toolbar"]').boundingBox())!;
        const toolbarX = Math.round(toolbar.x + toolbar.width / 2);
        const toolbarY = Math.round(toolbar.y + toolbar.height / 2);
        // However slightly the browser magnified the page, the next pinch is
        // still its own, even when it lands on the document. The fingers
        // spread past the browser's pinch slop, then half a pixel more: only
        // that last move magnifies the page.
        await sendTouch(cdp, 'touchStart', horizontalPair(toolbarX, toolbarY, 60));
        for (const halfSpan of [65, 70, 75, 75.5]) {
            await sendTouch(cdp, 'touchMove', horizontalPair(toolbarX, toolbarY, halfSpan));
            await page.waitForTimeout(60);
        }
        await sendTouch(cdp, 'touchEnd');
        const nudged = await readSettledTouchZoom(page);
        expect(nudged.pageScale, 'precondition: the browser magnified the page slightly').toBeGreaterThan(1);
        expect(nudged.pageScale, 'precondition: the browser magnified the page slightly').toBeLessThan(1.01);
        await pinch(page, cdp, horizontalPair(centerX, centerY, 150), horizontalPair(centerX, centerY, 15));
        expect(await readSettledTouchZoom(page), "pinching back from a slight magnification undoes only the browser's zoom").toEqual({
            documentZoom: nudged.documentZoom,
            pageScale: 1,
        });
        await pinch(page, cdp, horizontalPair(toolbarX, toolbarY, 30), horizontalPair(toolbarX, toolbarY, 75));
        const magnified = await readSettledTouchZoom(page);
        expect(magnified.pageScale, 'precondition: the browser magnified the page').toBeGreaterThan(1);
        const documentPoint = await page.evaluate(() => {
            const visual = window.visualViewport!;
            const box = document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport]')!.getBoundingClientRect();
            const top = Math.max(box.top, visual.offsetTop);
            const bottom = Math.min(box.bottom, visual.offsetTop + visual.height);
            const x = visual.offsetLeft + visual.width / 2;
            const y = (top + bottom) / 2;
            return {
                onDocument: Boolean(document.elementFromPoint(x, y)?.closest('[data-document-viewer-chassis-viewport]')),
                x: Math.round((x - visual.offsetLeft) * visual.scale),
                y: Math.round((y - visual.offsetTop) * visual.scale),
            };
        });
        expect(documentPoint.onDocument, 'precondition: the fingers land on the document').toBe(true);
        await pinch(page, cdp, horizontalPair(documentPoint.x, documentPoint.y, 150), horizontalPair(documentPoint.x, documentPoint.y, 15));
        expect(await readSettledTouchZoom(page), "pinching back undoes only the browser's zoom").toEqual({
            documentZoom: magnified.documentZoom,
            pageScale: 1,
        });
        await pinch(page, cdp, horizontalPair(centerX, centerY, 40), horizontalPair(centerX, centerY, 80));
        await expect
            .poll(async () => (await readTouchZoom(page)).documentZoom, {message: 'the next pinch zooms the document again'})
            .toBeGreaterThanOrEqual(Math.round(magnified.documentZoom * 1.7));
        expect((await readSettledTouchZoom(page)).pageScale).toBe(1);
        expect(problems).toEqual([]);
    } finally {
        await phone.close();
    }
}

// A pinch that starts on an annotation zooms the document and edits nothing.
async function assertPinchOverAnnotations() {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    const pdfPage = pdf.addPage([420, 600]);
    const highlighted = 'Highlighted words on a line';
    pdfPage.drawText(highlighted, {
        x: 60,
        y: 440,
        size: 16,
        font,
    });
    const highlightWidth = font.widthOfTextAtSize(highlighted, 16);
    pdfPage.node.set(
        PDFName.of('Annots'),
        pdf.context.obj([
            pdf.context.register(
                pdf.context.obj({
                    Type: 'Annot',
                    Subtype: 'Text',
                    Rect: [40, 500, 58, 518],
                    Contents: PDFHexString.fromText('Pinch note'),
                    T: PDFString.of('Importer'),
                    NM: PDFString.of('pinch-note'),
                    M: PDFString.of('D:20260101000000Z'),
                    Open: false,
                }),
            ),
            pdf.context.register(
                pdf.context.obj({
                    Type: 'Annot',
                    Subtype: 'Highlight',
                    Rect: [60, 437, 60 + highlightWidth, 456],
                    QuadPoints: [60, 456, 60 + highlightWidth, 456, 60, 437, 60 + highlightWidth, 437],
                    C: [1, 1, 0],
                    CA: 0.3,
                    T: PDFString.of('Importer'),
                }),
            ),
        ]),
    );
    const phone = await newPhoneContext();
    try {
        const {page, problems, cdp} = await openPhoneDocument(phone, pdf);
        const note = page.locator('.pdf-annotation-editor-layer [data-annotation-kind="note"]');
        const highlight = page.locator('.pdf-annotation-editor-layer [data-annotation-kind="text-markup"]');
        await note.waitFor();
        await highlight.waitFor();
        const readNote = () =>
            note.evaluate((element) => {
                const box = element.getBoundingClientRect();
                const pageBox = element.closest('.page_container')!.getBoundingClientRect();
                return {
                    x: (box.left + box.width / 2 - pageBox.left) / pageBox.width,
                    y: (box.top + box.height / 2 - pageBox.top) / pageBox.height,
                };
            });
        const expectNoteUnmoved = async (message: string) => {
            const position = await readNote();
            expect(position.x, message).toBeCloseTo(notePosition.x, 2);
            expect(position.y, message).toBeCloseTo(notePosition.y, 2);
        };
        const centerOf = async (locator: typeof note) => {
            await locator.evaluate((element) =>
                element.scrollIntoView({
                    block: 'center',
                    inline: 'center',
                }),
            );
            await page.waitForTimeout(300);
            const box = (await locator.boundingBox())!;
            return {
                x: Math.round(box.x + box.width / 2),
                y: Math.round(box.y + box.height / 2),
            };
        };
        const notePosition = await readNote();
        // Each pinch spreads the fingers 1.5 times around their midpoint.
        const spreadAround = async (first: {x: number; y: number}, second: {x: number; y: number}, lead: ITouchPoint[][] = []) => {
            const zoom = await readSettledTouchZoom(page);
            const midX = (first.x + second.x) / 2;
            const midY = (first.y + second.y) / 2;
            const away = (point: {x: number; y: number}, id: number) => ({
                x: midX + (point.x - midX) * 1.5,
                y: midY + (point.y - midY) * 1.5,
                id,
            });
            await pinch(
                page,
                cdp,
                [
                    {
                        ...first,
                        id: 1,
                    },
                    {
                        ...second,
                        id: 2,
                    },
                ],
                [away(first, 1), away(second, 2)],
                lead,
            );
            await expect
                .poll(async () => (await readTouchZoom(page)).documentZoom, {message: 'the pinch zooms the document'})
                .toBeGreaterThanOrEqual(Math.round(zoom.documentZoom * 1.3));
        };

        const noteCenter = await centerOf(note);
        await spreadAround(noteCenter, {
            x: noteCenter.x + 120,
            y: noteCenter.y,
        });
        await expectNoteUnmoved('a pinch from the note does not move it');

        const movedNoteCenter = await centerOf(note);
        await spreadAround(
            {
                x: movedNoteCenter.x + 120,
                y: movedNoteCenter.y,
            },
            movedNoteCenter,
        );
        await expectNoteUnmoved('a second finger on the note does not move it');

        const readSelection = () => page.evaluate(() => getSelection()?.toString() ?? '');
        // One finger dragging along the highlighted line selects its text.
        const dragAlong = (from: {x: number; y: number}) =>
            [0, 10, 20, 30, 40].map((distance) => [
                {
                    x: from.x - distance,
                    y: from.y,
                    id: 1,
                },
            ]);
        const highlightCenter = await centerOf(highlight);
        for (const [index, points] of dragAlong(highlightCenter).entries()) {
            await sendTouch(cdp, index === 0 ? 'touchStart' : 'touchMove', points);
            await page.waitForTimeout(16);
        }
        await sendTouch(cdp, 'touchEnd');
        const selected = await readSelection();
        expect(selected, 'precondition: a one-finger drag along the highlight selects text').not.toBe('');

        await spreadAround(highlightCenter, {
            x: highlightCenter.x + 120,
            y: highlightCenter.y,
        });
        await page.waitForTimeout(300);
        expect(await readSelection(), 'a pinch from a highlight selects no text and keeps the earlier selection').toBe(selected);

        // A first finger that already selected text before the second landed
        // takes that selection back with it.
        const draggedCenter = await centerOf(highlight);
        await spreadAround(
            {
                x: draggedCenter.x - 40,
                y: draggedCenter.y,
            },
            {
                x: draggedCenter.x + 80,
                y: draggedCenter.y,
            },
            dragAlong(draggedCenter),
        );
        await page.waitForTimeout(300);
        expect(await readSelection(), 'a pinch whose first finger dragged along a highlight leaves no text selected').toBe('');
        await expectNoteUnmoved('the pinches leave the note where it was');
        expect(problems).toEqual([]);
    } finally {
        await phone.close();
    }
}

// Owner-reported: a pinch zoomed the whole interface instead of the document.
it('pinches the document, not the interface, on a touch phone', async () => {
    const phone = await newPhoneContext();
    try {
        const {page, problems, cdp, centerX, centerY} = await openPhoneDocument(phone, await createPinchPdf());
        const before = await readSettledTouchZoom(page);
        await pinch(page, cdp, horizontalPair(centerX, centerY, 40), horizontalPair(centerX, centerY, 120));
        await expect
            .poll(async () => (await readTouchZoom(page)).documentZoom, {
                message: 'spreading two fingers zooms the document by their ratio',
            })
            .toBeGreaterThanOrEqual(Math.round(before.documentZoom * 2.5));
        const pinched = await readSettledTouchZoom(page);
        expect(pinched.documentZoom, 'a 3x spread does not overshoot').toBeLessThanOrEqual(
            Math.min(1000, Math.round(before.documentZoom * 3.5)),
        );
        expect(pinched.pageScale, 'the interface itself does not zoom').toBe(1);
        const toolbar = (await page.locator('[role="toolbar"][aria-label="Document toolbar"]').boundingBox())!;
        const toolbarX = Math.round(toolbar.x + toolbar.width / 2);
        const toolbarY = Math.round(toolbar.y + toolbar.height / 2);
        await pinch(page, cdp, horizontalPair(toolbarX, toolbarY, 30), horizontalPair(toolbarX, toolbarY, 90));
        expect(await readSettledTouchZoom(page), 'a pinch on the chrome zooms nothing').toEqual(pinched);

        // The owner's phone: finger 1 drifts into a scroll before finger 2 lands.
        await pinch(
            page,
            cdp,
            horizontalPair(centerX, centerY, 40),
            horizontalPair(centerX, centerY, 120),
            driftLead(centerX, centerY, 40, 1),
        );
        await expect
            .poll(async () => (await readTouchZoom(page)).documentZoom, {message: 'a staggered pinch zooms the document by the span ratio'})
            .toBeGreaterThanOrEqual(Math.round(pinched.documentZoom * 2.5));
        const drifted = await readSettledTouchZoom(page);
        expect(drifted.documentZoom, 'a staggered 3x spread does not overshoot').toBeLessThanOrEqual(
            Math.min(1000, Math.round(pinched.documentZoom * 3.5)),
        );
        expect(drifted.pageScale, 'a staggered pinch leaves the interface alone').toBe(1);
        const {scrollTop} = await readTouchZoom(page);
        await pinch(
            page,
            cdp,
            [
                {
                    x: centerX,
                    y: centerY + 100,
                    id: 1,
                },
            ],
            [
                {
                    x: centerX,
                    y: centerY - 100,
                    id: 1,
                },
            ],
        );
        await expect
            .poll(async () => (await readTouchZoom(page)).scrollTop, {message: 'one finger still scrolls after the pinch'})
            .toBeGreaterThan(scrollTop + 100);
        expect(await readSettledTouchZoom(page), 'one finger only scrolls').toEqual(drifted);
        expect(problems).toEqual([]);
    } finally {
        await phone.close();
    }
    await assertPinchWhenBrowserMayZoomPage();
    await assertPinchOverAnnotations();
}, 120_000);
