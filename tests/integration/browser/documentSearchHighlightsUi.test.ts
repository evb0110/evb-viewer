import { resolve } from 'node:path';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import { pixelChanges } from '@scripts/visual-review/compare';
import { buildPdfWithUnsupportedText } from '@tests/helpers/pdfWithUnsupportedText';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    openPdfFromChooser,
} from './documentLifecycleTestHelpers';

async function searchFor(page: Page, term: string) {
    const searchInput = page.locator('.document-search-bar input:visible').first();
    if ((await searchInput.count()) === 0) {
        if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
            await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
        }
        await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', { hasText: 'Search' }).first().click();
    }
    await searchInput.fill(term);
    await searchInput.press('Enter');
}

describe('browser document lifecycle UI', () => {
    it('distinguishes the selected sidebar tab in forced colors after focus moves into search', async () => {
        const page = await lifecycle.browser.newPage({ forcedColors: 'active', viewport: { width: 1440, height: 900 } });
        try {
            await openPdfFromChooser(page, 'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf');
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            const tab = page.getByRole('tab', { name: 'Search', exact: true });
            const snapshot = () => tab.screenshot({ animations: 'disabled', scale: 'css' });
            const inactive = await snapshot();
            await searchFor(page, 'no-matches');
            await page.mouse.move(0, 0);
            await page.locator('.document-search-bar input:focus').waitFor();
            expect(await tab.getAttribute('aria-selected')).toBe('true');
            const selected = await snapshot();
            expect(pixelChanges(inactive, selected).pixels).toBeGreaterThan(0);
        } finally {
            await page.context().close();
        }
    });

    it('finds and highlights matches on either side of a page without a usable font encoding', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 900 } });
        try {
            const problems = collectConsoleProblems(page);
            await openPdfFromChooser(page, {
                name: 'partially-readable.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await buildPdfWithUnsupportedText()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible', timeout: 30_000 });
            await searchFor(page, 'readable');
            const hits = page.locator('.document-search-result:visible');
            await expect.poll(() => hits.count(), { timeout: 30_000 }).toBe(3);
            const notice = page.getByText('Some text could not be read. Search results may be incomplete.');
            await notice.waitFor({ state: 'visible' });
            for (const [label, number] of [
                ['Fifth', 5],
                ['Third', 3],
                ['First', 1],
            ] as const) {
                await hits.filter({ hasText: label }).click();
                await page.locator(`.page_container[data-page="${number}"] .pdf-word-box:visible`).first().waitFor();
            }
            await searchFor(page, 'Fifth');
            await expect.poll(() => hits.count()).toBe(1);
            await hits.first().click();
            await page.locator('.page_container[data-page="5"] .pdf-word-box--current:visible').first().waitFor();
            await page
                .locator('.page_container[data-page="5"] .text-layer')
                .getByText('Fifth readable page')
                .first()
                .waitFor({ state: 'attached' });
            await searchFor(page, 'Unknown encoding');
            await expect.poll(() => hits.count()).toBe(0);
            await notice.waitFor({ state: 'visible' });
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });

    // #937: identical lines down a page are separate search text, so each
    // copy is a result with its own box on the page.
    it('finds every copy of a line repeated down the page', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const pdfPage = pdf.addPage([612, 792]);
        for (let line = 0; line < 5; line += 1) {
            pdfPage.drawText('The quick brown fox jumps over the lazy dog near the old stone bridge.', {
                font,
                size: 12,
                x: 72,
                y: 700 - line * 40,
            });
        }
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            const consoleProblems = collectConsoleProblems(page);
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);

            const chooserPromise = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (
                await chooserPromise
            ).setFiles({
                name: 'repeated-lines.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });

            await searchFor(page, 'fox');
            await page.locator('.document-search-result:visible').first().click({ timeout: 30_000 });

            await expect
                .poll(
                    () =>
                        page.evaluate(() => ({
                            summary: document.querySelector('.document-search-results-header-summary')?.textContent?.trim() ?? '',
                            boxRows: new Set(
                                Array.from(document.querySelectorAll('.page_container .pdf-word-box'))
                                    .map((box) => box.getBoundingClientRect())
                                    .filter((rect) => rect.width > 0)
                                    .map((rect) => Math.round(rect.top)),
                            ).size,
                        })),
                    { timeout: 30_000 },
                )
                .toEqual({
                    summary: expect.stringMatching(/^5 results\b/u),
                    boxRows: 5,
                });
            expect(consoleProblems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });
});

// Browser OCR end to end: the pinned English model downloads from GitHub, the
// WebAssembly Tesseract reads the page and the searchable layer is written
// into the document, so the app's own search finds what it recognized.
it('recognizes a scanned page with browser OCR so search finds its words', async () => {
    try {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        const consoleProblems = collectConsoleProblems(page);
        await openPdfFromChooser(page, resolve(process.cwd(), 'tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf'));
        await page.locator('.page_container--rendered canvas').first().waitFor({
            state: 'visible',
            timeout: 30_000,
        });
        const searchInput = page.locator('.document-search-bar input:visible').first();
        await searchFor(page, 'survive');
        await expect
            .poll(() => page.locator('.document-search-results:visible').first().textContent(), { timeout: 30_000 })
            .toMatch(/No results/u);

        const toolbar = page.locator('.editor-global-toolbar-shell');
        const ocrButton = toolbar.getByRole('button', {
            name: 'OCR',
            exact: true,
        });
        if (await ocrButton.isVisible()) {
            await ocrButton.click();
        } else {
            await toolbar.getByRole('button', { name: 'More tools' }).first().click();
            await page
                .getByRole('menuitem', {
                    name: 'OCR',
                    exact: true,
                })
                .click();
        }
        const dialog = page.getByRole('dialog');
        await dialog
            .getByText(/^Current page/u)
            .first()
            .click();
        await dialog
            .getByRole('button', { name: /start OCR/u })
            .first()
            .click();
        await dialog.waitFor({ state: 'hidden' });
        await page.waitForFunction(
            () =>
                document.querySelector('.document-activity-row[data-activity-kind="ocr"]') === null &&
                document.body.innerText.includes('OCR complete'),
            undefined,
            { timeout: 120_000 },
        );

        // The same query again would step to its next result; start a new search.
        await searchInput.fill('');
        await searchFor(page, 'survive');
        await expect
            .poll(
                async () =>
                    Number(
                        /(\d+) results?/u.exec((await page.locator('.document-search-results:visible').first().textContent()) ?? '')?.[1] ??
                            0,
                    ),
                { timeout: 30_000 },
            )
            .toBeGreaterThanOrEqual(20);
        expect(consoleProblems).toEqual([]);
    } finally {
        await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
    }
});
