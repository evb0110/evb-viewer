import { describe, expect, it } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { copyProjectFixture } from '@tests/e2e/electron/helpers/fixtures';
import {
    clickVisibleToolbarButton,
    openPdfInApp,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';

const fixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-scan-cleanup-tab-restore-${Date.now()}` });

describe('scan cleanup tab restore', () => {
    it('keeps page 2 rotation and its customized dot after Done and reopen', async () => {
        const { page } = fixture.getSession();
        const source = copyProjectFixture('scans/reckendorf-1895-scan-2-pages.pdf', 'cleanup-done-page-overrides.pdf');
        await openPdfInApp(page, source);
        await waitForPdfLoaded(page);
        await clickVisibleToolbarButton(page, 'Clean up scan…');
        await page.waitForSelector('.scan-cleanup-surface', { visible: true });

        await page.waitForSelector('.scan-cleanup-surface[data-detection-status="completed"]', { timeout: 120_000 });
        await clickAsUser(
            page,
            '[data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="2"]) .scan-thumbnail-label-band',
        );
        await clickAsUser(page, '[data-settings-tab="pages"]');
        const rotation = '[role="radiogroup"][aria-label="Rotation"] [role="radio"][aria-label="90°"]';
        await clickAsUser(page, rotation);
        await page.waitForSelector(`${rotation}[aria-checked="true"]`);
        await page.waitForSelector(
            '[data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="2"]) .scan-thumbnail-customized',
            { visible: true },
        );
        await clickAsUser(page, '.scan-cleanup-toolbar-done');
        await page.waitForSelector('.scan-cleanup-surface', { hidden: true });
        await waitForViewerInteractive(page);

        await clickVisibleToolbarButton(page, 'Clean up scan…');
        await page.waitForSelector('.scan-cleanup-surface', { visible: true });
        await clickAsUser(
            page,
            '[data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="2"]) .scan-thumbnail-label-band',
        );
        await clickAsUser(page, '[data-settings-tab="pages"]');
        const restored = await page.evaluate(
            (selector: string) => ({
                rotation: document.querySelector(selector)?.getAttribute('aria-checked'),
                customized:
                    document
                        .querySelector<HTMLElement>(
                            '[data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="2"]) .scan-thumbnail-customized',
                        )
                        ?.checkVisibility() ?? false,
                otherPageCustomized:
                    document.querySelector(
                        '[data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="1"]) .scan-thumbnail-customized',
                    ) !== null,
            }),
            rotation,
        );
        console.log('Page 2 after Done and reopen:', JSON.stringify(restored));
        expect(restored).toEqual({
            rotation: 'true',
            customized: true,
            otherPageCustomized: false,
        });
    });
});
