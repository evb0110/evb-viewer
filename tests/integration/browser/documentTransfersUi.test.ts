import { PDFDocument, StandardFonts } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    freezeWindow,
    addNote,
    noteTexts,
    readDownloadBytes,
    readRecoveries,
    readWindowLocks,
    installPickerHandleFixture,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';
import { createReadingBook, readReadingView } from './documentReadingTestHelpers';

describe('browser document lifecycle UI', () => {
    // T2 (#1284): a frozen or throttled window is alive while it holds its
    // window lock. A second window must not take its checkpoint or its
    // documents, and the owner's later notes stay recoverable.
    it('leaves a frozen window its recovery and recovers its later notes after it closes', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        pdf.addPage([612, 792]).drawText('Frozen owner recovery', {
            x: 72,
            y: 720,
            font,
            size: 18,
        });
        const source = Buffer.from(await pdf.save());
        const firstNote = 'Note before the freeze';
        const secondNote = 'Note after the resume';
        const consoleProblems: string[][] = [];
        try {
            const context = await lifecycle.browser.newContext({
                viewport: {
                    width: 1_280,
                    height: 800,
                },
            });
            await context.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            async function openWindow(prepare?: (page: Page) => Promise<unknown>) {
                const page = await context.newPage();
                consoleProblems.push(collectConsoleProblems(page));
                await prepare?.(page);
                await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
                await waitForOpenFileReady(page);
                return page;
            }
            const owner = await openWindow();
            keepFileChooserInterceptionEnabled(owner);
            const chooser = owner.waitForEvent('filechooser');
            await owner
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (
                await chooser
            ).setFiles({
                name: 'frozen-owner.pdf',
                mimeType: 'application/pdf',
                buffer: source,
            });
            await owner.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });
            await addNote(owner, firstNote, {
                x: 200,
                y: 200,
            });
            await expect
                .poll(async () => (await readRecoveries(owner)).map((record) => [...record.notes]), { timeout: 15_000 })
                .toEqual([[firstNote]]);
            const [ownerRecord] = await readRecoveries(owner);
            const ownerId = ownerRecord!.ownerId;
            await expect.poll(async () => (await readWindowLocks(owner)).held, { timeout: 15_000 }).toContain(ownerId);

            const resumeOwner = await freezeWindow(context, owner);

            // However long the owner stays silent, its held lock says it is alive.
            const second = await openWindow((page) =>
                page.addInitScript((aheadMs) => {
                    const now = Date.now.bind(Date);
                    Date.now = () => now() + aheadMs;
                }, 60_000),
            );
            expect((await readWindowLocks(second)).held).toContain(ownerId);
            expect((await readRecoveries(second)).map((record) => record.ownerId)).toEqual([ownerId]);
            expect(await second.locator('.page_container').count()).toBe(0);

            await resumeOwner();
            await addNote(owner, secondNote, {
                x: 300,
                y: 400,
            });
            await expect
                .poll(async () => (await readRecoveries(second)).map((record) => [...record.notes].sort()), { timeout: 15000 })
                .toContainEqual([secondNote, firstNote].sort());

            // Closing the window releases its lock, the browser's proof that
            // the owner is gone; its checkpoint is recoverable at once.
            await owner.close();
            await expect.poll(async () => (await readWindowLocks(second)).held, { timeout: 15_000 }).not.toContain(ownerId);
            const recovered = await openWindow();
            await recovered.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });
            await expect
                .poll(() => recovered.locator('.pdf-annotation-editor-layer [data-annotation-id][data-annotation-kind="note"]').count(), {
                    timeout: 15_000,
                })
                .toBe(2);
            const download = recovered.waitForEvent('download');
            await recovered
                .getByRole('button', {
                    name: 'Save options',
                    exact: true,
                })
                .click();
            await recovered.getByRole('menuitem', { name: /^Save As/u }).click();
            const saved = await PDFDocument.load(await readDownloadBytes(await download));
            expect(noteTexts(saved)).toEqual(new Set([firstNote, secondNote]));
            expect(consoleProblems.flat()).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });

    // T3 and T4: one file opened in two windows is two documents. The first Save writes the file; the
    // second finds it changed since its window opened it, is refused, and offers Save As.
    it("refuses the later of two windows' Saves to one file and offers Save As", async () => {
        const fileName = 'two-windows.pdf';
        const book = await createReadingBook('Two windows', fileName);
        const context = await lifecycle.browser.newContext({ viewport: { width: 1_280, height: 900 } });
        try {
            await context.addInitScript(installPickerHandleFixture);
            await context.addInitScript((name) => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showOpenFilePicker', async () => [new File([], name)]);
            }, fileName);
            const windows: Page[] = [];
            for (const note of ['First window note', 'Second window note']) {
                const page = await context.newPage();
                await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
                await waitForOpenFileReady(page);
                if (windows.length === 0) {
                    await page.evaluate(
                        async ({ name, content }) => {
                            const output = await (
                                await (await navigator.storage.getDirectory()).getFileHandle(name, { create: true })
                            ).createWritable();
                            await output.write(Uint8Array.from(content));
                            await output.close();
                        },
                        { name: fileName, content: Array.from(book.buffer) },
                    );
                }
                await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
                await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Two windows page 1');
                await settleActiveOpen(page);
                await addNote(page, note, { x: 90, y: 100 });
                windows.push(page);
            }
            const readFile = (page: Page) =>
                page
                    .evaluate(async (name) => {
                        const file = await (await (await navigator.storage.getDirectory()).getFileHandle(name)).getFile();
                        return Array.from(new Uint8Array(await file.arrayBuffer()));
                    }, fileName)
                    .then(async (bytes) => noteTexts(await PDFDocument.load(Uint8Array.from(bytes))));
            const [first, second] = windows as [Page, Page];
            const firstSave = first.locator('.save-split-primary').first();
            await expect.poll(() => firstSave.isDisabled(), { timeout: 15_000 }).toBe(false);
            await firstSave.click();
            await expect.poll(() => firstSave.getAttribute('aria-busy'), { timeout: 15_000 }).toBe('false');
            await expect.poll(() => firstSave.isDisabled(), { timeout: 15_000 }).toBe(true);
            expect(await readFile(first)).toEqual(new Set(['First window note']));

            const secondSave = second.locator('.save-split-primary').first();
            await expect.poll(() => secondSave.isDisabled(), { timeout: 15_000 }).toBe(false);
            await secondSave.click();
            await expect.poll(() => secondSave.getAttribute('aria-busy'), { timeout: 15_000 }).toBe('false');
            expect(await readFile(second)).toEqual(new Set(['First window note']));
            expect(await secondSave.isDisabled()).toBe(false);
            await second.getByRole('button', { name: 'Save options', exact: true }).click();
            const download = second.waitForEvent('download');
            await second.evaluate(() => Reflect.set(window, 'showSaveFilePicker', undefined));
            await second.getByRole('menuitem', { name: /^Save As/u }).click();
            // Save As overlays this window's unsaved edits on the file as it is now.
            const expectedNotes = new Set(['First window note', 'Second window note']);
            expect(noteTexts(await PDFDocument.load(await readDownloadBytes(await download)))).toEqual(expectedNotes);
            // The download is published before Save As adopts its revision in this window.
            await expect
                .poll(() => second.locator('.status-save-dot-button').getAttribute('aria-label'), { timeout: 15_000 })
                .toBe('All changes saved');
            await second.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await second.getByRole('tab', { name: 'Annotations', exact: true }).click();
            await expect
                .poll(async () => new Set(await second.locator('.notes-list .note-item-text').allTextContents()), { timeout: 15_000 })
                .toEqual(expectedNotes);
        } finally {
            await context.close();
        }
    });
});
