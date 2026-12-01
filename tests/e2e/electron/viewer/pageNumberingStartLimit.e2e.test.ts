import {readFile, writeFile} from 'node:fs/promises';
import {readWorkspaceStateValues} from '@tests/e2e/electron/helpers/workspaceExpose';
import {describe, expect, it} from 'vitest';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {PDFArray, PDFDict, PDFDocument, PDFName, PDFNumber, PDFRef, PDFString} from 'pdf-lib';
import {
    createMultiPageTextFixturePdf,
    createPageLabelRangesFixturePdf,
    readPdfCatalogWithPdfjs,
} from '@tests/e2e/electron/helpers/fixtures';
import {readDocumentBytes} from '@tests/e2e/electron/helpers/electronApiHelpers';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {clickAsUser, clickFoundAsUser, revealForPointer} from '@tests/e2e/electron/helpers/userInput';
import {
    goToPageViaToolbar,
    openDjvuInApp,
    openDocumentSidebarTab,
    openPdfInApp,
    saveViaVisibleToolbar,
    waitForPdfLoaded,
    waitForViewerInteractive,
    waitForToolbarCurrentPage,
} from '@tests/e2e/electron/helpers/viewerCore';
import {readToolbarPageIndicator} from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import type {IResizeElectronWindowResult} from '@scripts/electron-run/resizeElectronWindow';
import {getPageLabelStartNumberMax} from '@pdf-core/pdfPageLabels';
import type {ElementHandle, Page} from 'puppeteer-core';

const PAGES_PANEL = '.workspace-host[data-workspace-active="true"]';

