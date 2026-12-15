import { PDFDocument } from 'pdf-lib';
import { expect, it } from 'vitest';
import { lifecycle, openPdfFromChooser, settleActiveOpen } from './documentLifecycleTestHelpers';

it('equalizes mixed-width pages from the compact View menu and shares the desktop zoom preference', async () => {
    const page = await lifecycle.browser.newPage({
        hasTouch: true,
        isMobile: true,
        viewport: { width: 390, height: 844 },
        reducedMotion: 'reduce',
    });
    try {
        const pdf = await PDFDocument.create();
        for (const width of [600, 300]) {
            pdf.addPage([width, 330]).drawText('Page width ' + width, { x: 36, y: 150 });
        }
        await openPdfFromChooser(page, { name: 'page-widths.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const ratio = () =>
            page
                .locator('.page_container[data-page]')
                .evaluateAll(([first, second]) =>
                    first && second ? first.getBoundingClientRect().width / second.getBoundingClientRect().width : null,
                );
        await expect.poll(ratio).toBeCloseTo(2, 1);

        // A phone keeps view commands one level down in More tools, under View.
        const openView = async () => {
            await page.getByRole('button', { name: 'More tools' }).tap();
            await page.getByRole('menuitem', { name: 'View', exact: true }).tap();
            await page.getByRole('dialog', { name: 'View', exact: true }).waitFor();
        };
        const toggle = page.getByRole('menuitemcheckbox', { name: 'Equalize page widths', exact: true });
        await openView();
        expect(await toggle.getAttribute('aria-checked')).toBe('false');
        await toggle.tap({ timeout: 5_000 });
        await expect.poll(ratio).toBeCloseTo(1, 2);
        await openView();
        await toggle.locator('.overflow-menu-check').waitFor();
        expect(await toggle.getAttribute('aria-checked')).toBe('true');
        await toggle.tap();
        await expect.poll(ratio).toBeCloseTo(2, 1);

        await page.getByRole('button', { name: 'More tools' }).tap();
        const search = page.getByRole('textbox', { name: 'Search tools' });
        await search.fill('equalize');
        await toggle.tap();
        await expect.poll(ratio).toBeCloseTo(1, 2);
        await page.setViewportSize({ width: 1440, height: 900 });
        await page.locator('.zoom-controls-display').click();
        const desktopToggle = page.getByRole('button', { name: 'Equalize page widths', exact: true });
        expect(await desktopToggle.getAttribute('aria-pressed')).toBe('true');
        await desktopToggle.click();
        await expect.poll(ratio).toBeCloseTo(2, 1);
    } finally {
        await page.close();
    }
});
