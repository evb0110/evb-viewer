import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument, PDFArray, PDFDict, PDFName, PDFString, PDFHexString, StandardFonts } from 'pdf-lib';
import { freeTextAppearanceFixture } from '@tests/helpers/freeTextAppearanceFixture';
import { describe, expect, it } from 'vitest';
import {
    addNote,
    noteTexts,
    openPdfFromChooser,
    readDownloadBytes,
    readRecoveries,
    lifecycle,
    settleActiveOpen,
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
                    name: 'Place a note on the page.',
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

    it('preserves notes, drawn ink, and cross-page replies across Save As and reopen', async () => {
        const pdf = await PDFDocument.load(readFileSync(resolve('tests/fixtures/electron/reader-highlight-replies.pdf')));
        const firstPage = pdf.getPage(0);
        const annots = firstPage.node.lookup(PDFName.of('Annots'), PDFArray).asArray();
        const replyRef = annots.find(
            (ref) =>
                pdf.context.lookup(ref, PDFDict).lookupMaybe(PDFName.of('Contents'), PDFString)?.decodeText() ===
                'Reader reply on highlight',
        )!;
        const secondPage = pdf.addPage([612, 792]);
        firstPage.node.set(PDFName.of('Annots'), pdf.context.obj(annots.filter((ref) => ref !== replyRef)));
        secondPage.node.set(PDFName.of('Annots'), pdf.context.obj([replyRef]));
        pdf.context.lookup(replyRef, PDFDict).set(PDFName.of('P'), secondPage.ref);
        const statusRef = pdf.context.register(
            pdf.context.obj({
                Type: 'Annot',
                Subtype: 'Text',
                IRT: pdf.context.lookup(replyRef, PDFDict).get(PDFName.of('IRT'))!,
                P: firstPage.ref,
                Rect: [100, 100, 120, 120],
                Contents: PDFString.of(''),
                T: PDFString.of('Status reviewer'),
                State: PDFString.of('Accepted'),
                StateModel: PDFString.of('Review'),
            }),
        );
        firstPage.node.lookup(PDFName.of('Annots'), PDFArray).push(statusRef);
        const source = Buffer.from(await pdf.save({ useObjectStreams: false }));

        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 800 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        let reopened: Awaited<ReturnType<typeof context.newPage>> | undefined;
        try {
            await openPdfFromChooser(page, {
                name: 'notes-ink-replies.pdf',
                mimeType: 'application/pdf',
                buffer: source,
            });
            await settleActiveOpen(page);
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await page.getByRole('tab', { name: /Annotations/u }).click();
            const replyLocator = page.locator('[data-testid="annotation-note-reply"]');
            await expect.poll(() => replyLocator.count()).toBe(3);
            const initialReplies = await replyLocator.allTextContents();
            expect(initialReplies.join('\n')).toContain('Reader reply on highlight');
            expect(initialReplies.join('\n')).toContain('Reader reply on square');
            expect(initialReplies.join('\n')).toContain('Accepted');

            const noteText = 'Saved note with ink and replies';
            await addNote(page, noteText, { x: 160, y: 260 });

            const shapes = page.locator('.page_container[data-page="1"] [data-annotation-kind="shape"]');
            const shapesBeforeDraw = await shapes.count();
            await page.locator('.notes-panel [data-tool="draw"]').click();
            const pageBox = (await page.locator('.page_container--rendered[data-page="1"]').first().boundingBox())!;
            await page.mouse.move(pageBox.x + 120, pageBox.y + 380);
            await page.mouse.down();
            await page.mouse.move(pageBox.x + 220, pageBox.y + 420, { steps: 6 });
            await page.mouse.move(pageBox.x + 280, pageBox.y + 390, { steps: 6 });
            await page.mouse.up();
            await expect.poll(() => shapes.count()).toBe(shapesBeforeDraw + 1);

            await page.locator('#editor-global-toolbar-host button[aria-label^="Undo"]:not([disabled])').first().click();
            await expect.poll(() => shapes.count()).toBe(shapesBeforeDraw);
            await page.locator('#editor-global-toolbar-host button[aria-label^="Redo"]:not([disabled])').first().click();
            await expect.poll(() => shapes.count()).toBe(shapesBeforeDraw + 1);

            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            const [download] = await Promise.all([
                page.waitForEvent('download'),
                page.getByRole('menuitem', { name: /^Save As/u }).click(),
            ]);
            const savedBytes = await readDownloadBytes(download);
            const saved = await PDFDocument.load(savedBytes);
            expect(saved.getPageCount()).toBe(2);
            expect(noteTexts(saved, '/Text')).toContain(noteText);
            const page1Dicts = saved
                .getPage(0)
                .node.lookup(PDFName.of('Annots'), PDFArray)
                .asArray()
                .map((ref) => saved.context.lookup(ref, PDFDict));
            const inkAnnot = page1Dicts.find((dict) => dict.lookupMaybe(PDFName.of('Subtype'), PDFName)?.asString() === '/Ink');
            expect(inkAnnot?.lookupMaybe(PDFName.of('InkList'), PDFArray)?.size() ?? 0).toBeGreaterThan(0);
            expect(page1Dicts.some((dict) => dict.lookupMaybe(PDFName.of('State'), PDFString)?.decodeText() === 'Accepted')).toBe(true);
            const page2Dicts = saved
                .getPage(1)
                .node.lookup(PDFName.of('Annots'), PDFArray)
                .asArray()
                .map((ref) => saved.context.lookup(ref, PDFDict));
            expect(
                page2Dicts.some(
                    (dict) =>
                        dict.has(PDFName.of('IRT')) &&
                        dict.lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText() === 'Reader reply on highlight',
                ),
            ).toBe(true);

            reopened = await context.newPage();
            await openPdfFromChooser(reopened, {
                name: 'notes-ink-replies-reopened.pdf',
                mimeType: 'application/pdf',
                buffer: savedBytes,
            });
            await settleActiveOpen(reopened);
            await reopened.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await reopened.getByRole('tab', { name: /Annotations/u }).click();
            await expect.poll(() => reopened!.locator('[data-testid="annotation-note-reply"]').count()).toBe(3);
            const reopenedText = await reopened.locator('.notes-panel').innerText();
            expect(reopenedText).toContain(noteText);
            expect(reopenedText).toContain('Reader reply on highlight');
            expect(reopenedText).toContain('Reader reply on square');
            expect(reopenedText).toContain('Accepted');
            expect(problems).toEqual([]);
        } finally {
            await reopened?.close();
            await context.close();
        }
    });

    it('opens an encrypted PDF with password, saves a password-free edited copy, and reopens without a password', async () => {
        const encryptedBytes = Buffer.from(
            readFileSync(resolve('tests/fixtures/electron/password-protected.pdf.b64'), 'utf8').trim(),
            'base64',
        );
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 800 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        let reopened: Awaited<ReturnType<typeof context.newPage>> | undefined;
        try {
            await openPdfFromChooser(page, {
                name: 'encrypted-input.pdf',
                mimeType: 'application/pdf',
                buffer: encryptedBytes,
            });
            const passwordInput = page.locator('[role="dialog"] input[type="password"]');
            await passwordInput.waitFor({ state: 'visible', timeout: 30_000 });
            await passwordInput.fill('frame-secret');
            await passwordInput.press('Enter');
            await settleActiveOpen(page);
            await page.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });

            const noteText = 'Note saved on decrypted PDF';
            await addNote(page, noteText, { x: 180, y: 200 });

            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            await page.getByRole('menuitem', { name: /^Save As/u }).click();
            const continueButton = page.locator('[data-testid="unencrypted-save-continue"]');
            await continueButton.waitFor({ state: 'visible', timeout: 15_000 });
            const [download] = await Promise.all([page.waitForEvent('download'), continueButton.click()]);
            const savedBytes = await readDownloadBytes(download);
            const saved = await PDFDocument.load(savedBytes);
            expect(saved.getPageCount()).toBeGreaterThanOrEqual(1);
            expect(noteTexts(saved, '/Text')).toContain(noteText);

            reopened = await context.newPage();
            await openPdfFromChooser(reopened, {
                name: 'decrypted-output.pdf',
                mimeType: 'application/pdf',
                buffer: savedBytes,
            });
            await settleActiveOpen(reopened);
            await reopened.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });
            expect(await reopened.locator('input[type="password"]').count()).toBe(0);
            await reopened.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await reopened.getByRole('tab', { name: /Annotations/u }).click();
            await expect.poll(() => reopened!.locator('.notes-panel').innerText()).toContain(noteText);
            expect(problems).toEqual([]);
        } finally {
            await reopened?.close();
            await context.close();
        }
    });

    it('keeps highlight replies when highlighting across existing highlights, across Save As, reopen, and Undo', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const pdfPage = pdf.addPage([612, 792]);
        const fontSize = 16;
        const firstPhrase = 'First highlighted';
        const middlePhrase = ' word middle ';
        const secondPhrase = 'Second highlighted';
        pdfPage.drawText(`${firstPhrase}${middlePhrase}${secondPhrase}`, {
            x: 40,
            y: 720,
            font,
            size: fontSize,
        });
        const x1Start = 40;
        const x1End = x1Start + font.widthOfTextAtSize(firstPhrase, fontSize);
        const x2Start = x1Start + font.widthOfTextAtSize(`${firstPhrase}${middlePhrase}`, fontSize);
        const x2End = x2Start + font.widthOfTextAtSize(secondPhrase, fontSize);
        const defaultHighlightRgb = [1, 212 / 255, 0];
        const olderHighlight = pdf.context.register(
            pdf.context.obj({
                Type: 'Annot',
                Subtype: 'Highlight',
                P: pdfPage.ref,
                NM: PDFString.of('older-hl'),
                CreationDate: PDFString.of('D:20210101000000Z'),
                Rect: [x1Start, 716, x1End, 738],
                QuadPoints: [x1Start, 738, x1End, 738, x1Start, 716, x1End, 716],
                C: defaultHighlightRgb,
                Contents: PDFString.of('First note'),
                F: 4,
            }),
        );
        const newerHighlight = pdf.context.register(
            pdf.context.obj({
                Type: 'Annot',
                Subtype: 'Highlight',
                P: pdfPage.ref,
                NM: PDFString.of('newer-hl'),
                CreationDate: PDFString.of('D:20220101000000Z'),
                Rect: [x2Start, 716, x2End, 738],
                QuadPoints: [x2Start, 738, x2End, 738, x2Start, 716, x2End, 716],
                C: defaultHighlightRgb,
                Contents: PDFString.of('Second note'),
                F: 4,
            }),
        );
        const replyText = 'Reply on newer highlight';
        const replyAnnot = pdf.context.register(
            pdf.context.obj({
                Type: 'Annot',
                Subtype: 'Text',
                P: pdfPage.ref,
                IRT: newerHighlight,
                Rect: [x2Start, 716, x2Start + 20, 736],
                Contents: PDFString.of(replyText),
                T: PDFString.of('Reviewer'),
            }),
        );
        pdfPage.node.set(PDFName.of('Annots'), pdf.context.obj([olderHighlight, newerHighlight, replyAnnot]));
        const source = Buffer.from(await pdf.save({ useObjectStreams: false }));

        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 800 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        let reopened: Awaited<ReturnType<typeof context.newPage>> | undefined;
        try {
            await openPdfFromChooser(page, {
                name: 'highlight-across-replies.pdf',
                mimeType: 'application/pdf',
                buffer: source,
            });
            await settleActiveOpen(page);
            const renderedPage = page.locator('.page_container[data-page="1"]');
            await renderedPage.locator('.text-layer span').first().waitFor({ state: 'visible' });
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await page.getByRole('tab', { name: /Annotations/u }).click();
            await expect.poll(() => renderedPage.locator('[data-annotation-kind="text-markup"]').count()).toBe(2);
            await expect
                .poll(() => page.locator('[data-testid="annotation-note-reply"]').allTextContents())
                .toEqual([expect.stringContaining(replyText)]);

            await page.locator('.notes-panel [data-tool="highlight"]').click();
            await page.locator('.notes-panel [data-tool="highlight"][aria-pressed="true"]').waitFor();
            const bounds = (await renderedPage.boundingBox())!;
            const y = bounds.y + ((792 - 727) * bounds.height) / 792;
            await page.mouse.move(bounds.x + ((x1Start + 4) * bounds.width) / 612, y);
            await page.mouse.down();
            await page.mouse.move(bounds.x + ((x2End - 4) * bounds.width) / 612, y, { steps: 15 });
            await page.mouse.up();

            await expect.poll(() => renderedPage.locator('[data-annotation-kind="text-markup"]').count()).toBe(1);
            await expect
                .poll(() => page.locator('[data-testid="annotation-note-reply"]').allTextContents())
                .toEqual([expect.stringContaining(replyText)]);

            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            const [mergedDownload] = await Promise.all([
                page.waitForEvent('download'),
                page.getByRole('menuitem', { name: /^Save As/u }).click(),
            ]);
            const mergedBytes = await readDownloadBytes(mergedDownload);
            const mergedPdf = await PDFDocument.load(mergedBytes);
            const mergedAnnots = mergedPdf
                .getPage(0)
                .node.lookup(PDFName.of('Annots'), PDFArray)
                .asArray()
                .map((ref) => mergedPdf.context.lookup(ref, PDFDict));
            expect(
                mergedAnnots.filter((dict) => dict.lookupMaybe(PDFName.of('Subtype'), PDFName)?.asString() === '/Highlight'),
            ).toHaveLength(1);
            expect(
                mergedAnnots.some(
                    (dict) =>
                        dict.has(PDFName.of('IRT')) &&
                        dict.lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText() === replyText,
                ),
            ).toBe(true);

            reopened = await context.newPage();
            await openPdfFromChooser(reopened, {
                name: 'highlight-across-replies-reopened.pdf',
                mimeType: 'application/pdf',
                buffer: mergedBytes,
            });
            await settleActiveOpen(reopened);
            await reopened.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await reopened.getByRole('tab', { name: /Annotations/u }).click();
            await expect
                .poll(() => reopened!.locator('[data-testid="annotation-note-reply"]').allTextContents())
                .toEqual([expect.stringContaining(replyText)]);

            await page.locator('#editor-global-toolbar-host button[aria-label^="Undo"]:not([disabled])').first().click();
            await expect.poll(() => renderedPage.locator('[data-annotation-kind="text-markup"]').count()).toBe(2);
            await expect
                .poll(() => page.locator('[data-testid="annotation-note-reply"]').allTextContents())
                .toEqual([expect.stringContaining(replyText)]);
            expect(problems).toEqual([]);
        } finally {
            await reopened?.close();
            await context.close();
        }
    });

    it('asks before extracting pages from an encrypted PDF, writes nothing on cancel, and extracts on confirm', async () => {
        const encryptedBytes = Buffer.from(
            readFileSync(resolve('tests/fixtures/electron/password-protected.pdf.b64'), 'utf8').trim(),
            'base64',
        );
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 800 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        let downloadCount = 0;
        page.on('download', () => {
            downloadCount += 1;
        });
        try {
            await openPdfFromChooser(page, {
                name: 'encrypted-extract.pdf',
                mimeType: 'application/pdf',
                buffer: encryptedBytes,
            });
            const passwordInput = page.locator('[role="dialog"] input[type="password"]');
            await passwordInput.waitFor({ state: 'visible', timeout: 30_000 });
            await passwordInput.fill('frame-secret');
            await passwordInput.press('Enter');
            await settleActiveOpen(page);
            await page.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });

            const thumb1 = page.locator('.workspace-host[data-workspace-active="true"] [data-thumbnail-page="1"]');
            if (!(await thumb1.isVisible())) {
                await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            }
            const pagesTab = page.getByRole('tab', { name: 'Pages', exact: true });
            if (await pagesTab.isVisible()) {
                await pagesTab.click();
            }
            await thumb1.waitFor({ state: 'visible', timeout: 15_000 });

            const tabs = page.locator('[data-tab-list] [role="tab"]');
            expect(await tabs.count()).toBe(1);

            await thumb1.click({ button: 'right' });
            await page.getByRole('menuitem', { name: 'Extract to New PDF', exact: true }).click();

            const cancelButton = page.locator('[data-testid="unencrypted-save-cancel"]');
            const continueButton = page.locator('[data-testid="unencrypted-save-continue"]');
            await cancelButton.waitFor({ state: 'visible', timeout: 15_000 });
            expect(downloadCount).toBe(0);
            expect(await tabs.count()).toBe(1);

            await cancelButton.click();
            await cancelButton.waitFor({ state: 'hidden', timeout: 15_000 });
            expect(downloadCount).toBe(0);
            expect(await tabs.count()).toBe(1);

            await thumb1.click({ button: 'right' });
            await page.getByRole('menuitem', { name: 'Extract to New PDF', exact: true }).click();
            await continueButton.waitFor({ state: 'visible', timeout: 15_000 });
            const [download] = await Promise.all([page.waitForEvent('download'), continueButton.click()]);
            const extractedBytes = await readDownloadBytes(download);
            const extracted = await PDFDocument.load(extractedBytes);
            expect(extracted.getPageCount()).toBe(1);
            await expect.poll(() => tabs.count()).toBe(2);

            // Confirming Extract must not skip the prompt when later saving the original.
            await tabs.first().click();
            await addNote(page, 'Edit after extract', { x: 180, y: 200 });
            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            await page.getByRole('menuitem', { name: /^Save As/u }).click();
            await cancelButton.waitFor({ state: 'visible', timeout: 15_000 });
            await cancelButton.click();
            await cancelButton.waitFor({ state: 'hidden', timeout: 15_000 });
            expect(downloadCount).toBe(1);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    });
});
