import { readFile, writeFile } from 'node:fs/promises';
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { PDFArray, PDFDict, PDFDocument, PDFName, PDFNumber, PDFRef, PDFString } from 'pdf-lib';
import {
    createMultiPageTextFixturePdf,
    createPageLabelRangesFixturePdf,
    readPdfCatalogWithPdfjs,
} from '@tests/e2e/electron/helpers/fixtures';
import { readDocumentBytes } from '@tests/e2e/electron/helpers/electronApiHelpers';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import {
    goToPageViaToolbar,
    openDocumentSidebarTab,
    openPdfInApp,
    saveViaVisibleToolbar,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
} from '@tests/e2e/electron/helpers/viewerCore';
import { readToolbarPageIndicator } from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import type { Page } from 'puppeteer-core';

const PAGES_PANEL = '.workspace-host[data-workspace-active="true"]';

describe('Electron E2E - page numbering start limit', () => {
    const sessions = createElectronE2ESessionFixture({ sessionName: () => `e2e-page-start-limit-${Date.now()}` });

    it('deletes pages with recoverable page-label trees and preserves the labels PDF.js displays', async () => {
        const { page } = sessions.getSession();
        for (const variant of ['duplicates', 'dangling-kids', 'empty'] as const) {
            const fixture = await createMultiPageTextFixturePdf(`label-tree-${variant}-${Date.now()}.pdf`, 3);
            const pdf = await PDFDocument.load(await readFile(fixture));
            const { context } = pdf;
            const label = context.obj({
                S: 'r',
                P: PDFString.of('x-'),
            });
            const deep = context.register(context.obj({ Nums: [0, label] }));
            const tree =
                variant === 'duplicates'
                    ? context.obj({ Nums: [0, { S: 'D' }, 0, 5, 0, label] })
                    : variant === 'empty'
                      ? context.obj({ Nums: [] })
                      : context.obj({
                            Kids: [
                                context.register(
                                    context.obj({
                                        Kids: [deep],
                                        Nums: [0, 5],
                                    }),
                                ),
                                context.register(context.obj({ Nums: [0, { S: 'D' }] })),
                                PDFRef.of(999_999),
                                context.register(PDFNumber.of(5)),
                                context.register(context.obj({ Nums: [] })),
                            ],
                        });
            pdf.catalog.set(PDFName.of('PageLabels'), tree);
            await writeFile(fixture, await pdf.save({ useObjectStreams: false }));
            const before = (await readPdfCatalogWithPdfjs(fixture)).pageLabels;
            expect(before).toEqual(variant === 'empty' ? ['', '', ''] : ['x-i', 'x-ii', 'x-iii']);
            await openPdfInApp(page, fixture);
            await waitForPdfLoaded(page);
            await openDocumentSidebarTab(page, 'Pages');
            const renderedLabels = () =>
                page.$$eval(`.editor-pane.is-active ${PAGES_PANEL} [data-document-thumbnail-label]`, (nodes) =>
                    nodes.map((node) => [...node.children].map((line) => line.textContent?.trim())),
                );
            // The native read finishes before page operations can proceed. The
            // action below must still succeed when that read sees a broken tree.
            await goToPageViaToolbar(page, 3);
            await waitForToolbarCurrentPage(page, 3);
            const labelsBefore = await renderedLabels();
            await clickAsUser(page, `.editor-pane.is-active ${PAGES_PANEL} [data-thumbnail-page="2"]`, { button: 'right' });
            await clickFoundAsUser(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                        (element) => element.textContent?.trim() === 'Delete Pages',
                    ),
                null,
                { description: 'Delete page 2' },
            );
            await expect.poll(() => page.$eval('.page-controls-total', (node) => node.textContent?.trim()), { timeout: 15_000 }).toBe('2');
            expect(labelsBefore).toEqual(before?.map((label, index) => [`Page ${index + 1}`, ...(label ? [`Label ${label}`] : [])]));
            const after = (await readPdfCatalogWithPdfjs(await readDocumentBytes(page))).pageLabels;
            const retainedLabels = variant === 'empty' ? ['1', '3'] : ['x-i', 'x-iii'];
            expect(after).toEqual(retainedLabels);
            await expect.poll(renderedLabels, { timeout: 15_000 }).toEqual(
                variant === 'empty'
                    ? [['Page 1'], ['Page 2', 'Label 3']]
                    : [
                          ['Page 1', 'Label x-i'],
                          ['Page 2', 'Label x-iii'],
                      ],
            );
            await saveViaVisibleToolbar(page, 30_000, fixture);
            expect((await readPdfCatalogWithPdfjs(fixture)).pageLabels).toEqual(retainedLabels);
        }
    });

    it('keeps the label of a page the edit did not touch when one page is renumbered and saved', async () => {
        const { page } = sessions.getSession();
        const fixture = await createPageLabelRangesFixturePdf(`page-label-untouched-${Date.now()}.pdf`, 6, [
            {
                startPage: 1,
                style: 'A',
                startNumber: 109,
            },
        ]);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openPagesPanel(page);
        // Page 2 is "FFFFF" (110) and page 3 "GGGGG" (111) before the edit; only page 2 gets a decimal label.
        await clickAsUser(page, '#page-label-style-input');
        await clickFoundAsUser(
            page,
            (label: string) =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="option"]')).find(
                    (option) => option.textContent?.trim() === label,
                ),
            'Numbers (1, 2)',
            { description: 'Decimal numbering style' },
        );
        await clickAsUser(page, '#page-label-range-input');
        await page.keyboard.type('2');
        await expect
            .poll(
                () => page.$eval(`${PAGES_PANEL} .pdf-sidebar-pages-primary-button`, (button) => (button as HTMLButtonElement).disabled),
                { timeout: 15_000 },
            )
            .toBe(false);
        // Setup only: the typed range can push Apply below the sidebar's fold; the click itself is still a trusted click.
        await page.$eval(`${PAGES_PANEL} .pdf-sidebar-pages-primary-button`, (button) => button.scrollIntoView({ block: 'center' }));
        await clickAsUser(page, `${PAGES_PANEL} .pdf-sidebar-pages-primary-button`);
        await goToPageViaToolbar(page, 3);
        await waitForToolbarCurrentPage(page, 3);
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, { timeout: 15_000 }).toBe('GGGGG');
        const saved = await saveViaVisibleToolbar(page, 30_000, fixture);
        expect(saved.detail.path).toBeTruthy();
        const ranges = await readSavedPageLabelRanges(fixture);
        expect(ranges.find((range) => range.startPage === 3)).toEqual({
            startPage: 3,
            style: '/A',
            startNumber: 111,
        });
    });
});

