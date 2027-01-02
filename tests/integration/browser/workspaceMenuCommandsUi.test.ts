import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { PDFDocument, PDFArray, PDFDict, PDFName, PDFString, PDFHexString } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import type { Page, Locator } from 'playwright';
import { openBrowserViewer } from './browserViewer';
import {
    lifecycle,
    collectConsoleProblems,
    openPdfFromChooser,
    setViewportSizeAndSettle,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';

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
        name: 'Edit',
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
    it('keeps document commands reachable across wide, narrow and compact toolbars', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 900 } });
        const button = (name: string) => page.getByRole('button', { name, exact: true });
        const menu = page.getByRole('menu').first();
        const problems = collectConsoleProblems(page);
        try {
            await openBrowserViewer(page, lifecycle.origin);
            await button('File').waitFor();
            for (const name of ['Edit', 'Pages', 'View', 'Help']) {
                expect(await button(name).isVisible(), `${name} on Start`).toBe(true);
            }
            await button('View').click();
            await parityMenuItem(page, 'Zoom In').waitFor();
            for (const name of ['Continuous Scroll', 'Single Page', 'Facing Pages', 'Facing (First Page Single)']) {
                const entry = page.getByRole('menuitemcheckbox', { name, exact: true });
                expect(await entry.count(), `${name} visible on Start`).toBe(1);
                expect(await entry.getAttribute('aria-disabled'), `${name} disabled on Start`).toBe('true');
                expect(await entry.getAttribute('aria-checked'), `${name} unchecked on Start`).toBe('false');
            }
            for (const name of ['Rotate View Clockwise', 'Rotate View Counterclockwise']) {
                const entry = parityMenuItem(page, name);
                expect(await entry.count(), `${name} visible on Start`).toBe(1);
                expect(await entry.getAttribute('aria-disabled'), `${name} disabled on Start`).toBe('true');
            }
            await page.keyboard.press('Escape');
            await menu.waitFor({ state: 'hidden' });
            await button('File').click();
            await parityMenuItem(page, 'Open File…').waitFor();
            expect(await parityMenuItem(page, 'Export Word document…').getAttribute('aria-disabled')).toBe('true');
            const [chooser] = await Promise.all([page.waitForEvent('filechooser'), parityMenuItem(page, 'Open File…').click()]);
            await chooser.setFiles(await parityPdf());
            await settleActiveOpen(page);
            for (const name of ['Undo', 'Redo', 'Back', 'Forward']) {
                expect(await button(name).isVisible(), `empty history button ${name}`).toBe(true);
                expect(await button(name).isDisabled(), `empty history button ${name}`).toBe(true);
            }
            await button('Find…').click();
            await page.locator('.document-search-bar input:focus').waitFor();
            await button('Toggle Sidebar').click();
            await button('Annotate').click();
            await page.getByRole('menuitemcheckbox', { name: 'Draw', exact: true }).click();
            await page.locator('[data-placement-tool="draw"]').first().waitFor();
            expect(await button('Text Select').getAttribute('aria-pressed')).toBe('false');
            await button('Text Select').click();
            await expect.poll(() => button('Text Select').getAttribute('aria-pressed')).toBe('true');
            for (const width of [1440, 1180, 1024, 780, 390, 360, 320]) {
                await setViewportSizeAndSettle(page, { width, height: 900 });
                const wide = width >= 1024;
                const more = button('More tools');
                await more.waitFor();
                const toolbar = page.locator('.editor-global-toolbar-shell');
                expect(
                    await toolbar.evaluate((el) => el.scrollWidth - el.clientWidth),
                    `toolbar overflow at ${width}px`,
                ).toBeLessThanOrEqual(1);
                if (wide) {
                    for (const name of ['File', 'Edit', 'Pages', 'View', 'Help', 'Annotate', 'Scan & OCR']) {
                        expect(await button(name).isVisible(), `${name} at ${width}px`).toBe(true);
                    }
                    await button('File').click();
                    await parityMenuItem(page, 'Export Word document…').waitFor();
                    expect(await parityMenuItem(page, 'Export images or TIFF').count()).toBe(1);
                    expect(await parityMenuItem(page, 'PDF maintenance').count()).toBe(1);
                    expect(await parityMenuItem(page, 'Crop Pages').count()).toBe(0);
                    await page.keyboard.press('Escape');
                    await menu.waitFor({ state: 'hidden' });
                    await button('Scan & OCR').click();
                    await parityMenuItem(page, 'Recognize text (OCR)…').waitFor();
                    expect(await parityMenuItem(page, 'Clean up scan…').count()).toBe(1);
                    expect(await parityMenuItem(page, 'Export Word document…').count()).toBe(0);
                    expect(await parityMenuItem(page, 'Crop Pages').count()).toBe(0);
                    await page.keyboard.press('Escape');
                    await menu.waitFor({ state: 'hidden' });
                } else {
                    expect(await button('Menu').isVisible()).toBe(true);
                    expect(await button('Scan & OCR').isVisible()).toBe(false);
                }
                await more.click();
                const search = page.getByRole('textbox', { name: 'Search tools', exact: true });
                await search.waitFor();
                if (wide) {
                    expect(
                        await page.getByRole('menu', { name: 'More tools' }).evaluate((el) => el.scrollHeight - el.clientHeight),
                        `all command groups in view at ${width}px`,
                    ).toBeLessThanOrEqual(1);
                }
                await search.fill('OCR');
                await search.press('Enter');
                const recognition = parityMenuItem(page, 'Recognize text (OCR)…');
                await expect.poll(() => recognition.evaluate((el) => el === document.activeElement)).toBe(true);
                await page.keyboard.press('Escape');
                await expect.poll(() => search.inputValue()).toBe('');
                for (const [term, name] of [
                    ['Word', 'Export Word document…'],
                    ['DOCX', 'Export Word document…'],
                    ['Find', 'Find…'],
                    ['make searchable', 'Recognize text (OCR)…'],
                    ['crop', 'Crop Pages'],
                    ['paste image', 'Paste Image from Clipboard'],
                ] as const) {
                    await search.fill(term);
                    await parityMenuItem(page, name).waitFor();
                    expect(await page.getByRole('menuitem').count(), `search for ${term} at ${width}px`).toBe(1);
                }
                await search.press('Escape');
                await expect.poll(() => search.inputValue()).toBe('');
                await page.keyboard.press('Escape');
                await menu.waitFor({ state: 'hidden' });
            }
            await setViewportSizeAndSettle(page, { width: 1180, height: 900 });
            await button('Pages').click();
            await parityMenuItem(page, 'Crop Pages').waitFor();
            await parityMenuItem(page, 'Number Pages').click();
            const range = page.locator('#page-label-range-input');
            await range.waitFor();
            await expect.poll(() => range.evaluate((element) => element === document.activeElement)).toBe(true);
            expect(await button('Number Pages').getAttribute('aria-expanded')).toBe('true');
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });

    it('keeps unavailable View and More tools entries disabled on DjVu', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 900 } });
        const button = (name: string) => page.getByRole('button', { name, exact: true });
        const problems = collectConsoleProblems(page);
        try {
            await openBrowserViewer(page, lifecycle.origin);
            const [chooser] = await Promise.all([page.waitForEvent('filechooser'), button('Open File').first().click()]);
            await chooser.setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu'));
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor({ state: 'visible', timeout: 60_000 });
            await settleActiveOpen(page);

            await button('View').click();
            await parityMenuItem(page, 'Zoom In').waitFor();
            for (const name of ['Single Page', 'Facing Pages', 'Facing (First Page Single)']) {
                const entry = page.getByRole('menuitemcheckbox', { name, exact: true });
                expect(await entry.count(), `${name} visible on DjVu`).toBe(1);
                expect(await entry.getAttribute('aria-disabled'), `${name} disabled on DjVu`).toBe('true');
            }
            for (const name of ['Rotate View Clockwise', 'Rotate View Counterclockwise']) {
                const entry = parityMenuItem(page, name);
                expect(await entry.count(), `${name} visible on DjVu`).toBe(1);
                expect(await entry.getAttribute('aria-disabled'), `${name} disabled on DjVu`).toBe('true');
            }
            await page.keyboard.press('Escape');

            for (const viewport of [
                { width: 1440, height: 900 },
                { width: 780, height: 900 },
                { width: 360, height: 786 },
            ]) {
                await setViewportSizeAndSettle(page, viewport);
                await button('More tools').click();
                const sheet = page.getByRole('menu', { name: 'More tools', exact: true });
                await sheet.waitFor();
                const sheetMetrics = await sheet.evaluate((el) => {
                    const rect = el.getBoundingClientRect();
                    return {
                        bottom: rect.bottom,
                        viewportHeight: window.innerHeight,
                        scrollable: el.scrollHeight <= el.clientHeight + 1 || ['auto', 'scroll'].includes(getComputedStyle(el).overflowY),
                    };
                });
                expect(sheetMetrics.bottom).toBeLessThanOrEqual(sheetMetrics.viewportHeight + 1);
                expect(sheetMetrics.scrollable).toBe(true);

                await sheet.getByRole('menuitem', { name: 'File', exact: true }).click();
                const fileSheet = page.getByRole('menu', { name: 'File', exact: true });
                await fileSheet.waitFor();
                for (const name of ['Repair PDF and Save', 'Optimize PDF…']) {
                    const entry = fileSheet.getByRole('menuitem', { name, exact: true });
                    expect(await entry.count(), `${name} visible in More tools -> File at ${viewport.width}px`).toBe(1);
                    expect(await entry.getAttribute('aria-disabled'), `${name} disabled at ${viewport.width}px`).toBe('true');
                    expect(await entry.isDisabled(), `${name} button disabled at ${viewport.width}px`).toBe(true);
                }
                await page.keyboard.press('Escape');
                await sheet.waitFor();
                await page.keyboard.press('Escape');
                await sheet.waitFor({ state: 'hidden' });
            }
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });

    it('toggles Text Review from Scan & OCR and the searchable tools directory without opening navigation or losing the draft', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 900 } });
        try {
            await openPdfFromChooser(page, await parityPdf());
            await settleActiveOpen(page);
            const review = page.getByRole('region', { name: 'Text Review' });
            const toggle = page.getByRole('button', { name: 'Scan & OCR', exact: true });
            const sidebar = page.getByRole('button', { name: 'Toggle Sidebar', exact: true });
            const menuItem = page.getByRole('menuitemcheckbox', { name: 'Review text' });
            async function openDirectory() {
                await page.getByRole('button', { name: 'More tools', exact: true }).click();
                await page.getByRole('textbox', { name: 'Search tools' }).fill('review text');
            }
            await toggle.click();
            await menuItem.click();
            const text = review.getByRole('textbox').first();
            const direction = review.getByRole('combobox', { name: 'Paragraph direction' });
            await text.waitFor();
            const reviewHighlightCount = () =>
                page.evaluate(() => (typeof CSS !== 'undefined' ? (CSS.highlights?.get('review-paragraph')?.size ?? 0) : 0));
            expect(await text.inputValue()).toContain('C12 selectable PDF text');
            expect(await sidebar.getAttribute('aria-pressed')).toBe('false');
            await expect.poll(() => toggle.getAttribute('class')).toContain('is-active');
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
            await review.getByRole('heading', { name: 'Text Review', exact: true }).click();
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
            await openDirectory();
            expect(await menuItem.getAttribute('aria-checked')).toBe('true');
            await menuItem.click();
            await review.waitFor({ state: 'hidden' });
            await openDirectory();
            expect(await menuItem.getAttribute('aria-checked')).toBe('false');
            await menuItem.click();
            expect(await text.inputValue()).toBe('Edited paragraph');
            expect(await reviewHighlightCount()).toBe(0);
            await toggle.click();
            expect(await menuItem.getAttribute('aria-checked')).toBe('true');
            await menuItem.click();
            await review.waitFor({ state: 'hidden' });
            await toggle.click();
            expect(await menuItem.getAttribute('aria-checked')).toBe('false');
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
