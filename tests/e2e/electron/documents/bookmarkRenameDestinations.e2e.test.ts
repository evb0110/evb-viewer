import { PDFDocument, PDFName, PDFString, PDFHexString, PDFDict, degrees, type PDFPage } from 'pdf-lib';
import { copyFile, mkdtemp, readFile, realpath, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { electronFileLogDir } from '@scripts/electron-run/electronRunSessionPaths';
import { join } from 'node:path';
import { describe, expect, it, onTestFinished } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    goToPageViaToolbar,
    openDocumentSidebarTab,
    openPdfInApp,
    saveViaVisibleToolbar,
    saveViaWindowHandle,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
} from '@tests/e2e/electron/helpers/viewerCore';
import { createOutlinePageLabelFixturePdf, fixtureBookmark, readPdfMetadataWithQpdf } from '@tests/e2e/electron/helpers/fixtures';
import { waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { readToolbarPageIndicator } from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import { waitForViewportQuiet } from '@tests/e2e/electron/helpers/viewportPageObservation';
import type { Page } from 'puppeteer-core';
import { callWorkspaceCommand } from '@tests/e2e/electron/helpers/workspaceExpose';
import { readNativePdfCatalogPart } from '@electron/features/page-ops/public';

describe('Electron E2E - bookmark destination round trip', () => {
    const sessions = createElectronE2ESessionFixture({ sessionName: () => `e2e-bookmark-rename-${Date.now()}` });

    it.each(['small'])('reads labels and named outline targets from a %s catalog', async (size) => {
        const fixture = await createOutlinePageLabelFixturePdf(`catalog-${size}-${Date.now()}.pdf`, []);
        await writeOutlineFixture(fixture, (pdf, pages) => {
            pdf.catalog.set(PDFName.of('Dests'), pdf.context.obj({ 'chapter-three': [pages[2]!.ref, PDFName.of('FitH'), null] }));
            return [
                {
                    Title: PDFString.of('First'),
                    Dest: [pages[0]!.ref, PDFName.of('Fit')],
                },
                {
                    Title: PDFString.of('Named chapter'),
                    Dest: PDFString.of('chapter-three'),
                },
            ];
        });
        const session = sessions.getSession();
        const { page } = session;
        const logPath = join(electronFileLogDir(session.name), 'app.ndjson');
        const initialLog = (await readFile(logPath, 'utf8')).length;
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, { timeout: 30_000 }).toBe('front-i');
        await openDocumentSidebarTab(page, 'Bookmarks');
        await findBookmarkRow(page, 'First');
        await activateBookmark(page, 'Named chapter');
        await waitForToolbarCurrentPage(page, 3);
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText).toBe('chapter-1');
        await expect
            .poll(() => page.$eval('.page_container[data-page="3"]', (node) => node.textContent ?? ''), { timeout: 15_000 })
            .toContain('Metadata matrix page 3');
        await activateBookmark(page, 'First');
        await waitForToolbarCurrentPage(page, 1);
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText).toBe('front-i');
        const log = (await readFile(logPath, 'utf8')).slice(initialLog);
        expect(log).not.toContain('Large incremental PDF input requires');
        expect(
            log
                .split('\n')
                .filter(Boolean)
                .map((line) => JSON.parse(line))
                .filter(
                    (entry) =>
                        entry.msg === 'IPC handler rejected' &&
                        (entry.data?.channel === 'pdf:pageLabels:read' || entry.data?.channel === 'page-ops:read-outline'),
                ),
        ).toEqual([]);
        const readPart = (part: 'bookmarks' | 'pageLabels') =>
            readNativePdfCatalogPart(fixture, part, { commandLabel: 'E2E catalog read' });
        expect(await readPart('pageLabels')).toMatchObject([
            {
                pageIndex: 0,
                style: 'r',
                prefix: 'front-',
            },
            {
                pageIndex: 2,
                style: 'D',
                prefix: 'chapter-',
            },
        ]);
        expect(await readPart('bookmarks')).toMatchObject([
            {
                title: 'First',
                pageIndex: 0,
            },
            {
                title: 'Named chapter',
                pageIndex: 2,
            },
        ]);
        console.info(
            'CATALOG_READ ' +
                JSON.stringify({
                    size,
                    indicator: await readToolbarPageIndicator(page),
                }),
        );
    });

    it('saves a rotated-page bookmark in displayed crop coordinates and reopens at its top', async () => {
        const fixture = await createOutlinePageLabelFixturePdf(`rotated-bookmark-${Date.now()}.pdf`, []);
        const pdf = await PDFDocument.load(await readFile(fixture));
        const first = pdf.getPages()[0]!;
        first.setMediaBox(40, 60, 500, 700);
        first.setCropBox(60, 80, 400, 600);
        first.setRotation(degrees(270));
        await writeFile(fixture, await pdf.save());
        const { page } = sessions.getSession();
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await clickAsUser(page, '.document-bookmarks-toolbar__actions button');
        await clickFoundAsUser(
            page,
            (title: string) =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('button')).find((button) => button.textContent?.trim() === title),
            'Add first bookmark',
            { description: 'Add first bookmark' },
        );
        await page.waitForSelector('.pdf-bookmark-item-input', { visible: true });
        await page.keyboard.type('Rotated crop top');
        await page.keyboard.press('Enter');
        await findBookmarkRow(page, 'Rotated crop top');
        await saveViaWindowHandle(page);
        const dest = (await readPdfMetadataWithQpdf(fixture)).outlines[0]?.dest;
        expect(dest?.[2]).toBeCloseTo(460, 0);
        expect(dest?.[3]).toBeCloseTo(680, 0);
        await clickAsUser(page, 'button[aria-label="Close Tab"]');
        await page.waitForSelector('.page_container', { hidden: true });
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await goToPageViaToolbar(page, 2);
        await activateBookmark(page, 'Rotated crop top');
        await waitForToolbarCurrentPage(page, 1);
        await waitForViewportQuiet(page);
    });

    it('saves an explicit named replacement at its new page after an accepted page target', async () => {
        const fixture = await createOutlinePageLabelFixturePdf(`named-replacement-${Date.now()}.pdf`, [fixtureBookmark('Imported', 0)]);
        const pdf = await PDFDocument.load(await readFile(fixture));
        const importedOutline = pdf.catalog.lookup(PDFName.of('Outlines'), PDFDict);
        importedOutline
            .lookup(PDFName.of('First'), PDFDict)
            .set(PDFName.of('Dest'), pdf.context.obj([pdf.getPages()[0]!.ref, PDFName.of('FitH'), null]));
        pdf.catalog.set(PDFName.of('Dests'), pdf.context.obj({ 'chapter-two': [pdf.getPages()[2]!.ref, PDFName.of('FitH'), null] }));
        await writeFile(fixture, await pdf.save());
        const { page } = sessions.getSession();
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await activateBookmark(page, 'Imported');
        await waitForToolbarCurrentPage(page, 1);
        const previousTarget = await callWorkspaceCommand<{ bookmarks: Array<{ pageIndex: number | null }> }>(page, 'runAgentAction', [
            'bookmarks.update',
            {
                path: [0],
                page: 1,
            },
        ]);
        expect(previousTarget.value?.bookmarks[0]?.pageIndex).toBe(0);
        const result = await callWorkspaceCommand<{ ok: boolean }>(page, 'runAgentAction', [
            'bookmarks.update',
            {
                path: [0],
                namedDest: 'chapter-two',
            },
        ]);
        expect(result.value?.ok).toBe(true);
        await saveViaVisibleToolbar(page, 90_000, fixture);
        const saved = await PDFDocument.load(await readFile(fixture));
        const outline = saved.catalog.lookup(PDFName.of('Outlines'), PDFDict);
        const entry = outline.lookup(PDFName.of('First'), PDFDict);
        const evidence = await mkdtemp(join(tmpdir(), 'evb-named-replacement-'));
        await copyFile(fixture, join(evidence, 'saved.pdf'));
        console.info(`Named replacement saved destination: ${entry.lookup(PDFName.of('Dest'))?.toString()}`);
        console.info(`Named replacement evidence: ${evidence}`);
        // catalog /Dests resolves name objects, so a legacy-only name is saved as one.
        expect(entry.lookup(PDFName.of('Dest'), PDFName).decodeText()).toBe('chapter-two');
        await clickAsUser(page, 'button[aria-label="Close Tab"]');
        await page.waitForSelector('.page_container', { hidden: true });
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await activateBookmark(page, 'Imported');
        await waitForToolbarCurrentPage(page, 3);
        // The toolbar shows the page before its text layer is drawn.
        await expect
            .poll(() => page.$eval('.page_container[data-page="3"]', (node) => node.textContent ?? ''), { timeout: 15_000 })
            .toContain('Metadata matrix page 3');
        await page.screenshot({ path: join(evidence, 'reopened.png') });
    });

    it('removes a deleted named target before the bookmark sidebar is opened', async () => {
        const fixture = await createOutlinePageLabelFixturePdf(`unresolved-named-target-${Date.now()}.pdf`, [
            fixtureBookmark('Imported', 0),
        ]);
        const pdf = await PDFDocument.load(await readFile(fixture));
        pdf.catalog
            .lookup(PDFName.of('Outlines'), PDFDict)
            .lookup(PDFName.of('First'), PDFDict)
            .set(PDFName.of('Dest'), PDFString.of('chapter-two'));
        pdf.catalog.set(PDFName.of('Dests'), pdf.context.obj({ 'chapter-two': [pdf.getPages()[2]!.ref, PDFName.of('FitH'), null] }));
        await writeFile(fixture, await pdf.save());
        const { page } = sessions.getSession();
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Pages');
        await clickAsUser(page, '[data-thumbnail-page="3"]', { button: 'right' });
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                    (item) => item.textContent?.trim() === 'Delete Pages',
                ),
            null,
            { description: 'Delete named target before reading the outline' },
        );
        await expect.poll(async () => (await readToolbarPageIndicator(page)).totalPagesText, { timeout: 30_000 }).toBe('3');
        await waitForPdfLoaded(page);
        await saveViaVisibleToolbar(page, 60_000, fixture);
        const catalog = await readPdfMetadataWithQpdf(fixture);
        expect((await PDFDocument.load(await readFile(fixture))).getPageCount()).toBe(3);
        expect(catalog.outlines.map((item) => item.title)).not.toContain('Imported');
    });

    it('keeps untouched remote, launch, URI and named targets when another bookmark is renamed', async () => {
        const fixture = await createOutlinePageLabelFixturePdf(`source-intent-${Date.now()}.pdf`, []);
        await writeOutlineFixture(fixture, (pdf, pages) => {
            const definitions = [
                {
                    Title: PDFString.of('Chapter'),
                    Dest: [pages[1]!.ref, PDFName.of('XYZ'), null, 600, null],
                },
                {
                    Title: PDFString.of('Named'),
                    Dest: PDFString.of('chapter-three'),
                },
                {
                    Title: PDFString.of('Remote'),
                    A: {
                        S: PDFName.of('GoToR'),
                        F: PDFString.of('other.pdf'),
                        D: PDFString.of('remote-chapter'),
                        NewWindow: true,
                    },
                },
                {
                    Title: PDFString.of('Launch'),
                    A: {
                        S: PDFName.of('Launch'),
                        F: PDFString.of('tool.exe'),
                        Win: {
                            F: PDFString.of('tool.exe'),
                            P: PDFString.of('-x 1.5'),
                        },
                    },
                },
                {
                    Title: PDFString.of('Site'),
                    A: pdf.context.register(
                        pdf.context.obj({
                            S: PDFName.of('URI'),
                            URI: PDFHexString.fromText('https://example.org/a?b=1'),
                        }),
                    ),
                },
            ];
            // A local name equal to the remote destination must not capture it.
            pdf.catalog.set(
                PDFName.of('Dests'),
                pdf.context.obj({
                    'chapter-three': [pages[2]!.ref, PDFName.of('FitH'), null],
                    'remote-chapter': [pages[3]!.ref, PDFName.of('Fit')],
                }),
            );
            return definitions;
        });
        const source = await readOutlineTargets(fixture);
        const { page } = sessions.getSession();
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await renameBookmarkAsUser(page, 'Chapter', 'Chapter renamed');
        await saveViaVisibleToolbar(page, 90_000, fixture);
        const saved = await readOutlineTargets(fixture);
        const evidence = await mkdtemp(join(tmpdir(), 'evb-source-intent-'));
        await copyFile(fixture, join(evidence, 'saved.pdf'));
        console.info(
            'SOURCE_INTENT_SAVE ' +
                JSON.stringify({
                    source,
                    saved,
                    evidence,
                }),
        );
        // The string name defined only in catalog /Dests is written as the name
        // object that resolves there.
        expect(saved).toEqual(
            source.map((target) =>
                target.title === 'Chapter'
                    ? {
                          ...target,
                          title: 'Chapter renamed',
                      }
                    : target.title === 'Named'
                      ? {
                            ...target,
                            dest: '/chapter-three',
                        }
                      : target,
            ),
        );
        await clickAsUser(page, 'button[aria-label="Close Tab"]');
        await page.waitForSelector('.page_container', { hidden: true });
        await openPdfInApp(page, fixture);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        for (const title of ['Remote', 'Launch', 'Site']) {
            await findBookmarkRow(page, title);
        }
        await activateBookmark(page, 'Chapter renamed');
        await waitForToolbarCurrentPage(page, 2);
        await activateBookmark(page, 'Named');
        await waitForToolbarCurrentPage(page, 3);
        await page.screenshot({ path: join(evidence, 'reopened.png') });
    });

    it('keeps imported destinations when one bookmark title is renamed and saved', async () => {
        const evidenceDirectory = await mkdtemp(join(tmpdir(), 'evb-e2e-bookmark-rename-'));
        const generated = await createOutlinePageLabelFixturePdf(`bookmark-rename-${Date.now()}.pdf`, [
            fixtureBookmark('First', 0),
            {
                ...fixtureBookmark('Middle', 2),
                pageYRatio: 0.25,
            },
            fixtureBookmark('Last', 3),
        ]);
        const source = join(evidenceDirectory, `imported-outline-${Date.now()}.pdf`);
        await copyFile(generated, source);
        const saved = source;
        await sessions.stop();
        let session: IElectronE2ESession | null = await startElectronE2ESession(`e2e-bookmark-rename-${Date.now()}`, { clean: true });
        onTestFinished(async () => {
            await session?.stop();
        });
        let { page } = session;
        await openPdfInApp(page, source);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');

        await activateBookmark(page, 'Middle');
        await waitForToolbarCurrentPage(page, 3);
        // The toolbar shows the page before its text layer is drawn.
        await expect
            .poll(() => page.$eval('.page_container[data-page="3"]', (node) => node.textContent ?? ''), { timeout: 15_000 })
            .toContain('Metadata matrix page 3');

        const editToggle = await page.$('.document-bookmarks-toolbar__actions button');
        expect(editToggle, 'bookmark editing control is visible').not.toBeNull();
        await clickAsUser(page, editToggle!);
        await waitForFunctionInPage(page, () => document.querySelector('.pdf-bookmarks-tree') !== null);
        const middleRow = await findBookmarkRow(page, 'Middle');
        await clickAsUser(page, middleRow, { button: 'right' });
        await page.waitForSelector('.bookmarks-context-menu .pdf-context-menu__action', { visible: true });
        await clickAsUser(page, '.bookmarks-context-menu .pdf-context-menu__action');
        await page.waitForSelector('.pdf-bookmark-item-input', { visible: true });
        await page.keyboard.down('Control');
        await page.keyboard.press('A');
        await page.keyboard.up('Control');
        await page.keyboard.type('Middle renamed');
        await page.keyboard.press('Enter');
        await waitForFunctionInPage(page, () =>
            Array.from(document.querySelectorAll('.pdf-bookmark-item-row')).some((row) => row.textContent?.trim() === 'Middle renamed'),
        );

        const saveCommit = await saveViaWindowHandle(page);
        expect(await realpath(String(saveCommit.detail.path))).toBe(await realpath(saved));
        const outline = (await readPdfMetadataWithQpdf(saved)).outlines;
        // The fixture puts Middle at a quarter of the page's height from its top.
        const middleDestinationTop = outline.find((item) => item.title === 'Middle renamed')?.dest?.[3];
        expect(middleDestinationTop).toBeCloseTo(594, 0);
        const savedDestinations = outline.map((item) => item.destpageposfrom1 ?? null);
        const savedTitles = outline.map((item) => item.title);

        await session.stop();
        session = await startElectronE2ESession(`e2e-bookmark-rename-reopen-${Date.now()}`, { clean: true });
        page = session.page;
        await openPdfInApp(page, saved);
        await waitForPdfLoaded(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        const navigatedPages: number[] = [];
        const renderedText: boolean[] = [];
        for (const [title, pageNumber] of [
            ['First', 1],
            ['Middle renamed', 3],
            ['Last', 4],
        ] as const) {
            await goToPageViaToolbar(page, 2);
            await waitForToolbarCurrentPage(page, 2);
            await activateBookmark(page, title);
            await waitForViewportQuiet(page);
            const indicator = await readToolbarPageIndicator(page);
            if (indicator.renderedPage === null) {
                throw new Error('Page number was not rendered after bookmark activation');
            }
            navigatedPages.push(indicator.renderedPage);
            const visibleText = await page.$eval(
                `.page_container[data-page="${indicator.renderedPage}"]`,
                (node) => node.textContent ?? '',
            );
            renderedText.push(visibleText.includes(`Metadata matrix page ${pageNumber}`));
        }
        console.log(
            `BOOKMARK_ROUND_TRIP ${JSON.stringify({
                savedTitles,
                savedDestinations,
                navigatedPages,
                renderedText,
            })}`,
        );
        expect(savedTitles).toEqual(['First', 'Middle renamed', 'Last']);
        expect(savedDestinations).toEqual([1, 3, 4]);
        expect(navigatedPages).toEqual([1, 3, 4]);
        expect(renderedText).toEqual([true, true, true]);
    });
});

