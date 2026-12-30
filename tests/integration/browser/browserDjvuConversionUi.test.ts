import { mkdirSync, writeFileSync } from 'node:fs';
import { mkdtemp, readFile, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import type { IBrowserLifecycleTestApi } from './documentLifecycleTestHelpers';
import {
    lifecycle,
    expectTouchButtonRows,
    openPdfFromChooser,
    setViewportSizeAndSettle,
    settleActiveOpen,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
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
    it('prints a DjVu document through the browser print dialog', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-djvu-print-${process.pid}`);
        mkdirSync(evidenceDir, { recursive: true });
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
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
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
            await expect.poll(() => page.evaluate(() => Boolean(Reflect.get(window, '__djvuPrint'))), { timeout: 60_000 }).toBe(true);
            const sheets = await page.evaluate(
                () => (Reflect.get(window, '__djvuPrint') as { sheets: Array<{ ink: number; image: string }> }).sheets,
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
            await page.getByRole('button', { name: 'Portrait', exact: true }).click();
            await page
                .getByRole('button', {
                    name: 'Print...',
                    exact: true,
                })
                .click();
            await expect.poll(() => page.evaluate(() => Boolean(Reflect.get(window, '__djvuPrint'))), { timeout: 60_000 }).toBe(true);
            const { sheets: facing, sizes } = await page.evaluate(
                () => Reflect.get(window, '__djvuPrint') as { sheets: Array<{ ink: number; image: string }>; sizes: number[][] },
            );
            // Forced portrait fits this spread to a 12-inch short edge at the Letter ratio.
            expect(sizes).toEqual([[864, 1118.12]]);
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
    });

    it('prints nonadjacent DjVu pages from a large OPFS revision and cancels a blocked range', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'djvu-print-'));
        const context = await lifecycle.browser.newContext({ viewport: { width: 1_280, height: 900 } });
        try {
            const fixture = await createLargePrintDjvu(dir);
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            // Exercise the low-core worker admission budget even on faster machines.
            await page.addInitScript(() => {
                Object.defineProperty(navigator, 'hardwareConcurrency', { get: () => 2 });
            });
            await installDjvuPrintProbe(page);
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
            await (await chooser).setFiles(fixture);
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor({ state: 'visible', timeout: 60_000 });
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
                await page.getByRole('button', { name: 'Print', exact: true }).click();
                expect(await dialog.getByRole('button', { name: 'Single pages', exact: true }).getAttribute('aria-pressed')).toBe('true');
                expect(await dialog.getByRole('button', { name: 'Auto', exact: true }).getAttribute('aria-pressed')).toBe('true');
                await dialog.getByRole('radio', { name: 'Page range', exact: true }).click();
                await dialog.getByRole('textbox').fill('1,3,5');
                await page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).arm());
                await dialog.getByRole('button', { name: 'Print...', exact: true }).click();
                await page.waitForFunction(
                    () => {
                        const { trace } = Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe;
                        return trace.held || trace.printCalls.length > 0 || document.querySelector('.app-toast-failure') !== null;
                    },
                    undefined,
                    { timeout: 90_000 },
                );
                const read = await trace();
                expect(read.held, JSON.stringify({ read, problems })).toBe(true);
                expect(read.snapshot?.size).toBeGreaterThan(16_777_216);
                expect(read.snapshot?.writeClosed).toBe(true);
                expect(await snapshotExists()).toBe(true);
                const id = read.snapshot!.path.split('/')[1]!;
                expect(await directories()).toEqual([...inventory, id].sort());
                expect(await frame.count()).toBe(1);
                expect(read.createdUrls).toHaveLength(1);
                expect(read.pending).toBe(1);
                expect(read.reads.length).toBeGreaterThan(0);
                expect(read.fullReads).toBe(0);
            };
            const resume = () => page.evaluate(() => (Reflect.get(window, '__djvuPrintProbe') as IDjvuPrintProbe).resume());
            const imageUrlReadable = (url: string) =>
                page.evaluate(async (objectUrl) => {
                    try {
                        const response = await fetch(objectUrl, { headers: { Range: 'bytes=0-0' } });
                        return response.ok && (await response.arrayBuffer()).byteLength === 1;
                    } catch {
                        return false;
                    }
                }, url);
            const cdp = await context.newCDPSession(page);
            await cdp.send('Performance.enable');
            const heapUsed = async () =>
                (await cdp.send('Performance.getMetrics')).metrics.find(({ name }) => name === 'JSHeapUsedSize')!.value;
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
                await expect.poll(async () => (await trace()).printCalls.length, { timeout: 90_000 }).toBe(1);
                const success = await trace();
                expect((await stat(pdf)).size).toBe(success.snapshot?.size);
                const sheets = success.printCalls[0]!;
                const expected = [printPages[0], printPages[2], printPages[4]];
                expect(sheets.map(({ points }) => points)).toEqual(expected.map(({ points }) => points));
                for (const [index, sheet] of sheets.entries()) {
                    expectSwatch(sheet.rgb, expected[index]!.rgb);
                }
                expect(success.workerStarted).toBeGreaterThanOrEqual(1);
                // Every engine worker completes cleanly with no lingering pending reads.
                expect(success.pending).toBe(0);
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
                    decodedSheetRgbaBytes: sheets.reduce((total, { pixels }) => total + pixels * 4, 0),
                };
                console.info('PW-14e OPFS print metrics', JSON.stringify(metrics));

                await verifyTransientDjvuPrintPdf(pdf, dir);

                await submit();
                const [imageUrl] = (await trace()).createdUrls;
                expect(await imageUrlReadable(imageUrl!)).toBe(true);
                await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
                await expect.poll(() => frame.count()).toBe(0);
                await expect.poll(async () => (await trace()).workerTerminated).toBe(1);
                // Terminating the worker disposes the blocked synchronous read.
                // The revision must be released without having to unblock it.
                await expect.poll(directories).toEqual(inventory);
                const canceled = await trace();
                expect(canceled.pending).toBe(0);
                expect(canceled.printCalls).toEqual([]);
                expect(canceled.workerStarted).toBeGreaterThanOrEqual(1);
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
            await rm(dir, { recursive: true, force: true });
        }
    }, 240_000);
});

it('keeps the DjVu banner and conversion dialog usable on a compact touch screen', async () => {
    const context = await lifecycle.browser.newContext({
        viewport: { width: 360, height: 786 },
        hasTouch: true,
        isMobile: true,
        locale: 'en-US',
        reducedMotion: 'reduce',
    });
    try {
        const page = await context.newPage();
        const name = 'a-long-document-filename-for-compact-djvu-conversion-reader-test.djvu';
        const buffer = await readFile(resolve(process.cwd(), 'tests/fixtures/djvu/sources/browser-tiff-5-pages.djvu'));
        await openPdfFromChooser(page, { name, mimeType: 'image/vnd.djvu', buffer });
        const image = page.locator('[data-testid="document-page-source-image"]').first();
        await image.waitFor({ state: 'visible', timeout: 60_000 });
        await expect
            .poll(() => image.evaluate((element) => element instanceof HTMLImageElement && element.complete && element.naturalWidth > 0))
            .toBe(true);
        const banner = page.locator('.djvu-banner');
        await banner.waitFor();
        await settleActiveOpen(page);
        const hint = banner.locator('.djvu-banner-text');
        expect(
            await hint.evaluate(
                (element) => element.scrollWidth <= element.clientWidth + 1 && element.scrollHeight <= element.clientHeight + 1,
            ),
        ).toBe(true);
        const pageTop = await page
            .locator('[data-document-page-number="1"]')
            .first()
            .evaluate((element) => element.getBoundingClientRect().top);
        const bannerBottom = await banner.evaluate((element) => element.getBoundingClientRect().bottom);
        expect(bannerBottom).toBeLessThanOrEqual(pageTop);
        // The phone reader shows the DjVu page position as it does for a PDF.
        await expect.poll(() => page.getByRole('button', { name: '1 / 5, Jump to page', exact: true }).isVisible()).toBe(true);
        const convert = banner.getByRole('button', { name: 'Convert to PDF...', exact: true });
        const close = banner.getByRole('button', { name: 'Close', exact: true });
        for (const button of [convert, close]) {
            const size = await button.evaluate((element) => ({
                width: element.getBoundingClientRect().width,
                height: element.getBoundingClientRect().height,
            }));
            expect(size.width).toBeGreaterThanOrEqual(48);
            expect(size.height).toBeGreaterThanOrEqual(48);
        }
        await convert.tap();
        const dialog = page.getByRole('dialog', { name: 'Convert DjVu to PDF' });
        await dialog.waitFor();
        await expect.poll(() => dialog.getByRole('radiogroup', { name: 'Conversion method', exact: true }).count()).toBe(1);
        const geometry = await dialog.evaluate((element) => ({
            left: element.getBoundingClientRect().left,
            right: element.getBoundingClientRect().right,
            width: innerWidth,
            fits: element.scrollWidth <= element.clientWidth + 1,
        }));
        expect(geometry.left).toBeGreaterThanOrEqual(0);
        expect(geometry.right).toBeLessThanOrEqual(geometry.width);
        expect(geometry.fits).toBe(true);
        const filename = dialog.getByText(name, { exact: true });
        expect(
            await filename.evaluate(
                (element) => element.scrollWidth <= element.clientWidth + 1 && element.scrollHeight <= element.clientHeight + 1,
            ),
        ).toBe(true);
        const full = await dialog.boundingBox();
        expect(full).not.toBeNull();
        expect(Math.abs(full!.x)).toBeLessThanOrEqual(1);
        expect(Math.abs(full!.y)).toBeLessThanOrEqual(1);
        expect(Math.abs(full!.width - 360)).toBeLessThanOrEqual(1);
        expect(Math.abs(full!.height - 786)).toBeLessThanOrEqual(1);
        const scrollOwners = await dialog.evaluate(
            (root) =>
                [...root.querySelectorAll('*')].filter((node) => {
                    const style = getComputedStyle(node);
                    return /(auto|scroll)/u.test(style.overflowY) && node.scrollHeight > node.clientHeight + 1 && node.clientHeight > 0;
                }).length,
        );
        expect(scrollOwners).toBeLessThanOrEqual(1);
        expect(await dialog.getByRole('button', { name: 'Cancel', exact: true }).count()).toBe(0);
        for (const label of ['Convert', 'Close']) {
            const button = dialog.getByRole('button', { name: label, exact: true });
            const box = await button.evaluate((element) => ({
                ...element.getBoundingClientRect().toJSON(),
                widthLimit: innerWidth,
                heightLimit: innerHeight,
            }));
            expect(box.width).toBeGreaterThanOrEqual(48);
            expect(box.height).toBeGreaterThanOrEqual(48);
            expect(box.left).toBeGreaterThanOrEqual(0);
            expect(box.right).toBeLessThanOrEqual(box.widthLimit);
            expect(box.top).toBeGreaterThanOrEqual(0);
            expect(box.bottom).toBeLessThanOrEqual(box.heightLimit);
        }
        await expectTouchButtonRows(dialog.locator('[data-slot="footer"] > button'), 1);
        await dialog.getByRole('button', { name: 'Close', exact: true }).tap();
        await dialog.waitFor({ state: 'hidden' });
        expect(await convert.evaluate((element) => element === document.activeElement)).toBe(true);
        await convert.tap();
        await dialog.waitFor({ state: 'visible' });
        const handled = await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })));
        expect(handled).toBe(true);
        await dialog.waitFor({ state: 'hidden' });
        // 844x390 physical pixels at 200% zoom expose a 422x195 CSS viewport.
        await setViewportSizeAndSettle(page, { width: 422, height: 195 });
        await convert.tap();
        await dialog.waitFor({ state: 'visible' });
        const primary = dialog.getByRole('button', { name: 'Convert', exact: true });
        await primary.scrollIntoViewIfNeeded();
        await expect.poll(async () => (await primary.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(48);
        await expect.poll(async () => (await primary.boundingBox())?.width ?? 0).toBeGreaterThanOrEqual(48);
        expect(
            await primary.evaluate((element) => {
                const rect = element.getBoundingClientRect();
                const hit = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
                return hit === element || (hit !== null && element.contains(hit));
            }),
        ).toBe(true);
        await dialog.getByRole('button', { name: 'Close', exact: true }).tap();
        await dialog.waitFor({ state: 'hidden' });
        await setViewportSizeAndSettle(page, { width: 360, height: 786 });
        expect(await image.isVisible()).toBe(true);
        const firstPage = page.locator('[data-document-page-number="1"]').first();
        await expect
            .poll(async () => ({
                pageTop: await firstPage.evaluate((element) => element.getBoundingClientRect().top),
                bannerBottom: await banner.evaluate((element) => element.getBoundingClientRect().bottom),
            }))
            .toSatisfy(({ pageTop, bannerBottom }: { pageTop: number; bannerBottom: number }) => pageTop >= bannerBottom);
        await close.tap();
        await banner.waitFor({ state: 'hidden' });
        await expect
            .poll(async () => ({
                pageTop: await firstPage.evaluate((element) => element.getBoundingClientRect().top),
                toolbarBottom: await page
                    .locator('.editor-global-toolbar-shell')
                    .evaluate((element) => element.getBoundingClientRect().bottom),
            }))
            .toSatisfy(({ pageTop, toolbarBottom }: { pageTop: number; toolbarBottom: number }) => pageTop >= toolbarBottom);
    } finally {
        await context.close();
    }
});
