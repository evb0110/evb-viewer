import {describe, expect, it} from 'vitest';
import {createPageLabelRangesFixturePdf} from '@tests/e2e/electron/helpers/fixtures';
import {clickAsUser} from '@tests/e2e/electron/helpers/userInput';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {openPdfInApp, waitForPdfLoaded, waitForToolbarCurrentPage} from '@tests/e2e/electron/helpers/viewerCore';
import type {Page} from 'puppeteer-core';

describe('Electron E2E - page number editor caret', () => {
    const sessions = createElectronE2ESessionFixture({sessionName: () => `e2e-page-editor-caret-${Date.now()}`});

    it('goes to the lowercase label a typed value names, not the uppercase label of the same letters', async () => {
        const {page} = sessions.getSession();
        const fixture = await createPageLabelRangesFixturePdf(`page-label-case-${Date.now()}.pdf`, 20, [
            {
                startPage: 1,
                style: 'R',
                startNumber: 1,
            },
            {
                startPage: 11,
                style: 'r',
                startNumber: 1,
            },
        ]);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        // Page 4 shows "IV" in the uppercase segment; page 14 shows "iv" in the lowercase one.
        await goToPageLabelViaToolbar(page, 'iv');
        await waitForToolbarCurrentPage(page, 14);
        expect(await page.$eval('.page_container[data-page="14"]', (node) => node.textContent ?? '')).toContain('Page 14 sample text');
    }, 90_000);
});

/** Types a displayed page label into the toolbar page editor, as a person does. */
async function goToPageLabelViaToolbar(page: Page, label: string) {
    const display = await page.waitForSelector('#editor-global-toolbar-host .page-controls-display:not([disabled])', {visible: true});
    await clickAsUser(page, display!);
    await page.waitForSelector('#editor-global-toolbar-host .page-controls-inline-input', {visible: true});
    await clickAsUser(page, '#editor-global-toolbar-host .page-controls-inline-input', {count: 3});
    await page.keyboard.type(label);
    await page.keyboard.press('Enter');
}