async function activateBookmark(page: Page, title: string) {
    const row = await findBookmarkRow(page, title);
    await clickAsUser(page, row);
}

async function findBookmarkRow(page: Page, title: string) {
    await waitForFunctionInPage(
        page,
        (expected: string) =>
            Array.from(document.querySelectorAll('.pdf-bookmark-item-row, .document-bookmark-item__row')).some(
                (row) => row.textContent?.trim() === expected,
            ),
        {},
        title,
    );
    const rows = await page.$$('.pdf-bookmark-item-row, .document-bookmark-item__row');
    for (const row of rows) {
        if ((await row.evaluate((element) => element.textContent?.trim())) === title) {
            return row;
        }
    }
    throw new Error(`Bookmark is not rendered: ${title}`);
}

/**
 * Gives the fixture an outline built from `describe`, linked in order. The
 * callback may also add catalog entries the outline refers to.
 */
async function writeOutlineFixture(fixture: string, describe: (pdf: PDFDocument, pages: PDFPage[]) => Array<Record<string, unknown>>) {
    const pdf = await PDFDocument.load(await readFile(fixture));
    const definitions = describe(pdf, pdf.getPages());
    const outlinesRef = pdf.context.nextRef();
    const refs = definitions.map(() => pdf.context.nextRef());
    definitions.forEach((definition, index) =>
        pdf.context.assign(
            refs[index]!,
            pdf.context.obj({
                ...definition,
                Parent: outlinesRef,
                ...(index > 0 ? { Prev: refs[index - 1] } : {}),
                ...(index + 1 < refs.length ? { Next: refs[index + 1] } : {}),
            }),
        ),
    );
    pdf.context.assign(
        outlinesRef,
        pdf.context.obj({
            Type: PDFName.of('Outlines'),
            First: refs[0],
            Last: refs.at(-1),
            Count: refs.length,
        }),
    );
    pdf.catalog.set(PDFName.of('Outlines'), outlinesRef);
    await writeFile(fixture, await pdf.save());
}

