import { PDFDocument } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import { addNote, collectConsoleProblems, lifecycle, noteTexts, openSidebarTab, readDownloadBytes } from './documentLifecycleTestHelpers';
import { openReadingBook } from './documentReadingTestHelpers';
import { openBrowserViewer } from './browserViewer';

const panes = (page: Page) => page.locator('[data-editor-pane-slot]');
const activePane = (page: Page) => page.locator('.editor-pane.is-active');
const tabLabels = (page: Page) =>
    page.locator('[data-editor-pane-slot] .tab-label').evaluateAll((nodes) => nodes.map((node) => node.textContent?.trim()));

async function split(page: Page, direction: 'Split Down' | 'Split Right' | 'Split Left', content: string) {
    await activePane(page).locator('[data-pane-split]').click();
    await page.locator(`.pane-split-menu [aria-label="${direction}"]`).click();
    await page.locator(content).click();
}

async function newTab(page: Page) {
    await page.locator('.tab-new:visible').first().click();
}

describe('workspace panes', () => {
    it('moves a tab below, shows one pane alone and back, and joins both documents again', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 1000 } });
        const problems = collectConsoleProblems(page);
        try {
            await openBrowserViewer(page, lifecycle.origin);
            await openReadingBook(page, 'Waves', 'Waves.pdf');
            await newTab(page);
            await openReadingBook(page, 'Tables', 'Tables.pdf');
            await split(page, 'Split Down', '[data-split-move]');
            await expect.poll(() => panes(page).count()).toBe(2);
            const boxes = await Promise.all([0, 1].map((index) => panes(page).nth(index).boundingBox()));
            expect(boxes[1]!.y).toBeGreaterThan(boxes[0]!.y + 100);
            expect((await tabLabels(page)).sort()).toEqual(['Tables.pdf', 'Waves.pdf']);

            const activeTab = activePane(page).locator('.tab.is-active');
            const label = await activeTab.locator('.tab-label').textContent();
            await activeTab.dblclick();
            await expect.poll(() => panes(page).count()).toBe(1);
            expect(await tabLabels(page)).toEqual([label?.trim()]);
            await activeTab.dblclick();
            await expect.poll(() => panes(page).count()).toBe(2);

            await activePane(page).locator('[data-pane-split]').click();
            await page.locator('[data-join-panes]').click();
            await expect.poll(() => panes(page).count()).toBe(1);
            expect((await tabLabels(page)).sort()).toEqual(['Tables.pdf', 'Waves.pdf']);
            expect(problems).toEqual([]);
        } finally {
            await page.close();
        }
    });

    it('drops a tab at the edge to show the document twice, and Escape cancels the drop', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 1000 }, acceptDownloads: true });
        const problems = collectConsoleProblems(page);
        try {
            await openBrowserViewer(page, lifecycle.origin);
            await openReadingBook(page, 'Shared', 'Shared.pdf');
            const dragToRightEdge = async () => {
                const tab = (await page.locator('.tab.is-active').boundingBox())!;
                const content = (await activePane(page).locator('.editor-pane-content').boundingBox())!;
                await page.mouse.move(tab.x + tab.width / 2, tab.y + tab.height / 2);
                await page.mouse.down();
                await page.mouse.move(content.x + content.width - 30, content.y + content.height / 2, { steps: 8 });
                await page.locator('[data-split-preview="right"]').waitFor();
            };
            await dragToRightEdge();
            await page.keyboard.press('Escape');
            await page.locator('[data-split-preview]').waitFor({ state: 'hidden' });
            await page.mouse.up();
            expect(await panes(page).count()).toBe(1);

            await dragToRightEdge();
            await page.mouse.up();
            await expect.poll(() => tabLabels(page)).toEqual(['Shared.pdf', 'Shared.pdf']);

            // Both views are one document: the note, the unsaved mark and the save are shared.
            await expect.poll(() => page.locator('.page_container--rendered[data-page="1"]').count()).toBe(2);
            await panes(page).first().locator('.tab.is-active').click();
            await addNote(page, 'Seen in both views', { x: 120, y: 200 });
            const notes = page.locator('.pdf-annotation-editor-layer [data-annotation-kind="note"]');
            await expect.poll(() => notes.count()).toBe(2);
            await expect.poll(() => page.locator('.tab.is-dirty').count()).toBe(2);
            const [download] = await Promise.all([
                page.waitForEvent('download'),
                page.locator('.save-split-primary:visible').first().click(),
            ]);
            expect(noteTexts(await PDFDocument.load(await readDownloadBytes(download)), '/Text')).toEqual(new Set(['Seen in both views']));
            await expect.poll(() => page.locator('.tab.is-dirty').count()).toBe(0);
            expect(problems).toEqual([]);
        } finally {
            await page.close();
        }
    });

    it('opens a whiteboard on the left, draws on it and adds a page', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 1000 } });
        const problems = collectConsoleProblems(page);
        try {
            await openBrowserViewer(page, lifecycle.origin);
            await openReadingBook(page, 'Tables', 'Tables.pdf');
            await split(page, 'Split Left', '[data-split-board]');
            await expect.poll(() => tabLabels(page), { timeout: 20_000 }).toEqual([expect.stringMatching(/^Whiteboard/u), 'Tables.pdf']);

            const layer = activePane(page).locator(
                '.page_container[data-page="1"] .pdf-annotation-editor-layer[data-pdf-annotation-editor-ready="true"]',
            );
            await layer.waitFor({ timeout: 20_000 });
            const strokes = layer.locator('g[data-annotation-kind="shape"][data-annotation-id]');
            for (const [index, height] of [0.3, 0.5].entries()) {
                const box = (await layer.boundingBox())!;
                await page.mouse.move(box.x + box.width * 0.2, box.y + box.height * height);
                await page.mouse.down();
                await page.mouse.move(box.x + box.width * 0.7, box.y + box.height * height + 20, { steps: 10 });
                await page.mouse.up();
                await expect.poll(() => strokes.count()).toBe(index + 1);
            }
            await openSidebarTab(page, /annotations/iu);
            await page.locator('[data-testid="annotation-whiteboard-add-page"]:visible').click();
            await activePane(page).locator('.page_container[data-page="2"]').waitFor({ state: 'attached' });
            expect(await strokes.count()).toBe(2);
            expect(problems).toEqual([]);
        } finally {
            await page.close();
        }
    });
});
