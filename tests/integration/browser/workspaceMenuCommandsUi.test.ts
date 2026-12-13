import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { PDFDocument, PDFArray, PDFDict, PDFName, PDFString, PDFHexString } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import type { Page, Locator } from 'playwright';
import { lifecycle, collectConsoleProblems, openPdfFromChooser, settleActiveOpen } from './documentLifecycleTestHelpers';

// C11/C12 expectations are deliberately literal: the rendered reference and
// native browser clipboard are the public interfaces, not the shortcut registry.
// Evidence is kept only when a run asks for it.
const parityEvidenceDir = process.env.EVB_C11_C12_EVIDENCE_DIR ? resolve(process.env.EVB_C11_C12_EVIDENCE_DIR) : null;

async function parityScreenshot(page: Page, name: string) {
    if (parityEvidenceDir === null) {
        return;
    }
    mkdirSync(parityEvidenceDir, { recursive: true });
    await page.screenshot({
        path: resolve(parityEvidenceDir, `${name}.png`),
        fullPage: true,
    });
}

function parityMenuItem(page: Page, name: string) {
    return page.getByRole('menuitem').filter({ has: page.getByText(name, { exact: true }) });
}

async function openParityEditMenu(page: Page, keyboard = false) {
    const trigger = page.getByRole('button', {
        name: 'Menu',
        exact: true,
    });
    if (keyboard) {
        await trigger.press('Enter');
    } else {
        await trigger.click();
    }
    await page.getByRole('menu').first().waitFor();
    await parityScreenshot(page, 'c12-edit-menu');
    // The baseline must fail on the omission before testing the new behavior.
    for (const name of ['Cut', 'Copy', 'Paste', 'Select All']) {
        expect(await parityMenuItem(page, name).count(), `C12 Edit must expose ${name}`).toBe(1);
    }
}

async function parityEdit(page: Page, name: string, keyboard = false) {
    await openParityEditMenu(page, keyboard);
    const item = parityMenuItem(page, name);
    expect(await item.getAttribute('aria-disabled'), `${name} is enabled for the captured target`).not.toBe('true');
    if (keyboard) {
        // Traverse the real menu's roving focus, including disabled entries.
        const limit = (await page.getByRole('menuitem').count()) + 1;
        for (let step = 0; step < limit; step += 1) {
            if (await item.evaluate((element) => element.contains(document.activeElement))) {
                break;
            }
            await page.keyboard.press('ArrowDown');
        }
        expect(await item.evaluate((element) => element.contains(document.activeElement))).toBe(true);
        expect(await page.locator('[role="menuitem"][data-highlighted]').count()).toBe(1);
        await page.keyboard.press('Enter');
    } else {
        await item.click();
    }
    await page.getByRole('menu').first().waitFor({ state: 'hidden' });
}

async function selectParityTail(page: Page, field: Locator, count: number) {
    await field.press('ControlOrMeta+A');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.down('Shift');
    for (let index = 0; index < count; index += 1) {
        await page.keyboard.press('ArrowLeft');
    }
    await page.keyboard.up('Shift');
}

async function parityPdf() {
    const pdf = await PDFDocument.create();
    pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
    pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
    for (const text of ['C12 selectable PDF text', 'C12 second page']) {
        pdf.addPage([600, 800]).drawText(text, {
            x: 60,
            y: 720,
            size: 18,
        });
    }
    const buffer = Buffer.from(await pdf.save());
    if (parityEvidenceDir !== null) {
        mkdirSync(parityEvidenceDir, { recursive: true });
        writeFileSync(resolve(parityEvidenceDir, 'c12-fixture.pdf'), buffer);
        writeFileSync(
            resolve(parityEvidenceDir, 'environment.json'),
            JSON.stringify(
                {
                    fixtureSha256: createHash('sha256').update(buffer).digest('hex'),
                    browser: await lifecycle.browser.version(),
                    platform: process.platform,
                    node: process.version,
                },
                null,
                2,
            ),
        );
    }
    return {
        name: 'c12-edit.pdf',
        mimeType: 'application/pdf',
        buffer,
    };
}