/** Each top-level outline item's title and its saved /A and /Dest, as written. */
async function readOutlineTargets(fixture: string) {
    const document = await PDFDocument.load(await readFile(fixture));
    let node: PDFDict | undefined = document.catalog.lookup(PDFName.of('Outlines'), PDFDict).lookup(PDFName.of('First'), PDFDict);
    const targets = [];
    while (node) {
        targets.push({
            title: node.lookup(PDFName.of('Title'), PDFString, PDFHexString).decodeText(),
            action: node.lookup(PDFName.of('A'))?.toString() ?? null,
            dest: node.lookup(PDFName.of('Dest'))?.toString() ?? null,
        });
        node = node.lookupMaybe(PDFName.of('Next'), PDFDict);
    }
    return targets;
}

async function renameBookmarkAsUser(page: Page, title: string, nextTitle: string) {
    await clickAsUser(page, '.document-bookmarks-toolbar__actions button');
    await clickAsUser(page, await findBookmarkRow(page, title), { button: 'right' });
    await page.waitForSelector('.bookmarks-context-menu .pdf-context-menu__action', { visible: true });
    await clickAsUser(page, '.bookmarks-context-menu .pdf-context-menu__action');
    await page.waitForSelector('.pdf-bookmark-item-input', { visible: true });
    // The bookmark editor selects its title when it opens.
    await waitForFunctionInPage(page, () => {
        const input = document.activeElement;
        return input instanceof HTMLInputElement && input.selectionStart === 0 && input.selectionEnd === input.value.length;
    });
    await page.keyboard.type(nextTitle);
    await page.keyboard.press('Enter');
    await findBookmarkRow(page, nextTitle);
}
