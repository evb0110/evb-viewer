import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument, PDFArray, PDFDict, PDFName, PDFString, PDFHexString, StandardFonts } from 'pdf-lib';
import { freeTextAppearanceFixture } from '@tests/helpers/freeTextAppearanceFixture';
import { describe, expect, it } from 'vitest';
import {
    openPdfFromChooser,
    readDownloadBytes,
    readRecoveries,
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it('paints the saved FreeText background and lettering on the first page shown after Save As', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 900, height: 672 } });
        const problems = collectConsoleProblems(page);
        try {
            await openPdfFromChooser(page, {
                name: 'label.pdf',
                mimeType: 'application/pdf',
                buffer: freeTextAppearanceFixture(),
            });
            const original = await page.evaluate(() => window.__evbTestApi!.waitForAutomationEvent('first-page-rendered'));
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await page.getByRole('tab', { name: /Annotations/u }).click();
            await page.locator('.notes-panel [data-tool="select"]').click();
            await page.locator('.pdf-annotation-editor-text-box').dblclick();
            const editor = page.locator('.pdf-annotation-editor-text-box__editor');
            await editor.press('ControlOrMeta+A');
            const replacement = 'Core61 edited text';
            await page.keyboard.insertText(replacement);
            await editor.press('ControlOrMeta+Enter');
            await editor.waitFor({ state: 'hidden' });

            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            // Observe the first frame before triggering Save As. The download can finish
            // while the original canvas is still current, then that canvas is disposed.
            const firstSavedPaint = page.evaluate(async (originalPath) => {
                await window.__evbTestApi!.waitForAutomationEvent('first-page-rendered', ({ detail }) => detail.path !== originalPath);
                const node = document.querySelector<HTMLCanvasElement>(
                    '.page_container--rendered[data-page-raster="current"] .page_canvas__render-layer canvas',
                );
                if (!node) {
                    throw new Error('The saved PDF did not present a current page canvas');
                }
                // Inset the annotation's [100, 600, 400, 640] rectangle on its 600 by 800 pt page.
                const x = node.width / 600;
                const y = node.height / 800;
                const { data } = node.getContext('2d')!.getImageData(104 * x, 164 * y, 292 * x, 32 * y);
                let black = 0;
                let white = 0;
                for (let i = 0; i < data.length; i += 4) {
                    if (data[i]! < 32) {
                        black += 1;
                    } else if (data[i]! > 192) {
                        white += 1;
                    }
                }
                return { black, white, pixels: data.length / 4 };
            }, original.detail.path);
            const [ink, download] = await Promise.all([
                firstSavedPaint,
                page.waitForEvent('download'),
                page.getByRole('menuitem', { name: /^Save As/u }).click(),
            ]);
            const saved = await PDFDocument.load(await readDownloadBytes(download));
            const annotation = saved.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray).lookup(0, PDFDict);
            expect(annotation.lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText()).toBe(replacement);

            expect(ink.black).toBeGreaterThan(ink.pixels * 0.8);
            expect(ink.white).toBeGreaterThan(20);
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });

    it('preserves a text-box replacement while the initial PDF text layer finishes publishing', async () => {
        const context = await lifecycle.browser.newContext();
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        try {
            await page.addInitScript(() => {
                Reflect.set(
                    window,
                    '__heldTextLayerPublication',
                    new Promise<void>((resolvePublication) => {
                        Reflect.set(window, '__releaseTextLayerPublication', resolvePublication);
                    }),
                );
            });
            await openPdfFromChooser(
                page,
                resolve(process.cwd(), 'tests/fixtures/electron/interop/synthetic-annotation-interoperability.pdf'),
            );
            const original = 'Editable interoperability text';
            const replacement = 'Replacement survives text-layer publication';
            const textBox = page.locator('.pdf-annotation-editor-text-box').filter({ hasText: original }).first();
            await textBox.waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            await textBox.dblclick();
            const editor = page.locator('.pdf-annotation-editor-text-box__editor').last();
            await page.waitForFunction(() => document.body.dataset.textLayerPublication === 'held');
            await editor.press('ControlOrMeta+A');
            expect(await page.evaluate(() => window.getSelection()?.toString())).toBe(original);
            await page.evaluate(() => Reflect.get(window, '__releaseTextLayerPublication')());
            await page.waitForFunction(() => document.body.dataset.textLayerPublication === 'published');
            const selectedAfterPublication = await page.evaluate(() => window.getSelection()?.toString());
            await page.keyboard.insertText(replacement);
            const download = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save options',
                    exact: true,
                })
                .click();
            await page.getByRole('menuitem', { name: /^Save As/u }).click();
            const saved = await PDFDocument.load(await readDownloadBytes(await download));
            const annots = saved.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray);
            const contents = Array.from({ length: annots.size() }, (_, index) =>
                annots.lookup(index, PDFDict).lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText(),
            );
            expect.soft(selectedAfterPublication).toBe(original);
            expect(contents, `Saved /Contents: ${JSON.stringify(contents)}`).toContain(replacement);
            expect(problems).toEqual([]);
        } finally {
            await page.evaluate(() => Reflect.get(window, '__releaseTextLayerPublication')?.()).catch(() => undefined);
            await context.close();
        }
    });

    it('reuses dirty recovery bytes for reading changes and protects the next note edit', async () => {
        const pdf = await PDFDocument.create();
        pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
        pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let number = 1; number <= 3; number += 1) {
            pdf.addPage([612, 792]).drawText(`Recovery reading page ${String(number)}`, {
                x: 40,
                y: 740,
                font,
                size: 16,
            });
        }
        const source = Buffer.from(await pdf.save());
        const evidenceDir = resolve(process.cwd(), `.devkit/lane-b/core/w02/app-${process.pid}`);
        mkdirSync(evidenceDir, { recursive: true });
        writeFileSync(resolve(evidenceDir, 'source.pdf'), source);
        const observations: unknown[] = [];
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1280,
                height: 800,
            },
        });
        let problems: string[] = [];
        try {
            const page = await context.newPage();
            problems = collectConsoleProblems(page);
            await openPdfFromChooser(page, {
                name: 'recovery-reading.pdf',
                mimeType: 'application/pdf',
                buffer: source,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });
            await page
                .getByRole('button', {
                    name: 'Place a sticky note on the page.',
                    exact: true,
                })
                .click();
            await page
                .locator('.page_container[data-page="1"]')
                .first()
                .click({
                    position: {
                        x: 200,
                        y: 200,
                    },
                });
            const input = page.getByRole('textbox', {
                name: 'Write annotation note',
                exact: true,
            });
            const acceptedText = 'Accepted note before reading';
            await input.fill(acceptedText);
            await page
                .getByRole('button', {
                    name: 'Minimize note',
                    exact: true,
                })
                .click();

            const readRecovery = async () =>
                (await readRecoveries(page)).find((record) => record.tab) ?? {
                    tab: undefined,
                    bytes: [],
                    notes: new Set<string>(),
                };
            let initial: Awaited<ReturnType<typeof readRecovery>> | undefined;
            await expect
                .poll(
                    async () => {
                        const recovery = await readRecovery();
                        const texts = Array.from(recovery.notes);
                        if (!texts.includes(acceptedText)) {
                            return false;
                        }
                        initial = recovery;
                        return true;
                    },
                    { timeout: 15_000 },
                )
                .toBe(true);
            const initialHash = createHash('sha256').update(Uint8Array.from(initial!.bytes)).digest('hex');
            observations.push({
                event: 'accepted note',
                ref: initial!.tab?.workingCopyRef,
                hash: initialHash,
            });

            for (const number of [2, 3]) {
                // Trusted reading input; the persisted page is the completion
                // boundary, so there is no negative observation delay.
                await page.locator('.page-controls-display').click();
                const pageInput = page.locator('.page-controls-inline-input');
                await pageInput.fill(String(number));
                await pageInput.press('Enter');
                await page
                    .locator(`.page_container[data-page="${String(number)}"] .text-layer`)
                    .filter({ hasText: `Recovery reading page ${String(number)}` })
                    .waitFor({ state: 'visible' });
                await expect.poll(async () => (await readRecovery()).tab?.currentPage, { timeout: 15_000 }).toBe(number);
                const recovery = await readRecovery();
                const hash = createHash('sha256').update(Uint8Array.from(recovery.bytes)).digest('hex');
                observations.push({
                    event: `page ${String(number)}`,
                    ref: recovery.tab?.workingCopyRef,
                    hash,
                });
                expect(recovery.tab?.workingCopyRef).toBe(initial!.tab?.workingCopyRef);
                expect(hash).toBe(initialHash);
            }

            await page.locator('.page-controls-display').click();
            const pageInput = page.locator('.page-controls-inline-input');
            await pageInput.fill('1');
            await pageInput.press('Enter');
            await page
                .getByRole('button', {
                    name: 'Open Note',
                    exact: true,
                })
                .click();
            const draft = 'Protected newer draft after reading';
            await input.fill(draft);
            await expect.poll(async () => Array.from((await readRecovery()).notes), { timeout: 15_000 }).toContain(draft);
            // The draft joins the same document's recovery: no new copy of its bytes.
            const edited = await readRecovery();
            expect(edited.tab?.workingCopyRef).toBe(initial!.tab?.workingCopyRef);
            observations.push({
                event: 'new draft',
                ref: edited.tab?.workingCopyRef,
                drafts: edited.tab?.annotationRecovery?.payload?.drafts,
            });
            await page.reload({ waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await page.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });
            await page
                .getByRole('button', {
                    name: 'Open Note',
                    exact: true,
                })
                .click();
            await expect.poll(() => input.inputValue()).toBe(draft);
            await page
                .getByRole('button', {
                    name: 'Minimize note',
                    exact: true,
                })
                .click();
            const download = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save options',
                    exact: true,
                })
                .click();
            await page.getByRole('menuitem', { name: /^Save As/u }).click();
            const savedPath = resolve(evidenceDir, 'restored.pdf');
            await (await download).saveAs(savedPath);
            const saved = await PDFDocument.load(readFileSync(savedPath));
            expect(saved.getPageCount()).toBe(3);
            const annots = saved.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray);
            const texts = Array.from({ length: annots.size() }, (_, index) =>
                annots.lookup(index, PDFDict).lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText(),
            );
            expect(texts).toContain(draft);
            expect(problems).toEqual([]);
            observations.push({
                event: 'recovered Save As',
                texts,
            });
        } finally {
            writeFileSync(
                resolve(evidenceDir, 'observations.json'),
                JSON.stringify(
                    {
                        observations,
                        problems,
                    },
                    null,
                    2,
                ),
            );
            await context.close();
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });
});
