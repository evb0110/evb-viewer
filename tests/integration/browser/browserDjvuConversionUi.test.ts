import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {mkdtemp, rm, stat} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {PDFDocument, PDFArray, PDFDict, PDFName, PDFRawStream, PDFRef, PDFString, PDFHexString} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    readPersistedDocumentBytes,
} from './documentLifecycleTestHelpers';

import {
    createLargePrintDjvu,
    expectSwatch,
    installDjvuPrintProbe,
    printPages,
    verifyTransientDjvuPrintPdf,
    type IDjvuPrintProbe,
} from './browserDjvuPrintTestHelpers';

describe('browser document lifecycle UI', () => {
    it('explains the missing components of an indirect DjVu index, then opens it with them', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-djvu-index-only-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        try {
            const page = await context.newPage();
            const pageErrors: string[] = [];
            page.on('pageerror', (error) => pageErrors.push(error.message));
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.deleteProperty(window, 'showOpenFilePicker');
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const indirectDir = resolve(process.cwd(), 'tests/fixtures/djvu/sources/indirect');
            const indexFile = {
                name: 'café-index.djvu',
                mimeType: 'image/vnd.djvu',
                buffer: readFileSync(resolve(indirectDir, 'index.djvu')),
            };

            const chooserPromise = page.waitForEvent('filechooser');
            await page.locator('.start-open-panel .open-panel-cta').click();
            await (await chooserPromise).setFiles(indexFile);
            const toast = page.locator('.app-toast-failure');
            await toast.waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            const text = await toast.innerText();
            writeFileSync(
                resolve(evidenceDir, 'visible.json'),
                JSON.stringify(
                    {
                        text,
                        pageErrors,
                    },
                    null,
                    2,
                ),
            );
            await page.screenshot({path: resolve(evidenceDir, 'toast.png')});

            // C4: the failure itself explains why and how to open the document.
            expect(text).toContain(
                'This DjVu index keeps its pages in separate files. Open it again and select the index together with the files next to it.',
            );
            expect(text).not.toContain('The file could not be opened.');
            expect(await toast.count()).toBe(1);

            // Selecting the index with the files beside it opens its pages from them.
            const componentChooser = page.waitForEvent('filechooser');
            await page.locator('.start-open-panel .open-panel-cta').click();
            await (
                await componentChooser
            ).setFiles([
                indexFile,
                ...['low-dpi.djvu', 'high-dpi.djvu'].map((name) => ({
                    name,
                    mimeType: 'image/vnd.djvu',
                    buffer: readFileSync(resolve(indirectDir, name)),
                })),
            ]);
            const sourceImage = page.locator('[data-testid="document-page-source-image"]').first();
            await sourceImage.waitFor({
                state: 'visible',
                timeout: 60_000,
            });
            await expect.poll(() => sourceImage.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBeGreaterThan(0);
            await expect.poll(() => page.locator('.page-controls').first().innerText()).toMatch(/\b2\b/u);
            await expect
                .poll(() => page.locator('[data-tab-list] [role="tab"][aria-selected="true"]').textContent())
                .toContain('café-index.djvu');
            await page.screenshot({path: resolve(evidenceDir, 'opened-with-components.png')});
            expect(pageErrors).toEqual([]);
        } finally {
            await context.close();
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);

    it('opens and converts DjVu documents above the former browser limits', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-djvu-former-limits-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        const openFixture = async (name: string) => {
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (await chooser).setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/sources', name));
            return {
                page,
                problems,
            };
        };
        try {
            // A 10000x8001 page: 80 million pixels, above the former 45-megapixel open limit.
            const huge = await openFixture('huge-page.djvu');
            const sourceImage = huge.page.locator('[data-testid="document-page-source-image"]').first();
            await sourceImage.waitFor({
                state: 'visible',
                timeout: 90_000,
            });
            await expect.poll(() => sourceImage.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBeGreaterThan(0);
            await huge.page.screenshot({path: resolve(evidenceDir, 'huge-page.png')});
            expect(huge.problems).toEqual([]);

            // 501 pages, above the former 500-page conversion limit.
            const many = await openFixture('browser-boundary-501-pages.djvu');
            const pageControls = many.page.locator('.page-controls').first();
            await expect.poll(() => pageControls.innerText(), {timeout: 90_000}).toMatch(/\b501\b/u);
            await many.page
                .getByRole('button', {name: /Convert to PDF/u})
                .filter({visible: true})
                .first()
                .click();
            const dialog = many.page.getByRole('dialog');
            await dialog.waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            const convertButton = dialog.getByRole('button', {
                name: 'Convert',
                exact: true,
            });
            await expect.poll(() => convertButton.isEnabled(), {timeout: 90_000}).toBe(true);
            await convertButton.click();
            await many.page.locator('.page_container--rendered .page_canvas canvas').first().waitFor({
                state: 'visible',
                timeout: 120_000,
            });
            await expect
                .poll(() => many.page.locator('[data-tab-list] [role="tab"][aria-selected="true"]').textContent())
                .toContain('browser-boundary-501-pages.pdf');
            await expect.poll(() => pageControls.innerText()).toMatch(/\b501\b/u);
            await many.page.screenshot({path: resolve(evidenceDir, 'converted-501.png')});
            expect(many.problems).toEqual([]);
        } finally {
            await context.close();
        }
    }, 300_000);

    it('keeps the DjVu outline in a compact PDF at source detail', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-djvu-compact-outline-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        try {
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            // Three 96x96 pages; the outline names pages by component id and by number.
            await (await chooser).setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/sources/bookmark-component-ids.djvu'));
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor({
                state: 'visible',
                timeout: 60_000,
            });
            await page
                .getByRole('button', {name: /Convert to PDF/u})
                .filter({visible: true})
                .first()
                .click();
            const dialog = page.getByRole('dialog');
            await dialog.waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            const convertButton = dialog.getByRole('button', {
                name: 'Convert',
                exact: true,
            });
            await expect.poll(() => convertButton.isEnabled(), {timeout: 60_000}).toBe(true);
            // The recommended method is the compact one; bookmarks are kept by default.
            expect(await dialog.getByRole('checkbox', {name: 'Preserve bookmarks'}).isChecked()).toBe(true);
            await convertButton.click();
            await page.locator('.page_container--rendered .page_canvas canvas').first().waitFor({
                state: 'visible',
                timeout: 120_000,
            });
            const pdfRef = await page.evaluate(() => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                return api?.readActiveWorkspaceStateValues?.<{originalPath: string}>(['originalPath']).originalPath ?? null;
            });
            expect(pdfRef).toMatch(/\.pdf$/u);
            const bytes = Uint8Array.from(await readPersistedDocumentBytes(page, pdfRef!));
            writeFileSync(resolve(evidenceDir, 'compact.pdf'), bytes);
            const pdf = await PDFDocument.load(bytes, {updateMetadata: false});
            const pageRefs = pdf.getPages().map((pdfPage) => pdfPage.ref.toString());
            const outline: string[] = [];
            let node = pdf.context.lookup(pdf.context.lookup(pdf.catalog.get(PDFName.of('Outlines')), PDFDict).get(PDFName.of('First')));
            while (node instanceof PDFDict) {
                const title = node.get(PDFName.of('Title'));
                const destination = node.get(PDFName.of('Dest'));
                const target = destination instanceof PDFArray ? destination.get(0) : null;
                outline.push(
                    `${title instanceof PDFHexString || title instanceof PDFString ? title.decodeText() : ''} -> ${target instanceof PDFRef ? pageRefs.indexOf(target.toString()) + 1 : 0}`,
                );
                node = pdf.context.lookup(node.get(PDFName.of('Next')));
            }
            expect(outline).toEqual(['Page one -> 1', 'Page two component target -> 2', 'Page three numeric control -> 3']);
            // Source detail: each page keeps its 96 pixels across.
            const imageWidths = [...pdf.context.enumerateIndirectObjects()]
                .map(([, object]) => object)
                .filter(
                    (object): object is PDFRawStream =>
                        object instanceof PDFRawStream && object.dict.get(PDFName.of('Subtype'))?.toString() === '/Image',
                )
                .map((image) => image.dict.get(PDFName.of('Width'))?.toString());
            expect(imageWidths).toEqual(['96', '96', '96']);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    }, 240_000);

    it('keeps a bitonal DjVu as bilevel masks in a compact PDF', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-djvu-compact-masks-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        try {
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            // Page 1 is a JB2 mask; page 2 is an IW44 background only.
            await (await chooser).setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu'));
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor({
                state: 'visible',
                timeout: 60_000,
            });
            await page
                .getByRole('button', {name: /Convert to PDF/u})
                .filter({visible: true})
                .first()
                .click();
            const dialog = page.getByRole('dialog');
            await dialog.waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            const convertButton = dialog.getByRole('button', {
                name: 'Convert',
                exact: true,
            });
            await expect.poll(() => convertButton.isEnabled(), {timeout: 60_000}).toBe(true);
            await convertButton.click();
            await page.locator('.page_container--rendered .page_canvas canvas').first().waitFor({
                state: 'visible',
                timeout: 120_000,
            });
            const pdfRef = await page.evaluate(() => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                return api?.readActiveWorkspaceStateValues?.<{originalPath: string}>(['originalPath']).originalPath ?? null;
            });
            expect(pdfRef).toMatch(/\.pdf$/u);
            const bytes = Uint8Array.from(await readPersistedDocumentBytes(page, pdfRef!));
            writeFileSync(resolve(evidenceDir, 'compact.pdf'), bytes);
            const pdf = await PDFDocument.load(bytes, {updateMetadata: false});
            // As desktop writes it: page 1, a JB2 mask, stays a bilevel image
            // mask at the source resolution; page 2, background only, is a photo.
            const pageImages = pdf.getPages().map((pdfPage) => {
                const xObjects = pdfPage.node.Resources()?.lookup(PDFName.of('XObject'), PDFDict);
                const image = xObjects
                    ?.values()
                    .map((value) => pdf.context.lookup(value))
                    .find((value) => value instanceof PDFRawStream);
                return image instanceof PDFRawStream
                    ? {
                          width: image.dict.get(PDFName.of('Width'))?.toString(),
                          mask: image.dict.get(PDFName.of('ImageMask'))?.toString() ?? null,
                          filter: image.dict.get(PDFName.of('Filter'))?.toString() ?? null,
                      }
                    : null;
            });
            expect(pageImages).toEqual([
                expect.objectContaining({
                    width: '512',
                    mask: 'true',
                }),
                {
                    width: '512',
                    mask: null,
                    filter: '/DCTDecode',
                },
            ]);
            expect(pageImages[0]?.filter).not.toBe('/DCTDecode');
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    }, 240_000);

    it('prints a DjVu document through the browser print dialog', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-djvu-print-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        try {
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                // The print dialog's sheets, as the browser would print them.
                window.print = () => {
                    const sheets = Array.from(document.querySelectorAll<HTMLImageElement>('.browser-print-page img')).map((image) => {
                        const canvas = document.createElement('canvas');
                        canvas.width = image.naturalWidth;
                        canvas.height = image.naturalHeight;
                        canvas.getContext('2d')!.drawImage(image, 0, 0);
                        const pixels = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height).data;
                        let ink = 0;
                        for (let index = 0; index < pixels.length; index += 4) {
                            if (pixels[index]! < 128 && pixels[index + 1]! < 128 && pixels[index + 2]! < 128) {
                                ink += 1;
                            }
                        }
                        return {
                            ink,
                            image: canvas.toDataURL(),
                        };
                    });
                    const css = Array.from(document.querySelectorAll('style'), (style) => style.textContent).join('\n');
                    Reflect.set(window.top!, '__djvuPrint', {
                        sheets,
                        sizes: Array.from(css.matchAll(/size:\s*([\d.]+)pt ([\d.]+)pt/gu), ([, width, height]) => [
                            Number(width),
                            Number(height),
                        ]),
                    });
                };
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            // Page 1 is a JB2 mask of four black lines; page 2 is faint pencil.
            await (await chooser).setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu'));
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor({
                state: 'visible',
                timeout: 60_000,
            });
            await page
                .getByRole('button', {
                    name: 'Print',
                    exact: true,
                })
                .click();
            await page
                .getByRole('button', {
                    name: 'Print...',
                    exact: true,
                })
                .click();
            await expect.poll(() => page.evaluate(() => Boolean(Reflect.get(window, '__djvuPrint'))), {timeout: 60_000}).toBe(true);
            const sheets = await page.evaluate(
                () => (Reflect.get(window, '__djvuPrint') as {sheets: Array<{ink: number; image: string}>}).sheets,
            );
            for (const [index, sheet] of sheets.entries()) {
                writeFileSync(resolve(evidenceDir, `printed-${index + 1}.png`), Buffer.from(sheet.image.split(',')[1]!, 'base64'));
            }
            expect(sheets).toHaveLength(2);
            expect(sheets[0]!.ink).toBeGreaterThan(1_000);

            // Facing pages lay both converted pages out on one forced portrait sheet.
            await page.evaluate(() => Reflect.deleteProperty(window, '__djvuPrint'));
            await page
                .getByRole('button', {
                    name: 'Print',
                    exact: true,
                })
                .click();
            await page
                .getByRole('button', {
                    name: 'Facing pages',
                    exact: true,
                })
                .click();
            await page.getByRole('button', {name: 'Portrait', exact: true}).click();
            await page
                .getByRole('button', {
                    name: 'Print...',
                    exact: true,
                })
                .click();
            await expect.poll(() => page.evaluate(() => Boolean(Reflect.get(window, '__djvuPrint'))), {timeout: 60_000}).toBe(true);
            const {sheets: facing, sizes} = await page.evaluate(
                () => Reflect.get(window, '__djvuPrint') as {sheets: Array<{ink: number; image: string}>; sizes: number[][]},
            );
            expect(sizes).toEqual([[595.28, 841.89]]);
            for (const [index, sheet] of facing.entries()) {
                writeFileSync(resolve(evidenceDir, `printed-facing-${index + 1}.png`), Buffer.from(sheet.image.split(',')[1]!, 'base64'));
            }
            expect(facing).toHaveLength(1);
            expect(facing[0]!.ink).toBeGreaterThan(1_000);
            expect(await page.locator('.app-toast-failure').count()).toBe(0);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    }, 180_000);

    it('prints nonadjacent DjVu pages from a large OPFS revision and drains a canceled range', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'djvu-print-'));
        const context = await lifecycle.browser.newContext({viewport: {width: 1_280, height: 900}});
        try {
            const fixture = await createLargePrintDjvu(dir);
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            // Exercise the low-core worker admission budget even on faster machines.
            await page.addInitScript(() => {
                Object.defineProperty(navigator, 'hardwareConcurrency', {get: () => 2});
            });
            await installDjvuPrintProbe(page);
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page.getByRole('button', {name: 'Open File', exact: true}).first().click();
            await (await chooser).setFiles(fixture);
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor({state: 'visible', timeout: 60_000});
            await page.evaluate(async () => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                if (!(await api.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('Large DjVu open did not settle');
                }
            });
            const directories = () => page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).directories());
            const snapshotExists = () => page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).checkSnapshot());
            const trace = () => page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).trace);
            const inventory = await directories();
            const dialog = page.getByRole('dialog');
            const frame = page.locator('iframe[aria-hidden="true"][srcdoc]');
            const submit = async () => {
                await page.getByRole('button', {name: 'Print', exact: true}).click();
                expect(await dialog.getByRole('button', {name: 'Single pages', exact: true}).getAttribute('aria-pressed')).toBe('true');
                expect(await dialog.getByRole('button', {name: 'Auto', exact: true}).getAttribute('aria-pressed')).toBe('true');
                await dialog.getByRole('radio', {name: 'Page range', exact: true}).click();
                await dialog.getByRole('textbox').fill('1,3,5');
                await page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).arm());
                await dialog.getByRole('button', {name: 'Print...', exact: true}).click();
                await page.waitForFunction(
                    () => {
                        const {trace} = Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe;
                        return trace.held || trace.printCalls.length > 0 || document.querySelector('.app-toast-failure') !== null;
                    },
                    undefined,
                    {timeout: 90_000},
                );
                const read = await trace();
                expect(read.held, JSON.stringify({read, problems})).toBe(true);
                expect(read.snapshot?.size).toBeGreaterThan(16_777_216);
                expect(read.snapshot?.writeClosed).toBe(true);
                expect(await snapshotExists()).toBe(true);
                const id = read.snapshot!.path.split('/')[1]!;
                expect(await directories()).toEqual([...inventory, id].sort());
                expect(await frame.count()).toBe(1);
                expect(read.createdUrls).toHaveLength(1);
                expect(read.fullReads).toBe(0);
            };
            const resume = () => page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).resume());
            const imageUrlReadable = (url: string) =>
                page.evaluate(async (objectUrl) => {
                    try {
                        const response = await fetch(objectUrl, {headers: {Range: 'bytes=0-0'}});
                        return response.ok && (await response.arrayBuffer()).byteLength === 1;
                    } catch {
                        return false;
                    }
                }, url);
            const cdp = await context.newCDPSession(page);
            await cdp.send('Performance.enable');
            const heapUsed = async () =>
                (await cdp.send('Performance.getMetrics')).metrics.find(({name}) => name === 'JSHeapUsedSize')!.value;
            const idleHeapBytes = await heapUsed();
            let peakHeapBytes = idleHeapBytes;
            const sampling = new AbortController();
            const sample = async () => {
                while (!sampling.signal.aborted) {
                    peakHeapBytes = Math.max(peakHeapBytes, await heapUsed());
                    await new Promise<void>((resolveSample) => setTimeout(resolveSample, 100));
                }
            };
            const sampled = sample();
            try {
                await submit();

                // Save the physical OPFS File for external tools while the app still holds its revision lease.
                const download = page.waitForEvent('download');
                await page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).downloadSnapshot());
                const pdf = join(dir, 'transient-print.pdf');
                await (await download).saveAs(pdf);
                await resume();
                await expect.poll(async () => (await trace()).printCalls.length, {timeout: 90_000}).toBe(1);
                const success = await trace();
                expect((await stat(pdf)).size).toBe(success.snapshot?.size);
                const sheets = success.printCalls[0]!;
                const expected = [printPages[0], printPages[2], printPages[4]];
                expect(sheets.map(({points}) => points)).toEqual(expected.map(({points}) => points));
                for (const [index, sheet] of sheets.entries()) {
                    expectSwatch(sheet.rgb, expected[index]!.rgb);
                }
                expect(success.workerStarted).toBe(1);
                expect(success.workerTerminated).toBe(1);
                expect(success.fullReads).toBe(0);
                expect(Math.max(...success.reads)).toBeLessThanOrEqual(1_048_576);
                await expect.poll(directories).toEqual(inventory);
                expect(await snapshotExists()).toBe(false);
                expect(await frame.count()).toBe(1);
                await page.evaluate(() => window.dispatchEvent(new Event('afterprint')));
                await expect.poll(() => frame.count()).toBe(0);
                sampling.abort();
                await sampled;
                const metrics = {
                    opfsRevision: success.snapshot,
                    sourceRanges: success.reads.length,
                    maxSourceReadBytes: Math.max(...success.reads),
                    fullSourceReads: success.fullReads,
                    idleHeapBytes,
                    peakHeapBytes,
                    peakHeapDeltaBytes: peakHeapBytes - idleHeapBytes,
                    encodedSheetBytes: success.urlBytes,
                    decodedSheetRgbaBytes: sheets.reduce((total, {pixels}) => total + pixels * 4, 0),
                };
                console.info('PW-14e OPFS print metrics', JSON.stringify(metrics));

                await verifyTransientDjvuPrintPdf(pdf, dir);

                await submit();
                const [imageUrl] = (await trace()).createdUrls;
                expect(await imageUrlReadable(imageUrl!)).toBe(true);
                await dialog.getByRole('button', {name: 'Cancel', exact: true}).click();
                await expect.poll(() => frame.count()).toBe(0);
                await expect.poll(async () => (await trace()).workerTerminated).toBe(1);
                expect((await trace()).settled).toBe(false);
                expect(await snapshotExists()).toBe(true);
                await resume();
                await expect.poll(directories).toEqual(inventory);
                const canceled = await trace();
                expect(canceled.settled).toBe(true);
                expect(canceled.printCalls).toEqual([]);
                expect(canceled.workerStarted).toBe(1);
                expect(canceled.fullReads).toBe(0);
                expect(Math.max(...canceled.reads)).toBeLessThanOrEqual(1_048_576);
                expect(await snapshotExists()).toBe(false);
                expect(await page.locator('.app-toast-failure').count()).toBe(0);
                expect(problems).toEqual([]);
                // A frame-owned URL must become unreadable when its frame is removed.
                expect(await imageUrlReadable(imageUrl!)).toBe(false);
            } finally {
                sampling.abort();
                await sampled;
                await cdp.detach();
            }
        } finally {
            await context.close();
            await rm(dir, {recursive: true, force: true});
        }
    }, 240_000);

    it('renders a DjVu open, conversion, and generated PDF reopen in the viewer', async () => {
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                // Stands for the page going away at once: once set, nothing more reaches the document store.
                const NativeWorker = window.Worker;
                window.Worker = class extends NativeWorker {
                    public constructor(url: string | URL, options?: WorkerOptions) {
                        super(url, options);
                        if (!String(url).includes('opfsStore')) {
                            return;
                        }
                        const post = this.postMessage.bind(this) as (message: unknown, transfer?: Transferable[]) => void;
                        this.postMessage = ((message: unknown, transfer?: Transferable[]) => {
                            if (!Reflect.get(window, '__storeGone')) {
                                post(message, transfer);
                            }
                        }) as Worker['postMessage'];
                    }
                };
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);

            const chooserPromise = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            const chooser = await chooserPromise;
            await chooser.setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu'));

            const sourceImage = page.locator('[data-testid="document-page-source-image"]').first();
            await sourceImage.waitFor({
                state: 'visible',
                timeout: 90_000,
            });
            await page.evaluate(async () => {
                const testApi = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                if (!(await testApi?.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('DjVu viewer open did not settle');
                }
            });
            const sourceEvidence = await page.evaluate(() => ({
                bodyText: document.body.innerText,
                sourceImages: document.querySelectorAll('[data-testid="document-page-source-image"]').length,
                sourcePages: document.querySelectorAll('[data-testid="document-page-source-page"]').length,
            }));
            expect(sourceEvidence.sourceImages).toBeGreaterThan(0);
            expect(sourceEvidence.sourcePages).toBeGreaterThan(0);
            await page.screenshot({
                path: resolve(process.cwd(), '.devkit/browser-djvu-viewer-open.png'),
                fullPage: true,
            });

            await page
                .getByRole('button', {name: /Convert to PDF/})
                .filter({visible: true})
                .first()
                .click();
            const dialog = page.getByRole('dialog');
            await dialog.waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            const conversionButton = dialog.getByRole('button', {
                name: 'Convert',
                exact: true,
            });
            await page.waitForFunction(
                () => {
                    const button = Array.from(document.querySelectorAll('[role="dialog"] button')).find(
                        (candidate) => candidate.textContent?.trim() === 'Convert',
                    );
                    return button instanceof HTMLButtonElement && !button.disabled;
                },
                null,
                {timeout: 90_000},
            );
            await conversionButton.click();
            await page.screenshot({
                path: resolve(process.cwd(), '.devkit/browser-djvu-viewer-after-convert.png'),
                fullPage: true,
            });

            await page.evaluate(async () => {
                const testApi = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                if (!(await testApi?.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('Generated PDF reopen did not settle');
                }
            });
            const renderedPdf = page.locator('.page_container--rendered .page_canvas canvas').first();
            await renderedPdf.waitFor({
                state: 'visible',
                timeout: 120_000,
            });
            const pdfEvidence = await page.evaluate(() => ({
                bodyText: document.body.innerText,
                renderedCanvases: document.querySelectorAll('.page_container--rendered .page_canvas canvas').length,
            }));
            expect(pdfEvidence.renderedCanvases).toBeGreaterThan(0);
            await page.screenshot({
                path: resolve(process.cwd(), '.devkit/browser-djvu-viewer-pdf-reopen.png'),
                fullPage: true,
            });
            const recentPdf = page
                .locator('[data-recent-open-actionable="true"] .recent-open')
                .filter({hasText: 'bitonal-faint-pencil.pdf'});
            // The converted PDF is the conversion's output, not unsaved work: a reload, with its tab open or
            // closed a moment before, restores no tab to recover, whether or not the close finished.
            const reloadToStartPage = async () => {
                await page.reload({waitUntil: 'domcontentloaded'});
                await waitForOpenFileReady(page);
                expect(
                    await page.locator('[data-tab-list] [role="tab"]').evaluateAll((tabs) =>
                        tabs.map((tab) => ({
                            name: tab.textContent?.trim(),
                            state: tab.getAttribute('aria-description'),
                        })),
                    ),
                ).toEqual([
                    {
                        name: 'New Tab',
                        state: null,
                    },
                ]);
                await recentPdf.waitFor({
                    state: 'visible',
                    timeout: 60_000,
                });
            };
            await reloadToStartPage();
            await recentPdf.click();
            await renderedPdf.waitFor({
                state: 'visible',
                timeout: 60_000,
            });
            await page.getByRole('button', {name: 'Close tab'}).last().click();
            await reloadToStartPage();
            await recentPdf.click();
            await renderedPdf.waitFor({
                state: 'visible',
                timeout: 60_000,
            });
            await expect
                .poll(() => page.locator('[data-tab-list] [role="tab"][aria-selected="true"]').textContent())
                .toContain('bitonal-faint-pencil.pdf');
            await page.screenshot({
                path: resolve(process.cwd(), '.devkit/browser-djvu-viewer-reloaded.png'),
                fullPage: true,
            });

            // A real edit of the converted PDF is unsaved work. It comes back under its name when the page goes away
            // the moment its revision commits, before the window's workspace record shows the edited tab.
            const readWorkingCopy = () =>
                page.evaluate(() => {
                    const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                    return (
                        api?.readActiveWorkspaceStateValues?.<{workingCopyPath: string | null}>(['workingCopyPath']).workingCopyPath ?? null
                    );
                });
            const editedCopy = await readWorkingCopy();
            expect(editedCopy).toMatch(/\.pdf$/u);
            const directoryId = editedCopy!.slice('browser://documents/'.length).split('/')[0]!;
            // The revision before the edit, read before the edit starts so the watch below cannot miss the commit.
            const opened = await page.evaluate(async (id) => {
                const dir = await (await (await navigator.storage.getDirectory()).getDirectoryHandle('documents')).getDirectoryHandle(id);
                const manifest = JSON.parse(await (await (await dir.getFileHandle('manifest.json')).getFile()).text()) as {
                    current?: {id: number};
                };
                return manifest.current?.id ?? null;
            }, directoryId);
            const reloaded = page.waitForEvent('framenavigated');
            const reloadOnCommit = page
                .evaluate(
                    async ({id, opened}) => {
                        const dir = await (
                            await (await navigator.storage.getDirectory()).getDirectoryHandle('documents')
                        ).getDirectoryHandle(id);
                        const revision = () =>
                            dir
                                .getFileHandle('manifest.json')
                                .then(
                                    async (handle) =>
                                        (JSON.parse(await (await handle.getFile()).text()) as {current?: {id: number}}).current?.id ?? null,
                                )
                                .catch(() => undefined);
                        for (const until = Date.now() + 60_000; Date.now() < until;) {
                            const current = await revision();
                            if (current !== undefined && current !== opened) {
                                Reflect.set(window, '__storeGone', true);
                                location.reload();
                                return;
                            }
                        }
                        throw new Error('The rotation did not commit');
                    },
                    {id: directoryId, opened},
                )
                .catch((error: unknown) => {
                    // The reload ends the script that made it.
                    if (!/context was destroyed|navigat/iu.test(String(error))) {
                        throw error;
                    }
                });
            await page.getByRole('button', {name: 'Toggle Sidebar', exact: true}).click();
            await page.getByRole('tab', {name: 'Pages', exact: true}).click();
            await page.locator('[data-thumbnail-page="1"]').first().click({button: 'right'});
            await page.getByRole('menuitem', {name: 'Rotate Clockwise', exact: true}).click();
            await reloadOnCommit;
            await reloaded;
            await page.waitForLoadState('domcontentloaded');
            await waitForOpenFileReady(page);
            await expect
                .poll(
                    () =>
                        page.locator('[data-tab-list] [role="tab"][aria-selected="true"]').evaluate((tab) => ({
                            name: tab.textContent?.trim(),
                            state: tab.getAttribute('aria-description'),
                        })),
                    {timeout: 30_000},
                )
                .toEqual({
                    name: 'bitonal-faint-pencil.pdf',
                    state: 'Unsaved changes',
                });
            // The pages are square, so the rotation shows in the recovered working copy's bytes rather than its shape.
            const workingCopy = await readWorkingCopy();
            expect(workingCopy).toMatch(/\.pdf$/u);
            const recovered = await PDFDocument.load(Uint8Array.from(await readPersistedDocumentBytes(page, workingCopy!)));
            expect(recovered.getPage(0).getRotation().angle).toBe(90);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 240_000);
});
