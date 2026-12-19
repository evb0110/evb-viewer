import type { Page } from 'puppeteer-core';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';

export async function setOcrLanguageSelected(page: Page, code: string, selected: boolean) {
    const row = `[role="dialog"] [data-language-code="${code}"]`;
    await clickAsUser(page, `${row} ${selected ? '[role="checkbox"]:enabled' : '.language-remove'}`);
    await page.waitForSelector(selected ? `${row}.language-selected` : `${row} [role="checkbox"][aria-checked="false"]`, {
        visible: true,
        timeout: 10_000,
    });
}
