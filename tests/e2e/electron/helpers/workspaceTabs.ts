import type { Page } from 'puppeteer-core';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';

/** Activates a pane by clicking its active tab, as a person does. */
export async function activatePaneByTab(page: Page, paneId: string, timeoutMs = 20_000) {
    await clickAsUser(page, `.editor-pane[data-editor-pane-id="${paneId}"] .tab.is-active[data-tab-id]`, { timeoutMs });
    await page.waitForFunction(
        (id: string) => document.querySelector<HTMLElement>('.editor-pane.is-active')?.dataset.editorPaneId === id,
        { timeout: timeoutMs },
        paneId,
    );
}