async function openPagesPanel(page: Page) {
    await openDocumentSidebarTab(page, 'Pages');
    const disclosure = `${PAGES_PANEL} .pdf-sidebar-pages-disclosure`;
    if ((await page.$eval(disclosure, (button) => button.getAttribute('aria-expanded'))) !== 'true') {
        await clickAsUser(page, disclosure);
    }
}

/** The saved /PageLabels number tree as (page, style, start) ranges, read back from the written file. */
async function readSavedPageLabelRanges(filePath: string) {
    const doc = await PDFDocument.load(readFileSync(filePath));
    const pageLabels = doc.catalog.lookup(PDFName.of('PageLabels'), PDFDict);
    const nums = pageLabels.lookup(PDFName.of('Nums'), PDFArray);
    const ranges: Array<{
        startPage: number;
        style: string | null;
        startNumber: number;
    }> = [];
    for (let index = 0; index + 1 < nums.size(); index += 2) {
        const range = nums.lookup(index + 1, PDFDict);
        ranges.push({
            startPage: nums.lookup(index, PDFNumber).asNumber() + 1,
            style: range.lookupMaybe(PDFName.of('S'), PDFName)?.toString() ?? null,
            startNumber: range.lookupMaybe(PDFName.of('St'), PDFNumber)?.asNumber() ?? 1,
        });
    }
    return ranges;
}
