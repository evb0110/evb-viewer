import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { activateWorkspaceTab, createNewWorkspaceTab, openNewPane } from '@tests/e2e/electron/helpers/workspaceTabs';
import { expect, it } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { createMultiPageTextFixturePdf } from '@tests/e2e/electron/helpers/fixtures';
import { openPdfInApp, waitForPdfLoaded } from '@tests/e2e/electron/helpers/viewerCore';

const sessions = createElectronE2ESessionFixture({ sessionName: () => `e2e-empty-workspace-toolbar-${Date.now()}` });

// I1, #1608: the real tab menu must acknowledge a rejected clipboard write.
// This is the one real-app regression for the shared clipboard/shell pattern.
it('#1608 shows feedback when Copy path is denied by the clipboard', async () => {
    const session = sessions.getSession();
    const pdfPath = await createMultiPageTextFixturePdf(`clipboard-failure-${Date.now()}.pdf`, 1);
    await openPdfInApp(session.page, pdfPath);
    await waitForPdfLoaded(session.page);
    await session.page.evaluate(() => {
        const clipboard = navigator.clipboard;
        Object.defineProperty(clipboard, '__step1608OriginalWriteText', {
            value: Object.getOwnPropertyDescriptor(clipboard, 'writeText'),
            configurable: true,
        });
        Object.defineProperty(clipboard, 'writeText', {
            configurable: true,
            value: async () => {
                throw new DOMException('Clipboard write denied for #1608', 'NotAllowedError');
            },
        });
    });
    try {
        await clickAsUser(session.page, '.tab.is-active[data-tab-id]', { button: 'right' });
        await clickAsUser(session.page, '[data-tab-command="copy-path"]');
        await expect
            .poll(
                () =>
                    session.page.$$eval('[role="status"], [role="alert"]', (nodes) =>
                        nodes.map((node) => node.textContent ?? '').join(' '),
                    ),
                { timeout: 1_000 },
            )
            .toMatch(
                /(?:failed|unable|could not|denied|not allowed).*(?:cop|clipboard)|(?:cop|clipboard).*(?:failed|unable|could not|denied|not allowed)/i,
            );
    } finally {
        await session.page.evaluate(() => {
            const original = Reflect.get(navigator.clipboard, '__step1608OriginalWriteText');
            if (original) {
                Object.defineProperty(navigator.clipboard, 'writeText', original);
            } else {
                Reflect.deleteProperty(navigator.clipboard, 'writeText');
            }
            Reflect.deleteProperty(navigator.clipboard, '__step1608OriginalWriteText');
        });
    }
});

it('keeps tab labels stationary when switching between short and long titles', async () => {
    const session = sessions.getSession();
    const { page } = session;
    await openPdfInApp(page, await createMultiPageTextFixturePdf('Short.pdf', 1));
    await createNewWorkspaceTab(session);
    await openPdfInApp(page, await createMultiPageTextFixturePdf('A long document title that exceeds the tab width limit.pdf', 1));

    const tabLayout = () =>
        page.$$eval('.tab-label', (nodes) =>
            nodes.map((node) => {
                const { left, width } = node.getBoundingClientRect();
                return { left, width, fontWeight: getComputedStyle(node).fontWeight };
            }),
        );
    await page.waitForSelector('.tab:nth-child(2)[aria-selected="true"]');
    const before = await tabLayout();
    expect(before).toHaveLength(2);
    await activateWorkspaceTab(session, 0);
    await page.waitForSelector('.tab:first-child[aria-selected="true"]');
    expect(await tabLayout()).toEqual(before);
});

