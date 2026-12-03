import {describe, expect, it} from 'vitest';
import type {Page} from 'puppeteer-core';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {createMultiPageTextFixturePdf, createOutlinePageLabelFixturePdf, fixtureBookmark} from '@tests/e2e/electron/helpers/fixtures';
import {activateMenuItemAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {
    clickVisibleToolbarButton,
    openDocumentSidebarTab,
    openPdfInApp,
    saveViaVisibleToolbar,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
} from '@tests/e2e/electron/helpers/viewerCore';
import {wheelPdfViewportAndWaitForSettlement} from '@tests/e2e/electron/helpers/viewerVirtualizationContract';
import {activatePaneByTab, splitActiveTabFromTabMenu} from '@tests/e2e/electron/helpers/workspaceTabs';
import {requireWorkspaceCommand} from '@tests/e2e/electron/helpers/workspaceExpose';

async function getToolbarButtonState(page: Page, ariaLabel: string) {
    return page.evaluate((label) => {
        const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>(`button[aria-label="${label}"]`));
        const visible = buttons.find((button) => {
            const rect = button.getBoundingClientRect();
            const style = getComputedStyle(button);
            return rect.width > 0 && rect.height > 0 && style.display !== 'none' && style.visibility !== 'hidden';
        });
        if (!visible) {
            return {visible: false, disabled: true};
        }
        return {visible: true, disabled: visible.disabled};
    }, ariaLabel);
}

async function waitForToolbarButtonEnabled(page: Page, ariaLabel: string, expectedEnabled: boolean) {
    await page.waitForFunction(
        (label: string, enabled: boolean) => {
            const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>(`button[aria-label="${label}"]`));
            const visible = buttons.find((button) => {
                const rect = button.getBoundingClientRect();
                const style = getComputedStyle(button);
                return rect.width > 0 && rect.height > 0 && style.display !== 'none' && style.visibility !== 'hidden';
            });
            return visible !== undefined && visible.disabled === !enabled;
        },
        {timeout: 15_000},
        ariaLabel,
        expectedEnabled,
    );
}

async function dispatchMouseSideButton(page: Page, button: 'back' | 'forward') {
    const point = await page.evaluate(() => {
        const host = document.querySelector<HTMLElement>('.workspace-host[data-workspace-active="true"] .workspace-viewer-host');
        const rect = host?.getBoundingClientRect();
        if (!rect || rect.width <= 0 || rect.height <= 0) {
            return null;
        }
        return {
            x: Math.round(rect.left + rect.width / 2),
            y: Math.round(rect.top + rect.height / 2),
        };
    });
    expect(point, 'active viewer host must have a visible clickable box').not.toBeNull();
    const client = await page.createCDPSession();
    try {
        await client.send('Input.dispatchMouseEvent', {
            type: 'mousePressed',
            x: point!.x,
            y: point!.y,
            button,
            buttons: button === 'back' ? 8 : 16,
            clickCount: 1,
        });
        await client.send('Input.dispatchMouseEvent', {
            type: 'mouseReleased',
            x: point!.x,
            y: point!.y,
            button,
            buttons: 0,
            clickCount: 1,
        });
    } finally {
        await client.detach();
    }
}