describe('Electron E2E - page numbering start limit', () => {
    const sessions = createElectronE2ESessionFixture({sessionName: () => `e2e-page-start-limit-${Date.now()}`});

    it('deletes pages with recoverable page-label trees and preserves the labels PDF.js displays', async () => {
        const {page} = sessions.getSession();
        for (const variant of ['duplicates', 'dangling-kids', 'empty'] as const) {
            const fixture = await createMultiPageTextFixturePdf(`label-tree-${variant}-${Date.now()}.pdf`, 3);
            const pdf = await PDFDocument.load(await readFile(fixture));
            const {context} = pdf;
            const label = context.obj({
                S: 'r',
                P: PDFString.of('x-'),
            });
            const deep = context.register(context.obj({Nums: [0, label]}));
            const tree =
                variant === 'duplicates'
                    ? context.obj({Nums: [0, {S: 'D'}, 0, 5, 0, label]})
                    : variant === 'empty'
                      ? context.obj({Nums: []})
                      : context.obj({
                            Kids: [
                                context.register(
                                    context.obj({
                                        Kids: [deep],
                                        Nums: [0, 5],
                                    }),
                                ),
                                context.register(context.obj({Nums: [0, {S: 'D'}]})),
                                PDFRef.of(999_999),
                                context.register(PDFNumber.of(5)),
                                context.register(context.obj({Nums: []})),
                            ],
                        });
            pdf.catalog.set(PDFName.of('PageLabels'), tree);
            await writeFile(fixture, await pdf.save({useObjectStreams: false}));
            const before = (await readPdfCatalogWithPdfjs(fixture)).pageLabels;
            expect(before).toEqual(variant === 'empty' ? ['', '', ''] : ['x-i', 'x-ii', 'x-iii']);
            await openPdfInApp(page, fixture);
            await waitForPdfLoaded(page);
            await openDocumentSidebarTab(page, 'Pages');
            const renderedLabels = () =>
                page.$$eval(`.editor-pane.is-active ${PAGES_PANEL} [data-document-thumbnail-label]`, (nodes) =>
                    nodes.map((node) => node.textContent?.trim() ?? ''),
                );
            // The native read finishes before page operations can proceed. The
            // action below must still succeed when that read sees a broken tree.
            await goToPageViaToolbar(page, 3);
            await waitForToolbarCurrentPage(page, 3);
            const labelsBefore = await renderedLabels();
            await clickAsUser(page, `.editor-pane.is-active ${PAGES_PANEL} [data-thumbnail-page="2"]`, {button: 'right'});
            await clickFoundAsUser(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                        (element) => element.textContent?.trim() === 'Delete Pages',
                    ),
                null,
                {description: 'Delete page 2'},
            );
            await expect.poll(() => page.$eval('.page-controls-total', (node) => node.textContent?.trim()), {timeout: 15_000}).toBe('2');
            expect(labelsBefore).toEqual(before?.map((label, index) => (label ? `${label} (${index + 1})` : String(index + 1))));
            const after = (await readPdfCatalogWithPdfjs(await readDocumentBytes(page))).pageLabels;
            const retainedLabels = variant === 'empty' ? ['1', '3'] : ['x-i', 'x-iii'];
            expect(after).toEqual(retainedLabels);
            await expect.poll(renderedLabels, {timeout: 15_000}).toEqual(variant === 'empty' ? ['1', '3 (2)'] : ['x-i (1)', 'x-iii (2)']);
            await saveViaVisibleToolbar(page, 30_000, fixture);
            expect((await readPdfCatalogWithPdfjs(fixture)).pageLabels).toEqual(retainedLabels);
        }
    }, 180_000);

    it('opens huge imported alphabetic labels without formatting the dense PDF.js label', async () => {
        const {page} = sessions.getSession();
        const fixture = await createMultiPageTextFixturePdf(`imported-label-${Date.now()}.pdf`, 1);
        const document = await PDFDocument.load(await readFile(fixture));
        document.catalog.set(
            PDFName.of('PageLabels'),
            document.context.obj({
                Nums: [
                    0,
                    {
                        S: PDFName.of('A'),
                        P: PDFString.of('Imported-'),
                        St: 1_000_000_000,
                    },
                ],
            }),
        );
        await writeFile(fixture, await document.save());
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await expect
            .poll(
                async () =>
                    (await readWorkspaceStateValues<{pageLabelsResolved: boolean}>(page, ['pageLabelsResolved'])).pageLabelsResolved,
                {timeout: 15_000},
            )
            .toBe(true);
        expect((await readToolbarPageIndicator(page)).primaryText?.startsWith('Imported-')).toBe(true);
        await openDocumentSidebarTab(page, 'Pages');
        await goToPageViaToolbar(page, 1);
        await waitForToolbarCurrentPage(page, 1);
    }, 90_000);

    it('corrects a letter-style start value too large to print and keeps the document usable', async () => {
        const {page} = sessions.getSession();
        const fixture = await createMultiPageTextFixturePdf(`page-start-limit-${Date.now()}.pdf`, 3);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openPagesPanel(page);
        await clickAsUser(page, '#page-label-style-input');
        await clickFoundAsUser(
            page,
            (label: string) =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="option"]')).find(
                    (option) => option.textContent?.trim() === label,
                ),
            'Letters (A, B)',
            {description: 'Letters numbering style'},
        );
        await clickAsUser(page, '#page-label-start-input', {count: 3});
        await page.keyboard.type('20000000000');
        await page.keyboard.press('Tab');
        await clickAsUser(page, `${PAGES_PANEL} .pdf-sidebar-pages-primary-button`);
        // The field settles on the largest start the page-numbering contract admits for letter style.
        const bound = String(getPageLabelStartNumberMax('A'));
        await page.waitForFunction(
            (expected: string) => {
                const field = document.querySelector('#page-label-start-input');
                const input = field instanceof HTMLInputElement ? field : field?.querySelector('input');
                return (input?.value ?? '').replace(/\D/g, '') === expected;
            },
            {timeout: 15_000},
            bound,
        );
        await goToPageViaToolbar(page, 2);
        await waitForToolbarCurrentPage(page, 2);
    }, 90_000);

    it('keeps Apply Numbering and DjVu Search reachable at narrow and default window sizes', async () => {
        const session = sessions.getSession();
        const {page} = session;
        const narrow = await session.command<IResizeElectronWindowResult>('windowResize', [900, 672]);
        const sizes = [
            {name: 'narrow', ...narrow.after.contentSize},
            {name: 'default', ...narrow.before.contentSize},
        ];

        for (const {name, width, height} of sizes) {
            if (name === 'default') {
                await session.command('windowResize', [width, height]);
            }
            const size = `${width}x${height}`;
            const fixture = await createMultiPageTextFixturePdf(`numbering-${name}.pdf`, 3);
            await openPdfInApp(page, fixture);
            await waitForViewerInteractive(page);
            await openPagesPanel(page);
            await clickAsUser(page, '#page-label-prefix-input');
            await page.keyboard.type('Section-');
            await clickAsUser(page, '#page-label-range-input');
            await page.keyboard.type('1-2');
            await page.keyboard.press('Tab');
            const applyHandle = await page.waitForFunction(
                (host) =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>(`${host} button`)).find(
                        (button) => button.textContent?.trim() === 'Apply numbering' && !button.disabled && button.checkVisibility(),
                    ),
                {},
                PAGES_PANEL,
            );
            const apply = await applyHandle.asElement()!.toElement('button');
            const readLabel = async () => (await readToolbarPageIndicator(page)).primaryText;
            expect(await readLabel(), `${size} page label before Apply numbering`).toBe('1');

            // clickAsUser wheels within the panel when needed and reports when
            // no user-scrollable ancestor can bring the button into reach.
            const clickError = await clickAsUser(page, apply, {timeoutMs: 5_000}).then(
                () => null,
                (error: unknown) => String(error),
            );
            const applyHit = await readControlHit(apply);
            const applyResult = {...applyHit, clickError};
            expect.soft(applyResult, `${size} Apply numbering ${JSON.stringify(applyResult)}`).toMatchObject({
                insideWindow: true,
                hitsControl: true,
                clickError: null,
            });
            if (clickError === null) {
                await expect
                    .poll(readLabel, {
                        timeout: 15_000,
                        message: `${size} page label after Apply numbering`,
                    })
                    .toBe('Section-1');
            } else {
                expect.soft(await readLabel(), `${size} page label after attempting Apply numbering`).toBe('Section-1');
            }
            const applyLabel = await readLabel();

            await openDjvuInApp(page, resolve('tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu'));
            await waitForViewerInteractive(page);
            await openDocumentSidebarTab(page, 'Pages');
            await page.waitForSelector(`${PAGES_PANEL} .djvu-banner`, {visible: true});
            const searchHandle = await page.waitForFunction(
                (host) =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>(`${host} button[role="tab"]`)).find(
                        (tab) => tab.textContent?.trim() === 'Search' && tab.checkVisibility(),
                    ),
                {},
                PAGES_PANEL,
            );
            const search = await searchHandle.asElement()!.toElement('button');
            const searchHit = await readControlHit(search);
            await page.mouse.click(searchHit.x, searchHit.y);
            const searchOpened = await page
                .waitForSelector(`${PAGES_PANEL} input[aria-label="Search document"]`, {
                    visible: true,
                    timeout: 2_000,
                })
                .then(Boolean, () => false);
            expect.soft(searchHit, `${size} Search ${JSON.stringify(searchHit)}`).toMatchObject({
                insideWindow: true,
                hitsControl: true,
            });
            expect.soft(searchOpened, `${size} Search field opens after clicking the tab`).toBe(true);
            console.info(
                `[window controls] ${size} Apply bottom=${applyHit.bottom} label=${applyLabel} Search hit=${searchHit.hit} opened=${searchOpened}`,
            );
        }
    }, 90_000);

    it('keeps the label of a page the edit did not touch when one page is renumbered and saved', async () => {
        const {page} = sessions.getSession();
        const fixture = await createPageLabelRangesFixturePdf(`page-label-untouched-${Date.now()}.pdf`, 150, [
            {
                startPage: 1,
                style: 'A',
                startNumber: 1,
            },
        ]);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openPagesPanel(page);
        // Page 110 is "FFFFF" and page 111 "GGGGG" before the edit; only page 110 gets a decimal label.
        await clickAsUser(page, '#page-label-style-input');
        await clickFoundAsUser(
            page,
            (label: string) =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="option"]')).find(
                    (option) => option.textContent?.trim() === label,
                ),
            'Decimal',
            {description: 'Decimal numbering style'},
        );
        await clickAsUser(page, '#page-label-range-input');
        await page.keyboard.type('110');
        await expect
            .poll(
                () => page.$eval(`${PAGES_PANEL} .pdf-sidebar-pages-primary-button`, (button) => (button as HTMLButtonElement).disabled),
                {timeout: 15_000},
            )
            .toBe(false);
        // Setup only: the typed range can push Apply below the sidebar's fold; the click itself is still a trusted click.
        await page.$eval(`${PAGES_PANEL} .pdf-sidebar-pages-primary-button`, (button) => button.scrollIntoView({block: 'center'}));
        await clickAsUser(page, `${PAGES_PANEL} .pdf-sidebar-pages-primary-button`);
        await goToPageViaToolbar(page, 111);
        await waitForToolbarCurrentPage(page, 111);
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, {timeout: 15_000}).toBe('GGGGG');
        const saved = await saveViaVisibleToolbar(page, 30_000, fixture);
        expect(saved.detail.path).toBeTruthy();
        const ranges = await readSavedPageLabelRanges(fixture);
        expect(ranges.find((range) => range.startPage === 111)).toEqual({
            startPage: 111,
            style: '/A',
            startNumber: 111,
        });
    }, 90_000);

    it('opens a document whose imported letter start is too large to print and keeps its labels readable', async () => {
        const {page} = sessions.getSession();
        const fixture = await createPageLabelRangesFixturePdf(`page-label-huge-import-${Date.now()}.pdf`, 3, [
            {
                startPage: 1,
                style: 'A',
                startNumber: 1_000_000_000,
            },
        ]);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        // 1,000,000,000 is "L" repeated 38,461,539 times; the toolbar shows its bounded head with a visible ellipsis.
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, {timeout: 15_000}).toMatch(/^L+…$/u);
        await goToPageViaToolbar(page, 2);
        await waitForToolbarCurrentPage(page, 2);
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, {timeout: 15_000}).toMatch(/^M+…$/u);
    }, 90_000);

    it('keeps thumbnail selection toggle tooltips unambiguous when page labels contain hyphenated prefixes', async () => {
        const {page} = sessions.getSession();
        const fixture = await createPageLabelRangesFixturePdf(`page-label-hyphen-tooltip-${Date.now()}.pdf`, 4, [
            {
                startPage: 1,
                style: 'D',
                prefix: '1-',
                startNumber: 1,
            },
        ]);
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Pages');

        const toggleSelector = (pageNumber: number) =>
            `.editor-pane.is-active ${PAGES_PANEL} [data-thumbnail-page="${String(pageNumber)}"] .pdf-thumbnail-selection-toggle`;

        const readVisibleTooltipText = () =>
            page.evaluate(() => {
                const visible = Array.from(document.querySelectorAll<HTMLElement>('.app-tooltip-content .app-tooltip-text')).find(
                    (element) => {
                        const content = element.closest<HTMLElement>('.app-tooltip-content');
                        const rect = element.getBoundingClientRect();
                        const style = getComputedStyle(element);
                        const contentStyle = content ? getComputedStyle(content) : style;
                        return (
                            rect.width > 1 &&
                            rect.height > 1 &&
                            style.visibility !== 'hidden' &&
                            style.display !== 'none' &&
                            contentStyle.visibility !== 'hidden' &&
                            contentStyle.display !== 'none' &&
                            Number(contentStyle.opacity) > 0
                        );
                    },
                );
                return visible?.textContent?.trim() ?? null;
            });

        const hoverToggleAndReadTooltip = async (pageNumber: number) => {
            await page.mouse.move(1, 1);
            await expect.poll(readVisibleTooltipText, {timeout: 5_000}).toBeNull();
            await revealForPointer(page, toggleSelector(pageNumber));
            let text: string | null = null;
            await expect
                .poll(
                    async () => {
                        text = await readVisibleTooltipText();
                        return text;
                    },
                    {timeout: 5_000},
                )
                .not.toBeNull();
            return text;
        };

        await expect
            .poll(
                () =>
                    page.$$eval(`.editor-pane.is-active ${PAGES_PANEL} [data-document-thumbnail-label]`, (nodes) =>
                        nodes.map((node) => node.textContent?.trim() ?? ''),
                    ),
                {timeout: 15_000},
            )
            .toEqual(expect.arrayContaining(['1-1 (1)', '1-2 (2)']));

        expect(await hoverToggleAndReadTooltip(2)).toBe('Select page');
        expect(await page.$eval(toggleSelector(2), (button) => button.getAttribute('aria-label'))).toBe('Select page 2');

        expect(await hoverToggleAndReadTooltip(4)).toBe('Select page');
        expect(await page.$eval(toggleSelector(4), (button) => button.getAttribute('aria-label'))).toBe('Select page 4');

        await clickAsUser(page, toggleSelector(4));
        await page.waitForSelector(`${toggleSelector(4)}[aria-pressed="true"]`, {timeout: 10_000});

        expect(await hoverToggleAndReadTooltip(4)).toBe('Deselect page');
        expect(await page.$eval(toggleSelector(4), (button) => button.getAttribute('aria-label'))).toBe('Deselect page 4');
    });
});

async function openPagesPanel(page: Page) {
    await openDocumentSidebarTab(page, 'Pages');
    const disclosure = `${PAGES_PANEL} .pdf-sidebar-pages-disclosure`;
    if ((await page.$eval(disclosure, (button) => button.getAttribute('aria-expanded'))) !== 'true') {
        await clickAsUser(page, disclosure);
    }
}

async function readControlHit(control: ElementHandle<Element>) {
    return control.evaluate((element) => {
        const {left, right, top, bottom, width, height} = element.getBoundingClientRect();
        const x = left + width / 2;
        const y = top + height / 2;
        const hit = document.elementFromPoint(x, y);
        return {
            x,
            y,
            top,
            bottom,
            innerHeight: window.innerHeight,
            insideWindow: width > 0 && height > 0 && left >= 0 && right <= window.innerWidth && top >= 0 && bottom <= window.innerHeight,
            hitsControl: element.contains(hit),
            hit: hit?.getAttribute('class') ?? hit?.tagName ?? null,
        };
    });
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