it('keeps print dialog option labels stationary without font-weight switching when selection changes', async () => {
    const session = sessions.getSession();
    const { page } = session;
    await openPdfInApp(page, await createMultiPageTextFixturePdf(`print-stationary-${Date.now()}.pdf`, 2));
    await waitForPdfLoaded(page);
    await clickAsUser(page, 'button[aria-label="Print"]');
    await page.waitForSelector('.print-option', { visible: true });
    await page.evaluate(() =>
        Promise.all(
            (document.querySelector('[role="dialog"]')?.getAnimations({ subtree: true }) ?? []).map((animation) =>
                animation.finished.catch(() => undefined),
            ),
        ),
    );

    const measure = () =>
        page.$$eval('.print-option, .print-layout .app-radio-group__label', (nodes) =>
            nodes.map((node) => {
                const range = document.createRange();
                range.selectNodeContents(node);
                const { left, width } = range.getBoundingClientRect();
                return { left, width, fontWeight: getComputedStyle(node).fontWeight };
            }),
        );

    const before = await measure();
    expect(before.length).toBeGreaterThanOrEqual(8);

    const options = await page.$$('.print-option');
    expect(options.length).toBeGreaterThanOrEqual(6);
    for (const option of options) {
        await clickAsUser(page, option);
        await expect.poll(() => option.evaluate((node) => node.getAttribute('aria-pressed'))).toBe('true');
        expect(await measure()).toEqual(before);
    }

    const radios = await page.$$('.print-layout [role="radio"]');
    expect(radios.length).toBeGreaterThanOrEqual(2);
    await clickAsUser(page, radios[1]!);
    await expect.poll(() => radios[1]!.evaluate((node) => node.getAttribute('aria-checked'))).toBe('true');
    expect(await measure()).toEqual(before);

    await page.keyboard.press('Escape');
});

it('shares the first row with window controls and keeps split-pane tools below them', async () => {
    const session = sessions.getSession();
    const { page } = session;
    await page.waitForSelector('.tab-new', { visible: true });
    const geometry = await page.evaluate(() => {
        const activeTab = document.querySelector('.tab.is-active')!;
        const tab = activeTab.getBoundingClientRect();
        const toolbarStyle = getComputedStyle(document.querySelector('.toolbar')!);
        const bar = document.querySelector('.tab-bar')!;
        const menu = document.querySelector('.window-menu-button')?.getBoundingClientRect();
        const toolbar = document.querySelector('.editor-global-toolbar-shell')!.getBoundingClientRect();
        const strip = document.querySelector('.tab-strip')!.getBoundingClientRect();
        return {
            tabBottom: tab.bottom,
            tabBackground: getComputedStyle(activeTab).backgroundColor,
            toolbarBackground: toolbarStyle.backgroundColor,
            toolbarBorder: toolbarStyle.borderTopWidth,
            barBorder: getComputedStyle(bar).borderBottomWidth,
            barTop: bar.getBoundingClientRect().top,
            barBottom: bar.getBoundingClientRect().bottom,
            draggable: getComputedStyle(bar).getPropertyValue('-webkit-app-region'),
            toolbarTop: toolbar.top,
            tabLeft: tab.left,
            menuRight: menu?.right ?? null,
            reservedRight: innerWidth - strip.right,
        };
    });
    expect(geometry.barTop).toBeCloseTo(0, 0);
    expect(geometry.toolbarTop).toBeCloseTo(geometry.barBottom, 0);
    expect(geometry.tabBottom).toBeCloseTo(geometry.toolbarTop, 0);
    expect(geometry.tabBackground).toBe(geometry.toolbarBackground);
    expect(geometry.toolbarBorder).toBe('0px');
    expect(geometry.barBorder).toBe('0px');
    expect(geometry.barBottom).toBeGreaterThanOrEqual(36);
    expect(geometry.draggable).toBe('drag');
    if (process.platform === 'darwin') {
        expect(geometry.menuRight).toBeNull();
        expect(geometry.tabLeft).toBeGreaterThanOrEqual(80);
    } else {
        expect(geometry.menuRight).toBeGreaterThan(0);
        expect(geometry.tabLeft).toBeGreaterThanOrEqual(geometry.menuRight!);
    }
    expect(geometry.reservedRight).toBeGreaterThanOrEqual(40);
    await createNewWorkspaceTab(session);
    await openNewPane(page, 'right');
    expect(await page.$eval('.editor-global-toolbar-shell', (node) => node.getBoundingClientRect().top)).toBeCloseTo(geometry.barBottom, 0);
});