describe('Electron E2E - navigation history', () => {
    const sessions = createElectronE2ESessionFixture({sessionName: () => `e2e-nav-history-${Date.now()}`});

    it('steps Back and Forward across bookmark jumps, menu accelerators, mouse side buttons, and overflow menu', async () => {
        const session = sessions.getSession();
        const {page} = session;
        const fixture = await createOutlinePageLabelFixturePdf(`nav-history-outline-${Date.now()}.pdf`, [
            fixtureBookmark('Chapter 1', 0),
            fixtureBookmark('Chapter 2', 1),
            fixtureBookmark('Chapter 4', 3),
        ]);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await waitForToolbarCurrentPage(page, 1);

        // At 900x672 baseline (L4), Back/Forward collapse into More tools so even long page labels never overflow.
        const baselineMetrics = await page.evaluate(() => {
            const toolbar = document.querySelector<HTMLElement>('#editor-global-toolbar-host .toolbar');
            const probe = document.querySelector<HTMLElement>('#editor-global-toolbar-host .toolbar-collapse-probe');
            return {
                width: toolbar?.getBoundingClientRect().width ?? 0,
                scrollWidth: toolbar?.scrollWidth ?? 0,
                tier: probe ? getComputedStyle(probe).getPropertyValue('--toolbar-collapse-tier').trim() : '',
            };
        });
        expect(
            baselineMetrics.scrollWidth <= Math.ceil(baselineMetrics.width) + 1,
            `toolbar overflow at 900px: ${JSON.stringify(baselineMetrics)}`,
        ).toBe(true);

        // At wide desktop width (1440px), inline Back/Forward buttons are visible and start disabled.
        await session.command('windowResize', [1440, 700]);
        await page.waitForFunction(() => window.innerWidth === 1440, {timeout: 10_000});
        expect(await getToolbarButtonState(page, 'Back')).toEqual({visible: true, disabled: true});
        expect(await getToolbarButtonState(page, 'Forward')).toEqual({visible: true, disabled: true});

        // Open bookmarks sidebar and jump to Chapter 2 -> Back enables immediately (even < 3 rows).
        await openDocumentSidebarTab(page, 'Bookmarks');
        await clickFoundAsUser(
            page,
            () =>
                Array.from(
                    document.querySelectorAll<HTMLElement>('.workspace-host[data-workspace-active="true"] .document-bookmark-item__row'),
                ).find((item) => (item.textContent ?? '').includes('Chapter 2')),
            null,
            {description: 'Chapter 2 outline item'},
        );
        await waitForToolbarCurrentPage(page, 2);
        await waitForToolbarButtonEnabled(page, 'Back', true);
        expect(await getToolbarButtonState(page, 'Forward')).toEqual({visible: true, disabled: true});

        // Jump immediately to Chapter 4 without waiting for settle debounce: both bookmark stops must be retained.
        await clickFoundAsUser(
            page,
            () =>
                Array.from(
                    document.querySelectorAll<HTMLElement>('.workspace-host[data-workspace-active="true"] .document-bookmark-item__row'),
                ).find((item) => (item.textContent ?? '').includes('Chapter 4')),
            null,
            {description: 'Chapter 4 outline item'},
        );
        await waitForToolbarCurrentPage(page, 4);

        // Hovering Back on desktop reveals its platform shortcut in the tooltip.
        const backCenter = await page.evaluate(() => {
            const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-label="Back"]'));
            const visible = buttons.find((button) => {
                const rect = button.getBoundingClientRect();
                return rect.width > 0 && rect.height > 0 && getComputedStyle(button).display !== 'none';
            });
            if (!visible) {
                return null;
            }
            const rect = visible.getBoundingClientRect();
            return {x: Math.round(rect.left + rect.width / 2), y: Math.round(rect.top + rect.height / 2)};
        });
        expect(backCenter, 'inline Back button must have a visible hover target').not.toBeNull();
        const expectedBackShortcut = process.platform === 'darwin' ? '\u2318[' : 'Alt+\u2190';
        await page.mouse.move(backCenter!.x, backCenter!.y);
        await page.waitForFunction(
            (expected: string) =>
                Array.from(document.querySelectorAll<HTMLElement>('.toolbar-tooltip-shortcut')).some(
                    (el) => el.textContent?.trim() === expected,
                ),
            {timeout: 10_000},
            expectedBackShortcut,
        );

        // Toolbar Back returns to page 2, then native View menu Back returns to page 1.
        await clickVisibleToolbarButton(page, 'Back');
        await waitForToolbarCurrentPage(page, 2);
        await waitForToolbarButtonEnabled(page, 'Forward', true);

        const menuBack = await activateMenuItemAsUser(page, {id: 'navigate-back'});
        expect(menuBack.activated).toBe(true);
        await waitForToolbarCurrentPage(page, 1);
        await waitForToolbarButtonEnabled(page, 'Back', false);

        // Native View menu Forward returns to page 2; mouse Forward side button returns to page 4.
        const menuForward = await activateMenuItemAsUser(page, {id: 'navigate-forward'});
        expect(menuForward.activated).toBe(true);
        await waitForToolbarCurrentPage(page, 2);

        await dispatchMouseSideButton(page, 'forward');
        await waitForToolbarCurrentPage(page, 4);
        await waitForToolbarButtonEnabled(page, 'Forward', false);

        // Mouse Back side button returns to page 2.
        await dispatchMouseSideButton(page, 'back');
        await waitForToolbarCurrentPage(page, 2);

        // At 1280px desktop width, Scan cleanup stays inline while Back/Forward collapse first.
        await session.command('windowResize', [1280, 700]);
        await page.waitForFunction(() => window.innerWidth === 1280, {timeout: 10_000});
        expect((await getToolbarButtonState(page, 'Scan cleanup')).visible).toBe(true);
        expect((await getToolbarButtonState(page, 'Back')).visible).toBe(false);

        // At baseline width (900px), Back/Forward remain usable inside More tools.
        await session.command('windowResize', [900, 672]);
        await page.waitForFunction(() => window.innerWidth === 900, {timeout: 10_000});
        expect((await getToolbarButtonState(page, 'Back')).visible).toBe(false);
        await clickVisibleToolbarButton(page, 'More tools');
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                    (item) => (item.textContent ?? '').trim() === 'Back',
                ),
            null,
            {description: 'Overflow Back item'},
        );
        await waitForToolbarCurrentPage(page, 1);
    });

    it('records settled big manual scrolls, keeps split pane history isolated, and remaps across page deletion', async () => {
        const session = sessions.getSession();
        const {page} = session;
        await session.command('windowResize', [1440, 700]);
        await page.waitForFunction(() => window.innerWidth === 1440, {timeout: 10_000});
        const fixture = await createMultiPageTextFixturePdf(`nav-history-scroll-split-${Date.now()}.pdf`, 16);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await waitForToolbarCurrentPage(page, 1);

        // Scroll across 4+ pages manually in a single wheel gesture and wait for Back to enable once settled.
        await wheelPdfViewportAndWaitForSettlement(page, 5400);
        await waitForToolbarButtonEnabled(page, 'Back', true);
        const scrolledPage = await page.evaluate(() => {
            const text = document.querySelector('#editor-global-toolbar-host .page-controls-current-primary')?.textContent?.trim();
            return Number.parseInt(text ?? '1', 10);
        });
        expect(scrolledPage).toBeGreaterThanOrEqual(4);

        await clickVisibleToolbarButton(page, 'Back');
        await waitForToolbarCurrentPage(page, 1);

        // Split into a second pane: the new pane starts with independent (empty) history.
        await splitActiveTabFromTabMenu(page, 'right');
        await waitForToolbarButtonEnabled(page, 'Back', false);
        await waitForToolbarButtonEnabled(page, 'Forward', false);

        // Jump via visible thumbnails 1 -> 2 -> 3 so both stops are recorded without sleeping, then delete page 2.
        await openDocumentSidebarTab(page, 'Pages');
        await clickFoundAsUser(page, () => document.querySelector<HTMLElement>('.editor-pane.is-active [data-thumbnail-page="2"]'), null, {
            description: 'Page 2 thumbnail',
        });
        await waitForToolbarCurrentPage(page, 2);
        await waitForToolbarButtonEnabled(page, 'Back', true);

        await clickFoundAsUser(page, () => document.querySelector<HTMLElement>('.editor-pane.is-active [data-thumbnail-page="3"]'), null, {
            description: 'Page 3 thumbnail',
        });
        await waitForToolbarCurrentPage(page, 3);
        await waitForToolbarButtonEnabled(page, 'Back', true);

        // Delete page 2: entry for page 2 is dropped, leaving page 1 on the Back stack, and Save keeps it.
        await requireWorkspaceCommand(page, 'handlePageDelete', [[2]]);
        await page.waitForFunction(
            () => document.querySelector('#editor-global-toolbar-host .page-controls-total')?.textContent?.trim() === '15',
            {timeout: 15_000},
        );
        await saveViaVisibleToolbar(page);
        await waitForToolbarButtonEnabled(page, 'Back', true);
        await clickVisibleToolbarButton(page, 'Back');
        await waitForToolbarCurrentPage(page, 1);

        // Switch back to the original pane: its Forward entry to scrolledPage is still intact.
        const firstPaneId = await page.evaluate(() => {
            const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane[data-editor-pane-id]'));
            return panes[0]?.dataset.editorPaneId ?? null;
        });
        expect(firstPaneId).not.toBeNull();
        await activatePaneByTab(page, firstPaneId!);
        await waitForToolbarButtonEnabled(page, 'Forward', true);
    });
});