describe('browser document lifecycle UI', () => {
    it('toggles Text Review from View and the toolbar without opening navigation or losing the draft', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 900 } });
        try {
            await openPdfFromChooser(page, await parityPdf());
            await settleActiveOpen(page);
            const review = page.getByRole('region', { name: 'Text Review' });
            const toggle = page.getByRole('button', { name: 'Text Review', exact: true });
            const sidebar = page.getByRole('button', { name: 'Toggle Sidebar', exact: true });
            const menuItem = page.getByRole('menuitemcheckbox', { name: 'Text Review' });
            async function openView() {
                await page.getByRole('button', { name: 'Menu', exact: true }).click();
                await page.getByRole('menuitem', { name: 'View', exact: true }).click();
            }
            await openView();
            await menuItem.click();
            const text = review.getByRole('textbox').first();
            const direction = review.getByRole('combobox', { name: 'Paragraph direction' });
            await text.waitFor();
            const reviewHighlightCount = () =>
                page.evaluate(() => (typeof CSS !== 'undefined' ? (CSS.highlights?.get('review-paragraph')?.size ?? 0) : 0));
            expect(await text.inputValue()).toContain('C12 selectable PDF text');
            expect(await sidebar.getAttribute('aria-pressed')).toBe('false');
            expect(await toggle.getAttribute('aria-pressed')).toBe('true');
            expect(await reviewHighlightCount()).toBe(0);
            expect(await direction.isDisabled()).toBe(true);

            // Focusing a paragraph highlights it in the PDF; non-interactive panel clicks,
            // PDF clicks, and Escape each clear the selection and highlight.
            await text.click();
            await expect.poll(reviewHighlightCount).toBe(1);
            expect(await direction.isDisabled()).toBe(false);

            // Interacting with header controls keeps the paragraph selected.
            await direction.click();
            await page.getByRole('option', { name: 'RTL', exact: true }).click();
            expect(await text.getAttribute('dir')).toBe('rtl');
            expect(await reviewHighlightCount()).toBe(1);

            // Clicking non-interactive header space clears selection and PDF highlight.
            await review.locator('header strong').click();
            await expect.poll(reviewHighlightCount).toBe(0);
            expect(await direction.isDisabled()).toBe(true);

            // Clicking in the PDF viewer clears selection and PDF highlight.
            await text.click();
            await expect.poll(reviewHighlightCount).toBe(1);
            await page.locator('.workspace-viewer-host').click({ position: { x: 24, y: 24 } });
            await expect.poll(reviewHighlightCount).toBe(0);

            // Pressing Escape inside the paragraph blurs it and clears the PDF highlight.
            await text.click();
            await expect.poll(reviewHighlightCount).toBe(1);
            await page.keyboard.press('Escape');
            await expect.poll(reviewHighlightCount).toBe(0);
            expect(await text.evaluate((element) => document.activeElement === element)).toBe(false);

            await text.fill('Edited paragraph');
            await toggle.click();
            await review.waitFor({ state: 'hidden' });
            await toggle.click();
            expect(await text.inputValue()).toBe('Edited paragraph');
            expect(await reviewHighlightCount()).toBe(0);
            await openView();
            expect(await menuItem.getAttribute('aria-checked')).toBe('true');
            await menuItem.click();
            await review.waitFor({ state: 'hidden' });
            expect(await toggle.getAttribute('aria-pressed')).toBe('false');
        } finally {
            await page.context().close();
        }
    });

    it('C12 Edit keeps a live inline text-box draft through pointer and keyboard menus and Save As', async () => {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1280,
                height: 900,
            },
            permissions: ['clipboard-read', 'clipboard-write'],
        });
        const problems = collectConsoleProblems(page);
        try {
            await openPdfFromChooser(page, await parityPdf());
            await settleActiveOpen(page);
            // Assert the omission before doing any new editing acceptance on base.
            await openParityEditMenu(page);
            await page.keyboard.press('Escape');
            await page.keyboard.press('Escape');
            await page.getByRole('menu').first().waitFor({ state: 'hidden' });
            await page
                .getByRole('button', {
                    name: 'Toggle Sidebar',
                    exact: true,
                })
                .click();
            await page
                .getByRole('tab', {
                    name: 'Annotations',
                    exact: true,
                })
                .click();
            await page.locator('.tool-button[data-tool="text"]').click();
            await page.locator('.workspace-host[data-workspace-active="true"] .page_container[data-page="1"]').click({
                position: {
                    x: 230,
                    y: 240,
                },
            });
            const editor = page.locator('.pdf-annotation-editor-text-box [contenteditable="true"]');
            await editor.waitFor();
            await page.keyboard.type('Draft Beta');
            await selectParityTail(page, editor, 4);
            await parityEdit(page, 'Copy');
            expect(await editor.isVisible()).toBe(true);
            expect(await editor.innerText()).toBe('Draft Beta');
            expect(await page.evaluate(() => navigator.clipboard.readText())).toBe('Beta');
            await parityEdit(page, 'Cut', true);
            expect(await editor.isVisible()).toBe(true);
            expect(await editor.innerText()).toBe('Draft ');
            await parityEdit(page, 'Paste');
            await expect.poll(() => editor.innerText()).toBe('Draft Beta');
            await parityEdit(page, 'Select All', true);
            await page.keyboard.type('Saved C12 edited text');
            expect(await editor.innerText()).toBe('Saved C12 edited text');
            await parityScreenshot(page, 'c12-inline-draft');
            await editor.press('ControlOrMeta+Enter');
            await editor.waitFor({ state: 'hidden' });
            const downloaded = page.waitForEvent('download');
            await page.keyboard.press('ControlOrMeta+Shift+S');
            const savedDirectory = mkdtempSync(resolve(tmpdir(), 'evb-c12-'));
            try {
                const savedPath = resolve(savedDirectory, 'c12-edited.pdf');
                await (await downloaded).saveAs(savedPath);
                const saved = await PDFDocument.load(readFileSync(savedPath));
                expect(saved.getPageCount()).toBe(2);
                const annots = saved.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray);
                expect(
                    Array.from({ length: annots.size() }, (_, index) =>
                        annots.lookup(index, PDFDict).lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText(),
                    ),
                ).toContain('Saved C12 edited text');
                const reopened = await lifecycle.browser.newPage();
                try {
                    await openPdfFromChooser(reopened, savedPath);
                    await settleActiveOpen(reopened);
                    expect(await reopened.locator('.pdf-annotation-editor-text-box').getAttribute('aria-label')).toBe(
                        'Saved C12 edited text',
                    );
                } finally {
                    await reopened.context().close();
                }
            } finally {
                rmSync(savedDirectory, {
                    recursive: true,
                    force: true,
                });
            }
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });
});
