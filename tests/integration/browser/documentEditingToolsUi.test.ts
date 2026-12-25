import { PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFNumber, PDFString } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import {
    collectConsoleProblems,
    lifecycle,
    openPdfFromChooser,
    openSidebarTab,
    readDownloadBytes,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';
import { createReadingBook, readReadingView } from './documentReadingTestHelpers';

const EDITOR_LAYER = '.page_container[data-page="1"] .pdf-annotation-editor-layer';

const SHAPES = [
    { tool: 'draw', subtype: '/Ink' },
    { tool: 'rectangle', subtype: '/Square' },
    { tool: 'circle', subtype: '/Circle' },
    { tool: 'line', subtype: '/Line' },
    { tool: 'arrow', subtype: '/Line' },
] as const;

const MARKUPS = [
    { tool: 'highlight', subtype: '/Highlight' },
    { tool: 'underline', subtype: '/Underline' },
    { tool: 'strikethrough', subtype: '/StrikeOut' },
    { tool: 'squiggly', subtype: '/Squiggly' },
] as const;

async function openPdf(page: Page, name: string, buffer: Buffer) {
    await openPdfFromChooser(page, { name, mimeType: 'application/pdf', buffer });
    await settleActiveOpen(page);
}

async function save(page: Page) {
    const [download] = await Promise.all([
        page.waitForEvent('download', { timeout: 30_000 }),
        page.locator('.save-split-primary:visible').first().click(),
    ]);
    return readDownloadBytes(download);
}

function toolbarButton(page: Page, name: string) {
    return page.locator('#editor-global-toolbar-host').getByRole('button', { name: new RegExp(`^${name}( \\(|$)`, 'u') });
}

async function goToPage(page: Page, label: string) {
    await page.locator('#editor-global-toolbar-host .page-controls-display').click();
    const input = page.locator('#editor-global-toolbar-host .page-controls-inline-input');
    await input.fill(label);
    await input.press('Enter');
    await input.waitFor({ state: 'hidden' });
}

async function annotationSubtypes(bytes: Uint8Array) {
    const document = await PDFDocument.load(bytes);
    const annotations = document.getPage(0).node.lookupMaybe(PDFName.of('Annots'), PDFArray);
    return Array.from({ length: annotations?.size() ?? 0 }, (_, index) =>
        annotations!.lookup(index, PDFDict).lookup(PDFName.of('Subtype'), PDFName).toString(),
    )
        .filter((subtype) => subtype !== '/Popup')
        .sort();
}

/** The page's outline titles with the page each one opens. */
function outline(document: PDFDocument) {
    const entries: { title: string; page: number }[] = [];
    let item = document.catalog.lookup(PDFName.of('Outlines'), PDFDict).lookupMaybe(PDFName.of('First'), PDFDict);
    while (item) {
        const target = item.lookup(PDFName.of('Dest'), PDFArray).get(0);
        entries.push({
            title: item.lookup(PDFName.of('Title'), PDFString, PDFHexString).decodeText(),
            page: document.getPages().findIndex((candidate) => candidate.ref === target) + 1,
        });
        item = item.lookupMaybe(PDFName.of('Next'), PDFDict);
    }
    return entries;
}

describe('document editing tools', () => {
    it('draws every shape and marks text, undoes and redoes the last one, and keeps all of them in the saved file', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 1000 }, acceptDownloads: true });
        const problems = collectConsoleProblems(page);
        try {
            const pdf = await PDFDocument.create();
            const sheet = pdf.addPage([500, 640]);
            MARKUPS.forEach(({ tool }, index) => sheet.drawText(`Text for ${tool}`, { x: 40, y: 580 - index * 30, size: 18 }));
            await openPdf(page, 'tools.pdf', Buffer.from(await pdf.save()));
            await openSidebarTab(page, /annotations|notes/iu);
            const tool = (name: string) => page.locator(`.notes-panel .tool-button[data-tool="${name}"]`);
            const entities = page.locator(`${EDITOR_LAYER} .pdf-annotation-editor-entity`);

            for (const [index, { tool: name }] of MARKUPS.entries()) {
                await tool(name).click();
                const box = (await page
                    .locator('.page_container[data-page="1"] .text-layer span', { hasText: `Text for ${name}` })
                    .boundingBox())!;
                await page.mouse.move(box.x + 1, box.y + box.height / 2);
                await page.mouse.down();
                await page.mouse.move(box.x + box.width - 1, box.y + box.height / 2, { steps: 8 });
                await page.mouse.up();
                await expect.poll(() => entities.count(), { message: name }).toBe(index + 1);
            }
            for (const [index, { tool: name }] of SHAPES.entries()) {
                await tool(name).click();
                const layer = (await page.locator(EDITOR_LAYER).boundingBox())!;
                const x = layer.x + layer.width * (0.08 + index * 0.18);
                const y = layer.y + layer.height * 0.4;
                await page.mouse.move(x, y);
                await page.mouse.down();
                await page.mouse.move(x + layer.width * 0.12, y + layer.height * 0.1, { steps: 6 });
                await page.mouse.up();
                await expect.poll(() => entities.count(), { message: name }).toBe(MARKUPS.length + index + 1);
            }

            const all = MARKUPS.length + SHAPES.length;
            await toolbarButton(page, 'Undo').click();
            await expect.poll(() => entities.count()).toBe(all - 1);
            await toolbarButton(page, 'Redo').click();
            await expect.poll(() => entities.count()).toBe(all);

            const saved = await save(page);
            expect(await annotationSubtypes(saved)).toEqual([...MARKUPS, ...SHAPES].map(({ subtype }) => subtype).sort());

            await openPdf(page, 'tools-reopened.pdf', saved);
            await expect.poll(() => entities.count(), { timeout: 20_000 }).toBe(all);
            expect(problems).toEqual([]);
        } finally {
            await page.close();
        }
    });

    it('renames one bookmark and leaves the targets of all bookmarks alone', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 900 }, acceptDownloads: true });
        const problems = collectConsoleProblems(page);
        try {
            const pdf = await PDFDocument.load((await createReadingBook('Book', 'outline.pdf')).buffer);
            const outlines = pdf.context.nextRef();
            const refs = [pdf.context.nextRef(), pdf.context.nextRef()];
            [
                { title: 'Opening', page: 1 },
                { title: 'Middle', page: 4 },
            ].forEach(({ title, page: target }, index) =>
                pdf.context.assign(
                    refs[index]!,
                    pdf.context.obj({
                        Title: PDFString.of(title),
                        Parent: outlines,
                        Dest: [pdf.getPage(target - 1).ref, 'Fit'],
                        ...(index === 0 ? { Next: refs[1]! } : { Prev: refs[0]! }),
                    }),
                ),
            );
            pdf.context.assign(outlines, pdf.context.obj({ Type: 'Outlines', First: refs[0]!, Last: refs[1]!, Count: 2 }));
            pdf.catalog.set(PDFName.of('Outlines'), outlines);
            await openPdf(page, 'outline.pdf', Buffer.from(await pdf.save()));
            await openSidebarTab(page, /bookmarks/iu);

            const row = (title: string) =>
                page
                    .locator('.pdf-bookmark-item-row, .document-bookmark-item__row')
                    .filter({ hasText: new RegExp(`^\\s*${title}\\s*$`, 'u') });
            await row('Middle').click();
            await expect.poll(async () => (await readReadingView(page)).visibleText).toBe('Book page 4');

            await page.locator('.document-bookmarks-toolbar__actions button').first().click();
            await row('Middle').click({ button: 'right' });
            await page.locator('.bookmarks-context-menu .pdf-context-menu__action').first().click();
            await page.locator('.pdf-bookmark-item-input').fill('Second half');
            await page.keyboard.press('Enter');
            await row('Second half').waitFor();

            expect(outline(await PDFDocument.load(await save(page)))).toEqual([
                { title: 'Opening', page: 1 },
                { title: 'Second half', page: 4 },
            ]);
            expect(problems).toEqual([]);
        } finally {
            await page.close();
        }
    });

    it('opens the page a typed label names, and renumbering one page keeps the labels of the others', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 1100 }, acceptDownloads: true });
        const problems = collectConsoleProblems(page);
        try {
            const pdf = await PDFDocument.load((await createReadingBook('Book', 'labels.pdf')).buffer);
            // i, ii, I, II, III, IV: the same letters in both cases name different pages.
            pdf.catalog.set(PDFName.of('PageLabels'), pdf.context.obj({ Nums: [0, { S: 'r' }, 2, { S: 'R' }] }));
            await openPdf(page, 'labels.pdf', Buffer.from(await pdf.save()));

            await goToPage(page, 'II');
            await expect.poll(() => readReadingView(page)).toMatchObject({ indicator: 'II', visibleText: 'Book page 4' });
            await goToPage(page, 'ii');
            await expect.poll(() => readReadingView(page)).toMatchObject({ indicator: 'ii', visibleText: 'Book page 2' });

            await openSidebarTab(page, /pages/iu);
            const panel = page.locator('.workspace-host[data-workspace-active="true"] [data-testid="document-sidebar"]');
            const disclosure = panel.locator('.pdf-sidebar-pages-disclosure');
            if ((await disclosure.getAttribute('aria-expanded')) !== 'true') {
                await disclosure.click();
            }
            await page.locator('#page-label-style-input').click();
            await page.getByRole('option', { name: 'Decimal', exact: true }).click();
            await page.locator('#page-label-range-input').fill('4');
            await panel.locator('.pdf-sidebar-pages-primary-button').click();
            await goToPage(page, 'III');
            await expect.poll(() => readReadingView(page)).toMatchObject({ indicator: 'III', visibleText: 'Book page 5' });

            const labels = (await PDFDocument.load(await save(page))).catalog
                .lookup(PDFName.of('PageLabels'), PDFDict)
                .lookup(PDFName.of('Nums'), PDFArray);
            const ranges = Array.from({ length: labels.size() / 2 }, (_, index) => {
                const range = labels.lookup(index * 2 + 1, PDFDict);
                return [
                    labels.lookup(index * 2, PDFNumber).asNumber() + 1,
                    range.lookup(PDFName.of('S'), PDFName).toString(),
                    range.lookupMaybe(PDFName.of('St'), PDFNumber)?.asNumber() ?? 1,
                ];
            });
            expect(ranges).toEqual([
                [1, '/r', 1],
                [3, '/R', 1],
                [4, '/D', 1],
                [5, '/R', 3],
            ]);
            expect(problems).toEqual([]);
        } finally {
            await page.close();
        }
    });

    it('deletes a page from the thumbnails, brings it back with Undo and saves without it after Redo', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 900 }, acceptDownloads: true });
        const problems = collectConsoleProblems(page);
        try {
            await openPdf(page, 'delete.pdf', (await createReadingBook('Book', 'delete.pdf')).buffer);
            await openSidebarTab(page, /pages/iu);
            const total = () => page.locator('.page-controls-total').first().textContent();
            const thumbnail = page.locator('[data-thumbnail-page="1"]');
            await thumbnail.click({ button: 'right' });
            await page.getByRole('menuitem', { name: 'Delete Pages', exact: true }).click();
            await expect.poll(total).toContain('5');
            await expect.poll(async () => (await readReadingView(page)).visibleText).toBe('Book page 2');
            await toolbarButton(page, 'Undo').click();
            await expect.poll(total).toContain('6');
            await thumbnail.click();
            await expect.poll(async () => (await readReadingView(page)).visibleText).toBe('Book page 1');
            await toolbarButton(page, 'Redo').click();
            await expect.poll(total).toContain('5');
            expect((await PDFDocument.load(await save(page))).getPageCount()).toBe(5);
            expect(problems).toEqual([]);
        } finally {
            await page.close();
        }
    });
});
