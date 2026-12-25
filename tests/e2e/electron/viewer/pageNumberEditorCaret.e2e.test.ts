import { describe, expect, it } from 'vitest';
import { createPageLabelRangesFixturePdf } from '@tests/e2e/electron/helpers/fixtures';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { openPdfInApp, waitForPdfLoaded, waitForToolbarCurrentPage } from '@tests/e2e/electron/helpers/viewerCore';
import type { Page } from 'puppeteer-core';

describe('Electron E2E - page number editor caret', () => {
    const sessions = createElectronE2ESessionFixture({ sessionName: () => `e2e-page-editor-caret-${Date.now()}` });

    it('goes to the lowercase label a typed value names, not the uppercase label of the same letters', async () => {
        const { page } = sessions.getSession();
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
        // The toolbar shows the page before its text layer is drawn.
        await expect
            .poll(() => page.$eval('.page_container[data-page="14"]', (node) => node.textContent ?? ''), { timeout: 15_000 })
            .toContain('Page 14 sample text');
    });

    it('displays Roman, offset, and prefixed page labels without clipping or width jitter', async () => {
        const { page } = sessions.getSession();
        const fixture = await createPageLabelRangesFixturePdf(`page-label-no-clip-${Date.now()}.pdf`, 380, [
            {
                startPage: 1,
                style: 'D',
                startNumber: 1,
            },
            {
                startPage: 2,
                style: 'R',
                startNumber: 1,
            },
            {
                startPage: 12,
                style: 'D',
                startNumber: 1,
            },
        ]);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);

        await goToPageLabelViaToolbar(page, 'IX');
        await waitForToolbarCurrentPage(page, 10);
        const romanMetrics = await readToolbarPageFieldGeometry(page);
        expect(romanMetrics.primaryText).toBe('IX');
        expect(romanMetrics.secondaryText).toBe('(10)');
        expect(romanMetrics.totalText).toBe('380');
        expect(romanMetrics.clippedParts).toEqual([]);

        await goToPageLabelViaToolbar(page, '369');
        await waitForToolbarCurrentPage(page, 380);
        const offsetMetrics = await readToolbarPageFieldGeometry(page);
        expect(offsetMetrics.primaryText).toBe('369');
        expect(offsetMetrics.secondaryText).toBe('(380)');
        expect(offsetMetrics.clippedParts).toEqual([]);
        expect(Math.abs(offsetMetrics.displayWidth - romanMetrics.displayWidth)).toBeLessThanOrEqual(1);

        const display = await page.waitForSelector('#editor-global-toolbar-host .page-controls-display:not([disabled])', { visible: true });
        await clickAsUser(page, display!);
        await page.waitForSelector('#editor-global-toolbar-host .page-controls-inline-input', { visible: true });
        const editingWidth = await page.$eval(
            '#editor-global-toolbar-host .page-controls-display.is-editing',
            (node) => node.getBoundingClientRect().width,
        );
        expect(Math.abs(editingWidth - offsetMetrics.displayWidth)).toBeLessThanOrEqual(1);
        await page.keyboard.press('Escape');
        await page.waitForSelector('#editor-global-toolbar-host .page-controls-inline-input', { hidden: true });

        const prefixedFixture = await createPageLabelRangesFixturePdf(`page-label-prefixed-no-clip-${Date.now()}.pdf`, 20, [
            {
                startPage: 1,
                style: 'D',
                prefix: 'Appendix-',
                startNumber: 100,
            },
        ]);
        await openPdfInApp(page, prefixedFixture);
        await waitForPdfLoaded(page);
        await goToPageLabelViaToolbar(page, 'Appendix-119');
        await waitForToolbarCurrentPage(page, 20);
        const prefixedMetrics = await readToolbarPageFieldGeometry(page);
        expect(prefixedMetrics.primaryText).toBe('Appendix-119');
        expect(prefixedMetrics.secondaryText).toBe('(20)');
        expect(prefixedMetrics.totalText).toBe('20');
        expect(prefixedMetrics.clippedParts).toEqual([]);
    });
});

/** Reads toolbar page indicator text, outer width, and any clipped child parts. */
function readToolbarPageFieldGeometry(page: Page) {
    return page.evaluate(() => {
        const display = document.querySelector<HTMLElement>('#editor-global-toolbar-host .page-controls-display');
        if (!display) {
            throw new Error('Missing .page-controls-display in active toolbar');
        }
        const displayRect = display.getBoundingClientRect();
        const primary = display.querySelector<HTMLElement>('.page-controls-current-primary');
        const secondary = display.querySelector<HTMLElement>('.page-controls-current-secondary');
        const current = display.querySelector<HTMLElement>('.page-controls-current');
        const total = display.querySelector<HTMLElement>('.page-controls-total');
        const parts: Array<[string, HTMLElement | null]> = [
            ['display', display],
            ['current', current],
            ['primary', primary],
            ['secondary', secondary],
            ['total', total],
        ];
        const clippedParts: string[] = [];
        for (const [name, element] of parts) {
            if (!element) {
                continue;
            }
            const rect = element.getBoundingClientRect();
            const style = getComputedStyle(element);
            if (element.scrollWidth > element.clientWidth + 1) {
                clippedParts.push(`${name}:scroll(${element.scrollWidth}>${element.clientWidth})`);
            }
            if (name !== 'display' && (rect.left < displayRect.left - 1 || rect.right > displayRect.right + 1)) {
                clippedParts.push(
                    `${name}:bounds(${rect.left.toFixed(1)}..${rect.right.toFixed(1)} outside ${displayRect.left.toFixed(1)}..${displayRect.right.toFixed(1)})`,
                );
            }
            if (style.textOverflow === 'ellipsis' && style.overflowX === 'hidden') {
                clippedParts.push(`${name}:ellipsis`);
            }
        }
        return {
            displayWidth: displayRect.width,
            primaryText: primary?.textContent?.trim() ?? '',
            secondaryText: secondary?.textContent?.trim() ?? '',
            totalText: total?.textContent?.trim() ?? '',
            clippedParts,
        };
    });
}

/** Types a displayed page label into the toolbar page editor, as a person does. */
async function goToPageLabelViaToolbar(page: Page, label: string) {
    const display = await page.waitForSelector('#editor-global-toolbar-host .page-controls-display:not([disabled])', { visible: true });
    await clickAsUser(page, display!);
    await page.waitForSelector('#editor-global-toolbar-host .page-controls-inline-input', { visible: true });
    await clickAsUser(page, '#editor-global-toolbar-host .page-controls-inline-input', { count: 3 });
    await page.keyboard.type(label);
    await page.keyboard.press('Enter');
}
